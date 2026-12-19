//! Keeps the popup's idea of what's playing up to date. Sleeps until something happens.

use crate::{UserEvent, likes, lyrics, mac, spotify::{self, NowPlaying, Status}};
use std::{
    sync::{Arc, atomic::{AtomicU64, Ordering}, mpsc::{Receiver, RecvTimeoutError, Sender, channel}},
    thread,
    time::{Duration, Instant},
};
use tao::event_loop::EventLoopProxy;

pub enum Signal {
    Spotify(mac::Spotify),
    /// The popup was shown or hidden.
    Visible(bool),
    /// Run an AppleScript command, then report where that left things.
    Control(String),
    /// The page was (re)loaded and needs an up-to-date position.
    Refresh,
}

/// Spotify answers scripts a little after it launches, and may come back paused without saying so.
const STARTUP: Duration = Duration::from_secs(20);
/// Catches seeks made in Spotify itself, which it may not announce. Only while showing a playing song.
const CHECK_POSITION: Duration = Duration::from_secs(1);
/// After repeated failures, such as a missing permission.
const RETRY: Duration = Duration::from_secs(5);
/// Further than this from where the song should be by now means someone moved it.
const MOVED: f64 = 0.4;

/// Failed reads in a row before believing that nothing is playing.
const GIVE_UP: u32 = 3;

pub fn start(proxy: EventLoopProxy<UserEvent>, likes: Sender<likes::Job>, visible: bool) -> Sender<Signal> {
    let (tx, rx) = channel();
    thread::spawn(move || {
        let mut w = Watcher {
            proxy, likes, visible, open: false, opened: Instant::now(), track: None, playing: false, last: None, failures: 0, last_err: None,
            song: Arc::default(),
        };
        if mac::spotify_is_running() {
            w.open();
            w.refresh(None);
        } else {
            w.send(UserEvent::Status(Status::Idle));
        }
        w.run(rx);
    });
    tx
}

struct Watcher {
    proxy: EventLoopProxy<UserEvent>,
    likes: Sender<likes::Job>,
    visible: bool,
    open: bool,
    opened: Instant,
    track: Option<String>,
    playing: bool,
    /// The last answer, and when it came.
    last: Option<(NowPlaying, Instant)>,
    /// Reads that failed in a row.
    failures: u32,
    last_err: Option<String>,
    /// Counts songs, so lookups for an earlier one know to stop.
    song: Arc<AtomicU64>,
}

