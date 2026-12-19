mod account;
mod lrc;
mod lyrics;
mod spotify;
mod store;

use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use spotify::Status;
use std::{sync::{Arc, Mutex}, thread, time::{Duration, Instant}};
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    window::{Window, WindowBuilder},
};
use wry::WebViewBuilder;

const WIDTH: f64 = 400.0;
const HEIGHT: f64 = 260.0;
const POLL: Duration = Duration::from_millis(1000);
/// How often to look for Spotify while it's closed.
const POLL_CLOSED: Duration = Duration::from_secs(2);
/// How often to look at the mouse while the popup is showing.
const HOVER: Duration = Duration::from_millis(50);

enum UserEvent {
    /// Spotify was opened (true) or quit (false).
    SpotifyOpen(bool),
    Status(Status),
    Lyrics(lyrics::Lyrics),
    Ipc(String),
    Liked(Liked),
    ToggleHotkey,
}

/// What the heart should show. `liked` is None when unknown, e.g. not signed in.
#[derive(serde::Serialize)]
struct Liked {
    id: String,
    liked: Option<bool>,
    notice: Option<String>,
}

#[derive(serde::Deserialize)]
struct LikeRequest {
    id: String,
    on: bool,
}

/// The mouse's position inside the window in page pixels, or None when it's elsewhere.
///
/// macOS only sends hover events to a window that has focus, and this one usually doesn't.
fn pointer(window: &Window) -> Option<(i32, i32)> {
    // Each is scaled by its own monitor, so compare them unscaled.
    let mouse = window.cursor_position().ok()?.to_logical::<f64>(window.primary_monitor()?.scale_factor());
    let scale = window.scale_factor();
    let origin = window.outer_position().ok()?.to_logical::<f64>(scale);
    let size = window.outer_size().to_logical::<f64>(scale);
    let (x, y) = (mouse.x - origin.x, mouse.y - origin.y);
    (x >= 0.0 && y >= 0.0 && x < size.width && y < size.height).then_some((x as i32, y as i32))
}

