//! Things macOS tells us about, so nothing has to be polled: Spotify opening, quitting and changing
//! track, and the mouse moving over a window that doesn't have focus.

use block2::RcBlock;
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Retained, autoreleasepool},
    runtime::{NSObjectProtocol, ProtocolObject},
};
use objc2_app_kit::{
    NSEvent, NSRunningApplication, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWorkspace,
    NSWorkspaceApplicationKey, NSWorkspaceDidLaunchApplicationNotification,
    NSWorkspaceDidTerminateApplicationNotification,
};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventSendOptions, NSDistributedNotificationCenter, NSNotification, NSNotificationCenter, NSObject, NSRect, NSString,
};
use std::ptr::NonNull;

const SPOTIFY: &str = "com.spotify.client";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Spotify {
    Opened,
    Quit,
    /// Play, pause or a new track.
    Changed,
}

/// Keeps observers registered for as long as it lives.
pub struct Observers(#[allow(dead_code)] Vec<Retained<ProtocolObject<dyn NSObjectProtocol>>>);

pub fn spotify_is_running() -> bool {
    autoreleasepool(|_| spotify_app().is_some())
}

fn spotify_app() -> Option<Retained<NSRunningApplication>> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&NSString::from_str(SPOTIFY)).firstObject()
}

/// Asks Spotify for its playback position in seconds. Costs a fraction of starting `osascript`, so it can
/// be done often. None if Spotify isn't running or doesn't answer; never launches it.
pub fn spotify_position() -> Option<f64> {
    // Called from a plain thread, where nothing else would free what AppKit autoreleases.
    autoreleasepool(|_| ask_position())
}

fn ask_position() -> Option<f64> {
    let code = u32::from_be_bytes;
    let app = spotify_app()?;
    let target = NSAppleEventDescriptor::descriptorWithProcessIdentifier(app.processIdentifier());
    // "player position of application", spelled out as an object specifier.
    let what = NSAppleEventDescriptor::recordDescriptor();
    what.setDescriptor_forKeyword(&NSAppleEventDescriptor::descriptorWithTypeCode(code(*b"prop")), code(*b"want"));
    what.setDescriptor_forKeyword(&NSAppleEventDescriptor::descriptorWithEnumCode(code(*b"prop")), code(*b"form"));
    what.setDescriptor_forKeyword(&NSAppleEventDescriptor::descriptorWithTypeCode(code(*b"pPos")), code(*b"seld"));
    what.setDescriptor_forKeyword(&NSAppleEventDescriptor::nullDescriptor(), code(*b"from"));
    let what = what.coerceToDescriptorType(code(*b"obj "))?;
    // -1 and 0: let the system pick the return ID, and no transaction.
    let get = NSAppleEventDescriptor::appleEventWithEventClass_eventID_targetDescriptor_returnID_transactionID(
        code(*b"core"), code(*b"getd"), Some(&target), -1, 0,
    );
    get.setParamDescriptor_forKeyword(&what, code(*b"----"));
    let options = NSAppleEventSendOptions::WaitForReply | NSAppleEventSendOptions::NeverInteract;
    let reply = get.sendEventWithOptions_timeout_error(options, 2.0).ok()?;
    let value = reply.paramDescriptorForKeyword(code(*b"----"))?;
    Some(value.doubleValue())
}

/// Calls `tell` on the main thread whenever something happens to Spotify.
pub fn watch_spotify(_: MainThreadMarker, tell: impl Fn(Spotify) + Clone + 'static) -> Observers {
    let workspace = NSWorkspace::sharedWorkspace().notificationCenter();
    let app_event = |event: Spotify| {
        let tell = tell.clone();
        move |n: &NSNotification| {
            let app = n
                .userInfo()
                .and_then(|info| info.objectForKey(unsafe { NSWorkspaceApplicationKey }))
                .and_then(|app| app.downcast::<NSRunningApplication>().ok());
            if app.and_then(|a| a.bundleIdentifier()).is_some_and(|id| id.to_string() == SPOTIFY) {
                tell(event);
            }
        }
    };
    let everyone = NSDistributedNotificationCenter::defaultCenter();
    let changed = NSString::from_str("com.spotify.client.PlaybackStateChanged");
    Observers(vec![
        observe(&workspace, unsafe { NSWorkspaceDidLaunchApplicationNotification }, app_event(Spotify::Opened)),
        observe(&workspace, unsafe { NSWorkspaceDidTerminateApplicationNotification }, app_event(Spotify::Quit)),
        observe(&everyone, &changed, move |_| tell(Spotify::Changed)),
    ])
}

fn observe(
    center: &NSNotificationCenter,
    name: &NSString,
    f: impl Fn(&NSNotification) + 'static,
) -> Retained<ProtocolObject<dyn NSObjectProtocol>> {
    let block = RcBlock::new(move |n: NonNull<NSNotification>| f(unsafe { n.as_ref() }));
    // With no queue, blocks run where the notification is posted: the main thread for all of these.
    unsafe { center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block) }
}

type Report = Box<dyn Fn(Option<(i32, i32)>)>;

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = (Report, Retained<NSView>)]
    struct Pointer;

    impl Pointer {
        #[unsafe(method(mouseEntered:))]
        fn entered(&self, event: &NSEvent) {
            self.report(event);
        }
        #[unsafe(method(mouseMoved:))]
        fn moved(&self, event: &NSEvent) {
            self.report(event);
        }
        #[unsafe(method(mouseExited:))]
        fn exited(&self, _event: &NSEvent) {
            (self.ivars().0)(None);
        }
    }
);

impl Pointer {
    fn report(&self, event: &NSEvent) {
        let (report, view) = self.ivars();
        // AppKit counts up from the bottom, the page down from the top.
        let at = event.locationInWindow();
        report(Some((at.x as i32, (view.frame().size.height - at.y) as i32)));
    }
}

/// Reports the mouse's position over `view` in page pixels, or None once it leaves. Unlike the page's
/// own hover events, this works while another app has focus.
pub fn watch_pointer(mtm: MainThreadMarker, view: Retained<NSView>, report: impl Fn(Option<(i32, i32)>) + 'static) -> impl Sized {
    let this = Pointer::alloc(mtm).set_ivars((Box::new(report) as Report, view.clone()));
    let pointer: Retained<Pointer> = unsafe { msg_send![super(this), init] };
    let options = NSTrackingAreaOptions::MouseEnteredAndExited
        | NSTrackingAreaOptions::MouseMoved
        | NSTrackingAreaOptions::ActiveAlways
        | NSTrackingAreaOptions::InVisibleRect;
    let area = unsafe {
        NSTrackingArea::initWithRect_options_owner_userInfo(
            NSTrackingArea::alloc(), NSRect::ZERO, options, Some(&pointer), None,
        )
    };
    view.addTrackingArea(&area);
    (pointer, area)
}

#[cfg(test)]
mod tests {
    /// Needs Spotify open with a song loaded: `cargo test -- --ignored`. Only reads.
    #[test]
    #[ignore]
    fn position_agrees_with_applescript() {
        let start = std::time::Instant::now();
        let ours = super::spotify_position().expect("a position");
        let took = start.elapsed();
        let out = std::process::Command::new("osascript")
            .args(["-e", "tell application \"Spotify\" to player position"])
            .output()
            .unwrap();
        let theirs: f64 = String::from_utf8(out.stdout).unwrap().trim().replace(',', ".").parse().unwrap();
        eprintln!("ours {ours:.2} in {took:?}, AppleScript a moment later {theirs:.2}");
        assert!((theirs - ours).abs() < 2.0);
    }
}
