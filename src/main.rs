mod lrc;
mod lyrics;
mod spotify;
mod store;

use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use spotify::Status;
use std::{sync::Mutex, thread, time::Duration};
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
    window::WindowBuilder,
};
use wry::WebViewBuilder;

const WIDTH: f64 = 400.0;
const HEIGHT: f64 = 260.0;
const POLL: Duration = Duration::from_millis(1000);

enum UserEvent {
    Status(Status),
    Lyrics(lyrics::Lyrics),
    Ipc(String),
    ToggleHotkey,
}

fn main() {
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        // No Dock icon / app switcher entry — it's a floating utility.
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }

    let window = WindowBuilder::new()
        .with_title("lyricpip")
        .with_inner_size(LogicalSize::new(WIDTH, HEIGHT))
        .with_decorations(false)
        .with_transparent(true)
        .with_always_on_top(true)
        .with_resizable(true)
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

    spawn_poller(proxy);

    let mut visible = true;
    let mut ready = false;
    // Latest payloads, replayed once the page reports it's ready.
    let mut last_status: Option<String> = None;
    let mut last_lyrics: Option<String> = None;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let _keep_alive = &hotkeys;
        let js = |call: &str, json: &str| {
            let _ = webview.evaluate_script(&format!("window.lp && window.lp.{call}({json})"));
        };

        match event {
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
                // Start of tap-to-sync: play from the top, with the keyboard on the popup.
                "restart" => {
                    window.set_focus();
                    let _ = webview.focus();
                    control(&control_proxy, "set player position to 0\nplay");
                }
                "drag" => {
                    let _ = window.drag_window();
                }
                "hide" => {
                    visible = false;
                    window.set_visible(false);
                }
                "quit" => *control_flow = ControlFlow::Exit,
                other => {
                    if let Some(t) = other.strip_prefix("seek:") {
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

/// Polls Spotify once a second; fetches lyrics on a separate thread whenever the track changes.
fn spawn_poller(proxy: EventLoopProxy<UserEvent>) {
    thread::spawn(move || {
        let mut current_id: Option<String> = None;
        let mut last_err: Option<String> = None;
        loop {
            let status = match spotify::status() {
                Ok(s) => {
                    last_err = None;
                    s
                }
                Err(e) => {
                    if last_err.as_deref() != Some(&e) {
                        eprintln!("lyricpip: spotify: {e}");
                        last_err = Some(e);
                    }
                    Status::Idle
                }
            };
            match &status {
                Status::Track(np) if current_id.as_deref() != Some(&np.id) => {
                    current_id = Some(np.id.clone());
                    let (np, proxy) = (np.clone(), proxy.clone());
                    thread::spawn(move || {
                        let _ = proxy.send_event(UserEvent::Lyrics(lyrics::fetch(&np)));
                    });
                }
                Status::Idle => current_id = None,
                _ => {}
            }
            if proxy.send_event(UserEvent::Status(status)).is_err() {
                return; // event loop gone
            }
            thread::sleep(POLL);
        }
    });
}
