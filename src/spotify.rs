//! Reads the Spotify desktop app's current track via AppleScript (no API credentials needed).

use std::process::Command;

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Status {
    /// Spotify isn't running, or nothing is loaded.
    Idle,
    /// macOS hasn't given us permission to control Spotify.
    Blocked,
    Track(NowPlaying),
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct NowPlaying {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// Seconds.
    pub duration: f64,
    /// Seconds.
    pub position: f64,
    pub playing: bool,
    /// Cover image URL; empty when there isn't one (e.g. local files).
    pub artwork: String,
}

// Check `is running` first so polling never launches Spotify.
const SCRIPT: &str = r#"
if application "Spotify" is running then
  tell application "Spotify"
    if player state is stopped then return "IDLE"
    set t to current track
    set art to ""
    try
      set art to artwork url of t
      if art is missing value then set art to ""
    end try
    return (id of t) & tab & (name of t) & tab & (artist of t) & tab & (album of t) & tab & ((duration of t) as string) & tab & ((player position) as string) & tab & ((player state) as string) & tab & art
  end tell
else
  return "IDLE"
end if
"#;

const PROCESS: &str = "Spotify";

/// Cheap check that, unlike AppleScript, needs no permission and can't launch Spotify.
pub fn is_running() -> bool {
    Command::new("pgrep").args(["-x", PROCESS]).output().is_ok_and(|o| o.status.success())
}

pub fn status() -> Result<Status, String> {
    let out = Command::new("osascript")
        .args(["-e", SCRIPT])
        .output()
        .map_err(|e| format!("osascript: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    parse(&String::from_utf8_lossy(&out.stdout))
}

/// Runs a playback command. Does nothing if Spotify isn't running (rather than launching it).
pub fn control(command: &str) -> Result<(), String> {
    let script = format!(
        "if application \"Spotify\" is running then\ntell application \"Spotify\"\n{command}\nend tell\nend if"
    );
    let out = Command::new("osascript")
        .args(["-e", &script])
        .output()
        .map_err(|e| format!("osascript: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

pub fn parse(raw: &str) -> Result<Status, String> {
    let raw = raw.trim_end_matches(['\n', '\r']);
    if raw.trim() == "IDLE" || raw.trim().is_empty() {
        return Ok(Status::Idle);
    }
    let f: Vec<&str> = raw.split('\t').collect();
    if f.len() != 8 {
        return Err(format!("unexpected osascript output: {raw:?}"));
    }
    // Some locales format reals with a decimal comma.
    let num = |s: &str| s.trim().replace(',', ".").parse::<f64>().map_err(|e| format!("{s:?}: {e}"));
    Ok(Status::Track(NowPlaying {
        id: f[0].to_string(),
        title: f[1].to_string(),
        artist: f[2].to_string(),
        album: f[3].to_string(),
        duration: num(f[4])? / 1000.0,
        position: num(f[5])?,
        playing: f[6].trim() == "playing",
        artwork: f[7].trim().to_string(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_track() {
        let s = parse("spotify:track:abc\tSong\tArtist\tAlbum\t215000\t12.5\tplaying\thttps://example.com/a.jpg\n").unwrap();
        let Status::Track(np) = s else { panic!() };
        assert_eq!(np.title, "Song");
        assert_eq!(np.duration, 215.0);
        assert_eq!(np.position, 12.5);
        assert!(np.playing);
        assert_eq!(np.artwork, "https://example.com/a.jpg");
    }

    #[test]
    fn handles_decimal_comma_and_pause() {
        let s = parse("id\tA\tB\tC\t1000\t3,25\tpaused\t").unwrap();
        let Status::Track(np) = s else { panic!() };
        assert_eq!(np.position, 3.25);
        assert!(!np.playing);
    }

    #[test]
    fn idle() {
        assert_eq!(parse("IDLE\n").unwrap(), Status::Idle);
    }
}
