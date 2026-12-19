//! Runs everything about Liked Songs on one thread, in order, so quick clicks can't overtake each other.

use crate::account::Account;
use std::{
    collections::VecDeque,
    sync::{Arc, mpsc::{Receiver, RecvTimeoutError, Sender, channel}},
    thread,
    time::{Duration, Instant},
};

/// What the heart should show. `liked` is None when unknown, e.g. not signed in.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Liked {
    pub id: String,
    pub liked: Option<bool>,
    pub notice: Option<String>,
    /// The click this answers, so the page can ignore answers to older ones. None for a lookup.
    pub seq: Option<u64>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Click {
    id: String,
    on: bool,
    seq: u64,
}

pub enum Job {
    /// A new song started: find out whether it's liked.
    Track(String),
    Click(Click),
    SignedIn(Click),
}

const RETRIES: u32 = 5;

struct Worker<F, O> {
    account: Arc<Account>,
    tell: F,
    open: O,
    jobs: Sender<Job>,
    current: Option<String>,
    retry: Option<(Instant, u32)>,
    backoff: Duration,
}

pub fn start(account: Arc<Account>, tell: impl Fn(Liked) + Clone + Send + 'static) -> Sender<Job> {
    let open = |url: &str| {
        let _ = std::process::Command::new("open").arg(url).status();
    };
    let (tx, rx) = channel();
    let jobs = tx.clone();
    thread::spawn(move || {
        Worker { account, tell, open, jobs, current: None, retry: None, backoff: Duration::from_secs(5) }.run(rx)
    });
    tx
}

impl<F: Fn(Liked) + Clone + Send + 'static, O: Fn(&str) + Clone + Send + 'static> Worker<F, O> {
    fn run(mut self, rx: Receiver<Job>) {
        loop {
            let first = match self.retry {
                Some((at, _)) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match first {
                Ok(job) => {
                    let mut queue: VecDeque<Job> = [job].into_iter().chain(rx.try_iter()).collect();
                    while let Some(job) = queue.pop_front() {
                        // Only the last of several waiting clicks on a song matters.
                        let outdated = matches!(&job, Job::Click(c) if queue.iter().any(|j| matches!(j, Job::Click(d) if d.id == c.id)));
                        if !outdated {
                            self.handle(job);
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => self.look_up(),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    fn handle(&mut self, job: Job) {
        match job {
            Job::Track(id) => {
                self.current = Some(id);
                self.retry = None;
                self.look_up();
            }
            Job::Click(c) => self.click(c, true),
            Job::SignedIn(c) => {
                let id = c.id.clone();
                self.click(c, false);
                // The song may have changed while signing in, and couldn't be checked until now.
                if self.current.as_ref() != Some(&id) {
                    self.look_up();
                }
            }
        }
    }

    fn look_up(&mut self) {
        let Some(id) = self.current.clone() else { return };
        match self.account.is_liked(&id) {
            Ok(liked) => {
                self.retry = None;
                if liked.is_some() {
                    (self.tell)(Liked { id, liked, notice: None, seq: None });
                }
            }
            Err(e) => {
                let n = self.retry.map_or(0, |(_, n)| n);
                if n == 0 {
                    eprintln!("lyricpip: liked: {e}");
                }
                self.retry = (n < RETRIES).then(|| (Instant::now() + self.backoff * 2u32.pow(n), n + 1));
            }
        }
    }

    fn click(&self, c: Click, may_sign_in: bool) {
        let answer = |liked: bool, notice: String| Liked { id: c.id.clone(), liked: Some(liked), notice: Some(notice), seq: Some(c.seq) };
        match self.account.set_liked(&c.id, c.on) {
            Ok(true) => (self.tell)(answer(c.on, if c.on { "Added to Liked Songs" } else { "Removed from Liked Songs" }.into())),
            Ok(false) if may_sign_in => {
                (self.tell)(answer(!c.on, "Sign in on your browser".into()));
                // Waits on the user, so not on this thread.
                let (account, tell, open, jobs) = (self.account.clone(), self.tell.clone(), self.open.clone(), self.jobs.clone());
                thread::spawn(move || match account.sign_in(open) {
                    Ok(true) => {
                        let _ = jobs.send(Job::SignedIn(c));
                    }
                    Ok(false) => {} // a newer sign-in took over
                    Err(e) => {
                        eprintln!("lyricpip: sign-in: {e}");
                        tell(Liked { id: c.id, liked: Some(!c.on), notice: Some(e), seq: Some(c.seq) });
                    }
                });
            }
            Ok(false) => (self.tell)(answer(!c.on, "Sign-in didn't work. Try again".into())),
            Err(e) => {
                eprintln!("lyricpip: like: {e}");
                (self.tell)(answer(!c.on, e));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::tests::{account, fake_spotify};

    const TOKEN: &str = r#"{"access_token":"a","expires_in":3600,"refresh_token":"r2"}"#;

    fn worker(account: Account, jobs: Vec<Job>) -> (Sender<Job>, Receiver<Liked>) {
        let (tx, rx) = channel();
        for j in jobs {
            tx.send(j).unwrap();
        }
        let (told, heard) = channel();
        let w = Worker {
            account: Arc::new(account), tell: move |l| told.send(l).unwrap(), open: |_: &str| {}, jobs: tx.clone(),
            current: None, retry: None, backoff: Duration::from_millis(1),
        };
        thread::spawn(move || w.run(rx));
        (tx, heard)
    }
    fn click(on: bool, seq: u64) -> Job {
        Job::Click(Click { id: "spotify:track:x".into(), on, seq })
    }

    #[test]
    fn only_the_last_of_several_quick_clicks_is_sent() {
        let (base, seen) = fake_spotify(vec![(200, TOKEN), (200, "")]);
        let (_tx, heard) = worker(account("quick", &base, Some("r1")), vec![click(true, 1), click(false, 2), click(true, 3), click(false, 4)]);
        let l = heard.recv().unwrap();
        assert_eq!((l.liked, l.seq), (Some(false), Some(4)));
        seen.recv().unwrap();
        assert!(seen.recv().unwrap().starts_with("DELETE"));
    }

    #[test]
    fn a_failed_lookup_is_retried() {
        let (base, _seen) = fake_spotify(vec![(200, TOKEN), (500, ""), (500, ""), (200, "[true]")]);
        let (_tx, heard) = worker(account("retry", &base, Some("r1")), vec![Job::Track("spotify:track:x".into())]);
        assert_eq!(heard.recv().unwrap().liked, Some(true));
    }
}