/// Held for the life of the process, so a second launch can't put up a second popup.
fn single_instance() -> Option<std::fs::File> {
    let path = store::path().ok()?.with_file_name("lock");
    std::fs::create_dir_all(path.parent()?).ok()?;
    let file = std::fs::File::create(path).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

fn main() {
    // Started at login: stay hidden until Spotify opens, and keep running when dismissed.
    let background = std::env::args().any(|a| a == "--background");
    let Some(_lock) = single_instance() else {
        eprintln!("lyricpip is already running. Press ⌥⌘L to show it.");
        return;
    };

    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        // No Dock icon / app switcher entry — it's a floating utility.
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
        event_loop.set_activate_ignoring_other_apps(!background);
    }

    let window = WindowBuilder::new()
        .with_title("lyricpip")
        .with_inner_size(LogicalSize::new(WIDTH, HEIGHT))
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(true)
        .with_visible(!background)
        .build(&event_loop)
        .expect("create window");
    window.set_visible_on_all_workspaces(true);
    if let Some(m) = window.current_monitor() {
        let size = m.size().to_logical::<f64>(m.scale_factor());
        let origin = m.position().to_logical::<f64>(m.scale_factor());
        window.set_outer_position(LogicalPosition::new(
            origin.x + size.width - WIDTH - 24.0,
            origin.y + size.height - HEIGHT - 96.0,
        ));
    }

    let proxy = event_loop.create_proxy();
    let ipc_proxy = proxy.clone();
    let control_proxy = proxy.clone();
    let account = Arc::new(account::Account::new(
        store::path().expect("home folder").with_file_name("spotify.json"),
    ));
    let webview = WebViewBuilder::new()
        .with_transparent(true)
        // Let buttons respond to the first click even when another app has focus.
        .with_accept_first_mouse(true)
        .with_html(include_str!("ui.html"))
        .with_ipc_handler(move |req| {
            let _ = ipc_proxy.send_event(UserEvent::Ipc(req.body().clone()));
        })
        .build(&window)
        .expect("create webview");

    // ⌥⌘L toggles the window from anywhere.
    let hotkeys = GlobalHotKeyManager::new().expect("hotkey manager");
    let toggle = HotKey::new(Some(Modifiers::ALT | Modifiers::META), Code::KeyL);
    if let Err(e) = hotkeys.register(toggle) {
        eprintln!("lyricpip: could not register ⌥⌘L ({e}); window toggle via hotkey disabled");
    }
    let hk_proxy = Mutex::new(proxy.clone());
    GlobalHotKeyEvent::set_event_handler(Some(move |e: GlobalHotKeyEvent| {
        if e.id() == toggle.id() && e.state() == HotKeyState::Pressed {
            let _ = hk_proxy.lock().unwrap().send_event(UserEvent::ToggleHotkey);
        }
    }));

    spawn_poller(proxy, account.clone());

    let mut visible = !background;
    let mut ready = false;
    let mut hover: Option<(i32, i32)> = None;
    // Latest payloads, replayed once the page reports it's ready.
    let mut last_status: Option<String> = None;
    let mut last_lyrics: Option<String> = None;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let _keep_alive = (&hotkeys, &_lock);
        let js = |call: &str, json: &str| {
            let _ = webview.evaluate_script(&format!("window.lp && window.lp.{call}({json})"));
        };

        if ready {
            let now = if visible { pointer(&window) } else { None };
            if now != hover {
                hover = now;
                js("hover", &serde_json::to_string(&hover).unwrap());
            }
        }

        match event {
            Event::UserEvent(UserEvent::SpotifyOpen(open)) => {
                visible = open;
                window.set_visible(open);
            }
            Event::UserEvent(UserEvent::Status(s)) => {
                let json = serde_json::to_string(&s).unwrap();
                if ready {
                    js("np", &json);
                }
                last_status = Some(json);
            }
            Event::UserEvent(UserEvent::Lyrics(l)) => {
                let json = serde_json::to_string(&l).unwrap();
                if ready {
                    js("lyrics", &json);
                }
                last_lyrics = Some(json);
            }
            Event::UserEvent(UserEvent::Liked(l)) => {
                js("liked", &serde_json::to_string(&l).unwrap());
            }
            Event::UserEvent(UserEvent::ToggleHotkey) => {
                visible = !visible;
                window.set_visible(visible);
            }
            Event::UserEvent(UserEvent::Ipc(msg)) => match msg.as_str() {
                "ready" => {
                    ready = true;
                    if let Some(s) = &last_status {
                        js("np", s);
                    }
                    if let Some(l) = &last_lyrics {
                        js("lyrics", l);
                    }
                }
                "playpause" => control(&control_proxy, "playpause"),
                "next" => control(&control_proxy, "next track"),
                "prev" => control(&control_proxy, "previous track"),
                // Start of tap-to-sync: make sure Space reaches the popup.
                "focus" => {
                    window.set_focus();
                    let _ = webview.focus();
                }
                "drag" => {
                    let _ = window.drag_window();
                }
                // In the background Q only hides, so the popup still comes back with Spotify.
                "quit" if !background => *control_flow = ControlFlow::Exit,
                "hide" | "quit" => {
                    visible = false;
                    window.set_visible(false);
                }
                other => {
                    if let Some(json) = other.strip_prefix("like:") {
                        if let Ok(r) = serde_json::from_str(json) {
                            like(&control_proxy, &account, r);
                        }
                    } else if let Some(t) = other.strip_prefix("seek:") {
                        // Parsed, not passed through: this ends up in an AppleScript.
                        if let Some(t) = t.parse::<f64>().ok().filter(|t| t.is_finite() && *t >= 0.0) {
                            control(&control_proxy, format!("set player position to {t:.3}"));
                        }
                    } else if let Some(json) = other.strip_prefix("save:") {
                        let saved = serde_json::from_str(json)
                            .map_err(|e| e.to_string())
                            .and_then(|c| store::apply(&store::path()?, c));
                        if let Err(e) = saved {
                            eprintln!("lyricpip: save: {e}");
                            js("notice", "\"Couldn’t save that on this Mac\"");
                        }
                    }
                }
            },
            Event::WindowEvent { event: WindowEvent::CloseRequested, .. } => {
                *control_flow = ControlFlow::Exit
            }
            _ => {}
        }

        if visible && *control_flow != ControlFlow::Exit {
            *control_flow = ControlFlow::WaitUntil(Instant::now() + HOVER);
        }
    });
}