impl Watcher {
    fn run(&mut self, rx: Receiver<Signal>) {
        loop {
            let first = match self.next_check() {
                Some(wait) => rx.recv_timeout(wait),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let first = match first {
                Ok(s) => Some(s),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            // Spotify often announces one change several times; one look covers everything waiting.
            let mut look = first.is_none() && !self.position_checked();
            for signal in first.into_iter().chain(rx.try_iter()) {
                match signal {
                    Signal::Spotify(mac::Spotify::Opened) => { self.open(); look = true }
                    Signal::Spotify(mac::Spotify::Quit) => { self.quit(); look = false }
                    Signal::Spotify(mac::Spotify::Changed) | Signal::Refresh => look = true,
                    Signal::Visible(v) => { self.visible = v; look |= v }
                    Signal::Control(command) => { self.refresh(Some(&command)); look = false }
                }
            }
            // Spotify also announces its last pause while quitting; don't talk to it then.
            if look && self.open {
                self.refresh(None);
            }
        }
    }

    /// Cheaply confirms the song is where it should be, telling the page if not. False means that
    /// wasn't possible and a full look is needed.
    fn position_checked(&mut self) -> bool {
        if !self.playing || self.failures > 0 {
            return false;
        }
        let Some((np, at)) = &mut self.last else { return false };
        let Some(position) = mac::spotify_position() else { return false };
        let moved = has_moved(np.position + at.elapsed().as_secs_f64(), position);
        (np.position, *at) = (position, Instant::now());
        if moved {
            let status = Status::Track(np.clone());
            self.send(UserEvent::Status(status));
        }
        true
    }

    fn next_check(&self) -> Option<Duration> {
        next_check(self.open, self.visible, self.track.is_some(), self.playing, self.failures, self.opened.elapsed())
    }

    fn open(&mut self) {
        if !self.open {
            self.open = true;
            self.opened = Instant::now();
            self.visible = true;
            self.send(UserEvent::SpotifyOpen(true));
        }
    }

    fn quit(&mut self) {
        self.open = false;
        self.visible = false;
        self.track = None;
        self.last = None;
        self.send(UserEvent::SpotifyOpen(false));
        self.send(UserEvent::Status(Status::Idle));
    }

    fn refresh(&mut self, command: Option<&str>) {
        let status = match spotify::run(command) {
            Ok(s) => {
                self.last_err = None;
                self.failures = 0;
                s
            }
            Err(e) => {
                // -1743: the user declined, or hasn't allowed, Automation access.
                let blocked = e.contains("-1743");
                if self.last_err.as_ref() != Some(&e) {
                    eprintln!("lyricpip: spotify: {e}");
                    self.last_err = Some(e);
                }
                self.failures += 1;
                // A single bad answer mustn't wipe the lyrics or a half-finished tap-to-sync.
                if !blocked && self.failures < GIVE_UP {
                    return;
                }
                if blocked { Status::Blocked } else { Status::Idle }
            }
        };
        let new_track = match &status {
            Status::Track(np) => {
                self.playing = np.playing;
                self.last = Some((np.clone(), Instant::now()));
                (self.track.as_ref() != Some(&np.id)).then(|| np.clone())
            }
            Status::Idle | Status::Blocked => {
                self.track = None;
                self.last = None;
                None
            }
        };
        // Before the lookups start, so the page knows the song their answers belong to.
        self.send(UserEvent::Status(status));
        let Some(np) = new_track else { return };
        self.track = Some(np.id.clone());
        let _ = self.likes.send(likes::Job::Track(np.id.clone()));
        let mine = self.song.fetch_add(1, Ordering::SeqCst) + 1;
        let (proxy, song) = (self.proxy.clone(), self.song.clone());
        thread::spawn(move || {
            let mut wait = Duration::from_secs(3);
            let mut first = true;
            loop {
                let found = lyrics::fetch(&np);
                if song.load(Ordering::SeqCst) != mine {
                    return;
                }
                let failed = found.error.is_some();
                if first || !failed {
                    let _ = proxy.send_event(UserEvent::Lyrics(found));
                }
                if !failed {
                    return;
                }
                // Probably offline. Keep trying, ever less often, while this song is on.
                first = false;
                thread::sleep(wait);
                if song.load(Ordering::SeqCst) != mine {
                    return;
                }
                wait = (wait * 2).min(Duration::from_secs(300));
            }
        });
    }

    fn send(&self, event: UserEvent) {
        let _ = self.proxy.send_event(event);
    }
}

fn has_moved(expected: f64, reported: f64) -> bool {
    (reported - expected).abs() > MOVED
}

/// How long to wait before looking again unprompted, or None to sleep until told something.
fn next_check(open: bool, visible: bool, track: bool, playing: bool, failures: u32, since_open: Duration) -> Option<Duration> {
    if !open {
        None
    } else if (1..GIVE_UP).contains(&failures) || (!track && since_open < STARTUP) {
        Some(Duration::from_secs(1))
    } else if visible && failures > 0 {
        Some(RETRY)
    } else if visible && track && playing {
        Some(CHECK_POSITION)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_lag_is_not_a_seek() {
        assert!(!has_moved(60.0, 59.8));
        assert!(has_moved(60.0, 75.0) && has_moved(60.0, 2.0));
    }

    #[test]
    fn sleeps_unless_there_is_something_to_catch() {
        let late = STARTUP * 2;
        assert_eq!(next_check(false, true, false, false, 9, late), None, "Spotify closed");
        assert_eq!(next_check(true, false, true, true, 0, late), None, "popup hidden");
        assert_eq!(next_check(true, true, true, false, 0, late), None, "paused");
        assert_eq!(next_check(true, true, false, false, 0, late), None, "nothing loaded");
        assert_eq!(next_check(true, true, true, true, 0, late), Some(CHECK_POSITION));
        assert_eq!(next_check(true, true, false, false, 9, late), Some(RETRY), "waiting for permission");
        assert_eq!(next_check(true, false, true, true, 1, late), Some(Duration::from_secs(1)), "one bad answer");
        assert!(next_check(true, false, false, false, 0, Duration::ZERO).is_some(), "just opened");
    }
}
