mod account;
mod likes;
mod lrc;
mod lyrics;
mod mac;
mod spotify;
mod store;
mod watcher;

use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use spotify::Status;
use watcher::Signal;
use std::sync::{Arc, Mutex};
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder},
    window::{Window, WindowBuilder},
};
use wry::{WebViewBuilder, WebViewBuilderExtDarwin};

const PAGE: &str = include_str!("ui.html");

const WIDTH: f64 = 400.0;
const HEIGHT: f64 = 260.0;
enum UserEvent {
    /// Spotify was opened (true) or quit (false).
    SpotifyOpen(bool),
    Hover(Option<(i32, i32)>),
    Status(Status),
    Lyrics(lyrics::Lyrics),
    Ipc(String),
    Liked(likes::Liked),
    /// macOS ended the page's process, usually to free memory.
    PageDied,
    ToggleHotkey,
}

/// The mouse's position inside the window in page pixels, or None when it's elsewhere.
///
/// For when the popup appears under a mouse that isn't moving; otherwise macOS reports moves.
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

/// `lyricpip --sign-in`: connect Spotify without having to like a song first. A running popup picks it up.
fn sign_in() -> Result<(), String> {
    let account = account::Account::new(store::path()?.with_file_name("spotify.json"));
    println!("Approve lyricpip in your browser. Waiting up to 5 minutes.");
    account.sign_in(|url| {
        let _ = std::process::Command::new("open").arg(url).status();
    })?;
    println!("Connected.");
    Ok(())
}

fn main() {
    if std::env::args().any(|a| a == "--sign-in") {
        if let Err(e) = sign_in() {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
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
    let died_proxy = proxy.clone();
    let likes_proxy = proxy.clone();
    let account = Arc::new(account::Account::new(
        store::path().expect("home folder").with_file_name("spotify.json"),
    ));
    let likes = likes::start(account, move |l| {
        let _ = likes_proxy.send_event(UserEvent::Liked(l));
    });
    let webview = WebViewBuilder::new()
        .with_transparent(true)
        // Let buttons respond to the first click even when another app has focus.
        .with_accept_first_mouse(true)
        .with_html(PAGE)
        .with_on_web_content_process_terminate_handler(move || {
            let _ = died_proxy.send_event(UserEvent::PageDied);
        })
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

    let watcher = watcher::start(proxy.clone(), likes.clone(), !background);
    let mtm = objc2::MainThreadMarker::new().expect("main thread");
    let tx = watcher.clone();
    let observers = mac::watch_spotify(mtm, move |event| {
        let _ = tx.send(Signal::Spotify(event));
    });
    let view = {
        use tao::platform::macos::WindowExtMacOS;
        // SAFETY: tao returns the window's live content view.
        unsafe { objc2::rc::Retained::retain(window.ns_view().cast::<objc2_app_kit::NSView>()) }.expect("content view")
    };
    let pointer_proxy = proxy.clone();
    let pointer_area = mac::watch_pointer(mtm, view, move |at| {
        let _ = pointer_proxy.send_event(UserEvent::Hover(at));
    });

    let mut visible = !background;
    let mut ready = false;
    // Latest payloads, replayed once the page reports it's ready.
    let mut last_status: Option<String> = None;
    let mut last_lyrics: Option<String> = None;
    let mut last_liked: Option<likes::Liked> = None;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let _keep_alive = (&hotkeys, &_lock, &observers, &pointer_area);
        let js = |call: &str, json: &str| {
            let _ = webview.evaluate_script(&format!("window.lp && window.lp.{call}({json})"));
        };

        let show = |visible: &mut bool, now: bool| {
            *visible = now;
            window.set_visible(now);
            let at = if now { pointer(&window) } else { None };
            js("hover", &serde_json::to_string(&at).unwrap());
        };
        let control = |command: String| {
            let _ = watcher.send(Signal::Control(command));
        };

        match event {
            Event::UserEvent(UserEvent::SpotifyOpen(open)) => {
                show(&mut visible, open);
            }
            Event::UserEvent(UserEvent::Hover(at)) => js("hover", &serde_json::to_string(&at).unwrap()),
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
                if ready {
                    js("liked", &serde_json::to_string(&l).unwrap());
                }
                // Kept as plain state: a replay shouldn't repeat the notice.
                last_liked = Some(likes::Liked { notice: None, seq: None, ..l });
            }
            Event::UserEvent(UserEvent::PageDied) => {
                ready = false;
                if let Err(e) = webview.load_html(PAGE) {
                    eprintln!("lyricpip: reload: {e}");
                }
            }
            Event::UserEvent(UserEvent::ToggleHotkey) => {
                let now = !visible;
                show(&mut visible, now);
                let _ = watcher.send(Signal::Visible(now));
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
                    if let Some(l) = &last_liked {
                        js("liked", &serde_json::to_string(l).unwrap());
                    }
                    let _ = watcher.send(Signal::Refresh);
                }
                "playpause" => control("playpause".into()),
                "next" => control("next track".into()),
                "prev" => control("previous track".into()),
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
                    show(&mut visible, false);
                    let _ = watcher.send(Signal::Visible(false));
                }
                other => {
                    if let Some(json) = other.strip_prefix("like:") {
                        if let Ok(r) = serde_json::from_str(json) {
                            let _ = likes.send(likes::Job::Click(r));
                        }
                    } else if let Some(t) = other.strip_prefix("seek:") {
                        // Parsed, not passed through: this ends up in an AppleScript.
                        if let Some(t) = t.parse::<f64>().ok().filter(|t| t.is_finite() && *t >= 0.0) {
                            control(format!("set player position to {t:.3}"));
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
    });
}