/// Sends a playback command off the UI thread, then refreshes the popup without waiting for a poll.
fn control(proxy: &EventLoopProxy<UserEvent>, command: impl Into<String>) {
    let proxy = proxy.clone();
    let command = command.into();
    thread::spawn(move || {
        if let Err(e) = spotify::control(&command) {
            eprintln!("lyricpip: {command}: {e}");
        }
        if let Ok(s) = spotify::status() {
            let _ = proxy.send_event(UserEvent::Status(s));
        }
    });
}

/// Adds or removes a Liked Song off the UI thread, signing in first if needed.
fn like(proxy: &EventLoopProxy<UserEvent>, account: &Arc<account::Account>, r: LikeRequest) {
    let (proxy, account) = (proxy.clone(), account.clone());
    thread::spawn(move || {
        let tell = |liked, notice: &str| {
            let notice = Some(notice.to_string());
            let _ = proxy.send_event(UserEvent::Liked(Liked { id: r.id.clone(), liked, notice }));
        };
        let result = account.set_liked(&r.id, r.on).and_then(|done| {
            if done {
                return Ok(true);
            }
            tell(Some(!r.on), "Sign in on your browser");
            let opened = |url: &str| {
                let _ = std::process::Command::new("open").arg(url).status();
            };
            Ok(account.sign_in(opened)? && account.set_liked(&r.id, r.on)?)
        });
        match result {
            Ok(true) if r.on => tell(Some(true), "Added to Liked Songs"),
            Ok(true) => tell(Some(false), "Removed from Liked Songs"),
            Ok(false) => {} // a newer sign-in took over
            Err(e) => {
                eprintln!("lyricpip: like: {e}");
                tell(Some(!r.on), &e);
            }
        }
    });
}

/// Reports Spotify opening and quitting. While it's open, polls it once a second and fetches lyrics on a separate thread whenever the track changes.
fn spawn_poller(proxy: EventLoopProxy<UserEvent>, account: Arc<account::Account>) {
    thread::spawn(move || {
        let mut current_id: Option<String> = None;
        let mut last_err: Option<String> = None;
        let mut open = false;
        loop {
            // Only look for the process when the last poll didn't already prove it's there.
            if current_id.is_none() {
                let now_open = spotify::is_running();
                if now_open != open {
                    open = now_open;
                    let _ = proxy.send_event(UserEvent::SpotifyOpen(open));
                }
                if !open {
                    if proxy.send_event(UserEvent::Status(Status::Idle)).is_err() {
                        return;
                    }
                    thread::sleep(POLL_CLOSED);
                    continue;
                }
            }
            let status = match spotify::status() {
                Ok(s) => {
                    last_err = None;
                    s
                }
                Err(e) => {
                    // -1743: the user declined, or hasn't allowed, Automation access.
                    let blocked = e.contains("-1743");
                    if last_err.as_deref() != Some(&e) {
                        eprintln!("lyricpip: spotify: {e}");
                        last_err = Some(e);
                    }
                    if blocked { Status::Blocked } else { Status::Idle }
                }
            };
            match &status {
                Status::Track(np) if current_id.as_deref() != Some(&np.id) => {
                    current_id = Some(np.id.clone());
                    let (id, liked_proxy, account) = (np.id.clone(), proxy.clone(), account.clone());
                    thread::spawn(move || match account.is_liked(&id) {
                        Ok(None) => {}
                        Ok(liked) => {
                            let _ = liked_proxy.send_event(UserEvent::Liked(Liked { id, liked, notice: None }));
                        }
                        Err(e) => eprintln!("lyricpip: liked: {e}"),
                    });
                    let (np, proxy) = (np.clone(), proxy.clone());
                    thread::spawn(move || {
                        let _ = proxy.send_event(UserEvent::Lyrics(lyrics::fetch(&np)));
                    });
                }
                Status::Idle | Status::Blocked => current_id = None,
                _ => {}
            }
            if proxy.send_event(UserEvent::Status(status)).is_err() {
                return; // event loop gone
            }
            thread::sleep(POLL);
        }
    });
}
