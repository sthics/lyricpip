//! Lyrics lookup via LRCLIB (https://lrclib.net) — free, keyless, has synced (timestamped) lyrics.

use crate::lrc::{self, Line};
use crate::spotify::NowPlaying;
use crate::store;
use serde::Deserialize;
use std::time::Duration;

const BASE: &str = "https://lrclib.net/api";
const UA: &str = concat!("lyricpip/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Default, serde::Serialize)]
pub struct Lyrics {
    pub id: String,
    pub synced: Option<Vec<Line>>,
    pub plain: Option<String>,
    pub instrumental: bool,
    /// The user's saved nudge, in seconds.
    pub offset: f64,
    pub error: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    #[serde(default)]
    instrumental: bool,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
}

impl Record {
    fn has_lyrics(&self) -> bool {
        self.instrumental || self.synced_lyrics.is_some() || self.plain_lyrics.is_some()
    }
}

pub fn fetch(np: &NowPlaying) -> Lyrics {
    let mut out = Lyrics { id: np.id.clone(), ..Default::default() };
    match store::path().and_then(|p| store::get(&p, &np.id)) {
        Ok(saved) => {
            out.offset = saved.offset;
            if saved.lines.is_some() {
                out.synced = saved.lines; // the user's own timing wins
                return out;
            }
        }
        Err(e) => eprintln!("lyricpip: saved songs: {e}"),
    }
    match lookup(np) {
        Ok(Some(r)) => {
            out.instrumental = r.instrumental;
            out.synced = r.synced_lyrics.map(|s| lrc::parse(&s)).filter(|v| !v.is_empty());
            out.plain = r.plain_lyrics.filter(|s| !s.trim().is_empty());
        }
        Ok(None) => {}
        Err(e) => out.error = Some(e),
    }
    out
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(10))
        .user_agent(UA)
        .build()
}

fn lookup(np: &NowPlaying) -> Result<Option<Record>, String> {
    let agent = agent();

    // 1) Exact signature match (LRCLIB matches duration within ±2s).
    let exact = agent
        .get(&format!("{BASE}/get"))
        .query("track_name", &np.title)
        .query("artist_name", &np.artist)
        .query("album_name", &np.album)
        .query("duration", &np.duration.round().to_string())
        .call();
    match exact {
        Ok(resp) => {
            let r: Record = read_json(resp)?;
            if r.has_lyrics() {
                return Ok(Some(r));
            }
        }
        Err(ureq::Error::Status(404, _)) => {}
        Err(e) => return Err(e.to_string()),
    }

    // 2) Fuzzy search with a cleaned-up title; prefer synced, closest duration.
    let resp = agent
        .get(&format!("{BASE}/search"))
        .query("track_name", &clean_title(&np.title))
        .query("artist_name", &np.artist)
        .call()
        .map_err(|e| e.to_string())?;
    let results: Vec<SearchRecord> = read_json(resp)?;
    let best = results
        .into_iter()
        .filter(|r| r.rec.has_lyrics())
        .min_by(|a, b| score(a, np).total_cmp(&score(b, np)));
    Ok(best.map(|r| r.rec))
}

#[derive(Deserialize)]
struct SearchRecord {
    #[serde(default)]
    duration: f64,
    #[serde(flatten)]
    rec: Record,
}

/// Lower is better: duration distance, with a big penalty for unsynced results.
fn score(r: &SearchRecord, np: &NowPlaying) -> f64 {
    let unsynced = if r.rec.synced_lyrics.is_some() { 0.0 } else { 1000.0 };
    (r.duration - np.duration).abs() + unsynced
}

fn read_json<T: serde::de::DeserializeOwned>(resp: ureq::Response) -> Result<T, String> {
    let body = resp.into_string().map_err(|e| e.to_string())?;
    serde_json::from_str(&body).map_err(|e| e.to_string())
}

/// "Song - Remastered 2011" / "Song (feat. X)" / "Song - Live" → "Song"
pub fn clean_title(title: &str) -> String {
    let mut t = title;
    if let Some(i) = t.find(" - ") {
        t = &t[..i];
    }
    // ASCII-lowercase keeps byte offsets identical to `t`.
    let lower = t.to_ascii_lowercase();
    for marker in ["(feat", "[feat", "(with ", "(ft.", "(remaster", "(live"] {
        if let Some(i) = lower.find(marker) {
            t = &t[..i];
            break;
        }
    }
    t.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::clean_title;

    #[test]
    fn cleans_titles() {
        assert_eq!(clean_title("Here Comes the Sun - Remastered 2009"), "Here Comes the Sun");
        assert_eq!(clean_title("Song (feat. Someone)"), "Song");
        assert_eq!(clean_title("Plain"), "Plain");
    }
}
