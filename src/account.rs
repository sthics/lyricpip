//! Liked Songs, through Spotify's Web API. The desktop app's AppleScript can't do this.
//!
//! Signs in once in the browser (OAuth with PKCE, so only the public client ID is needed) and keeps
//! the refresh token in a file only this user can read.

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    sync::{Mutex, atomic::{AtomicU64, Ordering}},
    thread,
    time::{Duration, Instant},
};
use url::Url;

const SCOPES: &str = "user-library-read user-library-modify";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Default, Serialize, Deserialize)]
struct Config {
    client_id: String,
    /// Path of a loopback redirect URI registered in the app's dashboard.
    #[serde(default = "default_path")]
    redirect_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
}

fn default_path() -> String {
    "/callback".into()
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

#[derive(Default)]
struct Tokens {
    access: Option<(String, Instant)>,
    /// A newer refresh token than the file has, because writing it failed. The old one may be dead.
    unsaved: Option<String>,
}

pub struct Account {
    accounts_url: String,
    api_url: String,
    config: PathBuf,
    /// Also held while refreshing: a refresh token may only work once.
    tokens: Mutex<Tokens>,
    /// Bumped by each sign-in, so a new one replaces one that was abandoned in the browser.
    login: AtomicU64,
}

impl Account {
    pub fn new(config: PathBuf) -> Self {
        Self {
            accounts_url: "https://accounts.spotify.com".into(),
            api_url: "https://api.spotify.com/v1".into(),
            config,
            tokens: Mutex::default(),
            login: AtomicU64::new(0),
        }
    }

    /// `None` when not signed in, or when the item can't be liked (a local file, say).
    pub fn is_liked(&self, uri: &str) -> Result<Option<bool>, String> {
        if !uri.starts_with("spotify:track:") {
            return Ok(None);
        }
        let Some(body) = self.request("GET", "/me/library/contains", uri)? else { return Ok(None) };
        let found: Vec<bool> = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        Ok(found.first().copied())
    }

    /// Returns false when not signed in.
    pub fn set_liked(&self, uri: &str, liked: bool) -> Result<bool, String> {
        if !uri.starts_with("spotify:track:") {
            return Err("This one can't be liked".into());
        }
        let method = if liked { "PUT" } else { "DELETE" };
        Ok(self.request(method, "/me/library", uri)?.is_some())
    }

    fn request(&self, method: &str, path: &str, uri: &str) -> Result<Option<String>, String> {
        for retry in [false, true] {
            let Some(token) = self.token()? else { return Ok(None) };
            let req = agent()
                .request(method, &format!("{}{path}", self.api_url))
                .query("uris", uri)
                .set("Authorization", &format!("Bearer {token}"));
            // An empty body still sends Content-Length, which servers want on a PUT.
            let sent = if method == "GET" { req.call() } else { req.send_bytes(&[]) };
            match sent {
                Ok(r) => return r.into_string().map(Some).map_err(|e| e.to_string()),
                Err(ureq::Error::Status(401, _)) if !retry => self.tokens.lock().unwrap().access = None,
                Err(ureq::Error::Status(429, _)) => return Err("Spotify is busy. Try again soon".into()),
                Err(ureq::Error::Status(code, _)) => return Err(format!("Spotify said no ({code})")),
                Err(_) => return Err("Couldn't reach Spotify".into()),
            }
        }
        unreachable!("the second pass always returns")
    }

    fn token(&self) -> Result<Option<String>, String> {
        let mut tokens = self.tokens.lock().unwrap();
        if let Some((token, expires)) = &tokens.access
            && Instant::now() < *expires
        {
            return Ok(Some(token.clone()));
        }
        let mut config = self.load()?;
        if let Some(newer) = tokens.unsaved.clone() {
            config.refresh_token = Some(newer);
        }
        let Some(refresh) = config.refresh_token.clone() else { return Ok(None) };
        let sent = agent().post(&format!("{}/api/token", self.accounts_url)).send_form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", &refresh),
            ("client_id", &config.client_id),
        ]);
        match sent {
            Ok(r) => self.accept(&mut config, &mut tokens, r).map(Some),
            // Expired (after 6 months) or revoked: sign in again.
            Err(ureq::Error::Status(400, r)) => {
                if !r.into_string().is_ok_and(|b| b.contains("invalid_grant")) {
                    return Err("Spotify sign-in failed (400)".into());
                }
                config.refresh_token = None;
                tokens.unsaved = None;
                self.save(&config)?;
                Ok(None)
            }
            Err(ureq::Error::Status(code, _)) => Err(format!("Spotify sign-in failed ({code})")),
            Err(_) => Err("Couldn't reach Spotify".into()),
        }
    }

    fn accept(
        &self,
        config: &mut Config,
        tokens: &mut Tokens,
        response: ureq::Response,
    ) -> Result<String, String> {
        let body = response.into_string().map_err(|e| e.to_string())?;
        // Don't surface the parse error: it could quote the token.
        let t: TokenResponse = serde_json::from_str(&body).map_err(|_| "Unexpected sign-in reply")?;
        if t.refresh_token.is_some() {
            config.refresh_token = t.refresh_token;
        }
        if tokens.unsaved.is_some() || config.refresh_token != self.load().ok().and_then(|c| c.refresh_token) {
            tokens.unsaved = match self.save(config) {
                Ok(()) => None,
                Err(e) => {
                    eprintln!("lyricpip: {e}"); // carry on; the next refresh tries again
                    config.refresh_token.clone()
                }
            };
        }
        let expires = Instant::now() + Duration::from_secs(t.expires_in.saturating_sub(60));
        tokens.access = Some((t.access_token.clone(), expires));
        Ok(t.access_token)
    }

    /// Opens Spotify's sign-in page with `open` and waits for the browser to come back.
    /// Returns false if a newer sign-in replaced this one.
    pub fn sign_in(&self, open: impl FnOnce(&str)) -> Result<bool, String> {
        let mine = self.login.fetch_add(1, Ordering::SeqCst) + 1;
        let mut config = self.load()?;
        if config.client_id.is_empty() {
            return Err("No Spotify client ID set up".into());
        }
        let (verifier, state) = (random()?, random()?);
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        // With PKCE, Spotify accepts any loopback port as long as the path is registered.
        let redirect = format!(
            "http://{}{}",
            listener.local_addr().map_err(|e| e.to_string())?,
            config.redirect_path
        );
        let url = Url::parse_with_params(&format!("{}/authorize", self.accounts_url), [
            ("client_id", config.client_id.as_str()),
            ("response_type", "code"),
            ("redirect_uri", &redirect),
            ("scope", SCOPES),
            ("state", &state),
            ("code_challenge_method", "S256"),
            ("code_challenge", &challenge(&verifier)),
        ])
        .map_err(|e| e.to_string())?;
        open(url.as_str());

        let deadline = Instant::now() + LOGIN_TIMEOUT;
        let code = loop {
            if self.login.load(Ordering::SeqCst) != mine {
                return Ok(false);
            }
            if Instant::now() > deadline {
                return Err("Sign-in timed out".into());
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    if let Some(result) = answer(stream, &config.redirect_path, &state) {
                        break result?;
                    }
                }
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        };
        let response = agent()
            .post(&format!("{}/api/token", self.accounts_url))
            .send_form(&[
                ("grant_type", "authorization_code"),
                ("code", &code),
                ("redirect_uri", &redirect),
                ("client_id", &config.client_id),
                ("code_verifier", &verifier),
            ])
            .map_err(|e| match e {
                ureq::Error::Status(code, _) => format!("Spotify sign-in failed ({code})"),
                _ => "Couldn't reach Spotify".into(),
            })?;
        let mut tokens = self.tokens.lock().unwrap();
        self.accept(&mut config, &mut tokens, response)?;
        Ok(true)
    }

    fn load(&self) -> Result<Config, String> {
        match fs::read_to_string(&self.config) {
            Ok(s) => serde_json::from_str(&s).map_err(|_| "spotify.json is damaged".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn save(&self, config: &Config) -> Result<(), String> {
        let json = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
        let tmp = self.config.with_extension("json.tmp");
        let write = || -> std::io::Result<()> {
            let _ = fs::remove_file(&tmp); // so the mode below always applies
            let mut f = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
            f.write_all(json.as_bytes())?;
            fs::rename(&tmp, &self.config)
        };
        write().map_err(|e| format!("Couldn't save sign-in: {e}"))
    }
}

/// Handles one browser request. `None` means it wasn't the sign-in callback, so keep waiting.
fn answer(stream: TcpStream, path: &str, state: &str) -> Option<Result<String, String>> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut line = String::new();
    BufReader::new((&stream).take(8192)).read_line(&mut line).ok()?;
    let result = line.split(' ').nth(1).and_then(|target| callback(target, path, state));
    let (status, text) = match &result {
        Some(Ok(_)) => ("200 OK", "lyricpip is connected. You can close this tab."),
        Some(Err(_)) => ("200 OK", "lyricpip wasn't connected. You can close this tab."),
        None => ("404 Not Found", "Not found"),
    };
    let _ = write!(
        &stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    result
}

fn callback(target: &str, path: &str, state: &str) -> Option<Result<String, String>> {
    let url = Url::parse("http://127.0.0.1").ok()?.join(target).ok()?;
    let get = |key: &str| url.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
    // Anything without our state didn't come from the sign-in we started.
    if url.path() != path || get("state").as_deref() != Some(state) {
        return None;
    }
    Some(get("code").ok_or_else(|| "Sign-in was cancelled".into()))
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new().timeout(Duration::from_secs(10)).build()
}

fn random() -> Result<String, String> {
    let mut bytes = [0u8; 48];
    fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes)).map_err(|e| e.to_string())?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{Arc, mpsc};

    /// Serves canned (status, body) replies in order and reports each request it saw.
    pub fn fake_spotify(replies: Vec<(u16, &'static str)>) -> (String, mpsc::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for (status, body) in replies {
                let (stream, _) = listener.accept().unwrap();
                let mut r = BufReader::new(&stream);
                let (mut seen, mut len) = (String::new(), 0);
                loop {
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    if line.trim().is_empty() { break }
                    seen += &line;
                }
                let mut b = vec![0; len];
                r.read_exact(&mut b).unwrap();
                seen += &String::from_utf8(b).unwrap();
                tx.send(seen).unwrap();
                write!(&stream, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            }
        });
        (base, rx)
    }

    pub fn account(name: &str, base: &str, refresh: Option<&str>) -> Account {
        let dir = std::env::temp_dir().join(format!("lyricpip-account-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut a = Account::new(dir.join("spotify.json"));
        a.accounts_url = base.into();
        a.api_url = base.into();
        a.save(&Config { client_id: "cid".into(), redirect_path: "/api/auth/callback".into(), refresh_token: refresh.map(Into::into) }).unwrap();
        a
    }

    #[test]
    fn challenge_matches_the_rfc_7636_example() {
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn callback_needs_our_state() {
        assert_eq!(callback("/callback?code=a%2Fb&state=s", "/callback", "s"), Some(Ok("a/b".into())));
        assert_eq!(callback("/callback?code=x&state=other", "/callback", "s"), None);
        assert_eq!(callback("/favicon.ico", "/callback", "s"), None);
        assert!(callback("/callback?error=access_denied&state=s", "/callback", "s").unwrap().is_err());
    }

    #[test]
    fn signs_in_then_likes_and_unlikes() {
        use std::os::unix::fs::PermissionsExt;
        let (base, seen) = fake_spotify(vec![
            (200, r#"{"access_token":"at","expires_in":3600,"refresh_token":"rt"}"#),
            (200, ""), (200, "[true]"), (200, ""),
        ]);
        let a = account("signin", &base, None);
        let uri = "spotify:track:abc";
        assert_eq!(a.set_liked(uri, true), Ok(false), "not signed in yet");
        let ok = a.sign_in(|url| {
            let url = Url::parse(url).unwrap();
            let q = |k: &str| url.query_pairs().find(|(a, _)| a == k).unwrap().1.into_owned();
            let back = format!("{}?code=thecode&state={}", q("redirect_uri"), q("state"));
            assert!(back.contains("/api/auth/callback?code="));
            thread::spawn(move || ureq::get(&back).call().unwrap());
        });
        assert_eq!(ok, Ok(true));
        let exchange = seen.recv().unwrap();
        assert!(exchange.contains("code=thecode") && exchange.contains("code_verifier="));
        assert_eq!(fs::metadata(&a.config).unwrap().permissions().mode() & 0o777, 0o600);

        assert_eq!(a.set_liked(uri, true), Ok(true));
        let put = seen.recv().unwrap();
        assert!(put.starts_with("PUT /me/library?uris=spotify%3Atrack%3Aabc "), "{put}");
        assert!(put.contains("Bearer at") && put.to_lowercase().contains("content-length: 0"), "{put}");
        assert_eq!(a.is_liked(uri), Ok(Some(true)));
        assert!(seen.recv().unwrap().starts_with("GET /me/library/contains?uris="));
        assert_eq!(a.set_liked(uri, false), Ok(true));
        assert!(seen.recv().unwrap().starts_with("DELETE /me/library?uris="));
    }

    #[test]
    fn refreshes_keeps_the_new_token_and_retries_once_on_401() {
        let (base, seen) = fake_spotify(vec![
            (200, r#"{"access_token":"a1","expires_in":3600,"refresh_token":"r2"}"#),
            (401, ""),
            (200, r#"{"access_token":"a2","expires_in":3600}"#),
            (200, ""),
        ]);
        let a = account("refresh", &base, Some("r1"));
        assert_eq!(a.set_liked("spotify:track:x", true), Ok(true));
        let all: Vec<String> = (0..4).map(|_| seen.recv().unwrap()).collect();
        assert!(all[0].contains("refresh_token=r1") && all[2].contains("refresh_token=r2"));
        assert!(all[3].contains("Bearer a2"));
        assert_eq!(a.load().unwrap().refresh_token.as_deref(), Some("r2"));
    }

    #[test]
    fn a_token_that_cannot_be_saved_still_works() {
        let (base, seen) = fake_spotify(vec![
            (200, r#"{"access_token":"a1","expires_in":0,"refresh_token":"r2"}"#), (200, ""),
            (200, r#"{"access_token":"a2","expires_in":3600}"#), (200, ""),
        ]);
        let a = account("nosave", &base, Some("r1"));
        let block = a.config.with_extension("json.tmp");
        fs::create_dir_all(block.join("in the way")).unwrap();
        assert_eq!(a.set_liked("spotify:track:x", true), Ok(true));
        fs::remove_dir_all(&block).unwrap();
        assert_eq!(a.set_liked("spotify:track:x", true), Ok(true));
        let all: Vec<String> = (0..4).map(|_| seen.recv().unwrap()).collect();
        assert!(all[2].contains("refresh_token=r2"));
        assert_eq!(a.load().unwrap().refresh_token.as_deref(), Some("r2"), "saved once possible");
    }

    /// Needs a real sign-in and Spotify open: `cargo test -- --ignored`. Only reads.
    #[test]
    #[ignore]
    fn reads_the_real_library() {
        let a = Account::new(crate::store::path().unwrap().with_file_name("spotify.json"));
        let saved = a.request("GET", "/me/tracks?limit=1", "").unwrap().expect("signed in");
        let saved: serde_json::Value = serde_json::from_str(&saved).unwrap();
        let track = &saved["items"][0]["track"];
        let liked = a.is_liked(track["uri"].as_str().expect("a liked song")).unwrap();
        eprintln!("most recently liked, {}: {liked:?}", track["name"]);
        assert_eq!(liked, Some(true));
        if let Ok(crate::spotify::Status::Track(np)) = crate::spotify::run(None) {
            eprintln!("playing now, {:?}: {:?}", np.title, a.is_liked(&np.id).unwrap());
        }
    }

    #[test]
    fn expired_sign_in_is_forgotten() {
        let (base, _seen) = fake_spotify(vec![(400, r#"{"error":"invalid_grant"}"#)]);
        let a = account("expired", &base, Some("old"));
        assert_eq!(a.set_liked("spotify:track:x", true), Ok(false));
        assert!(a.load().unwrap().refresh_token.is_none());
    }

    #[test]
    fn a_second_sign_in_replaces_the_first() {
        let a = Arc::new(account("twice", "http://127.0.0.1:9", None));
        let (tx, rx) = mpsc::channel();
        let b = a.clone();
        let first = thread::spawn(move || b.sign_in(move |_| tx.send(()).unwrap()));
        rx.recv().unwrap();
        a.login.fetch_add(1, Ordering::SeqCst);
        assert_eq!(first.join().unwrap(), Ok(false));
    }
}
