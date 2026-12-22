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
    Ok(pick(parse_search(&resp.into_string().map_err(|e| e.to_string())?)?, np.duration))
}

/// Skips entries that don't parse, so one odd one can't spoil the rest.
fn parse_search(body: &str) -> Result<Vec<SearchRecord>, String> {
    let all: Vec<serde_json::Value> = serde_json::from_str(body).map_err(|e| e.to_string())?;
    Ok(all.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect())
}

#[derive(Deserialize)]
struct SearchRecord {
    /// Some entries have no length.
    #[serde(default)]
    duration: Option<f64>,
    #[serde(flatten)]
    rec: Record,
}

/// Another recording's times won't fit this one, so they only count this close to its length.
const SAME_RECORDING: f64 = 3.0;

/// The closest match with usable times, else the closest with words.
fn pick(results: Vec<SearchRecord>, duration: f64) -> Option<Record> {
    let off = |r: &SearchRecord| r.duration.map_or(f64::INFINITY, |d| (d - duration).abs());
    let mut best = results
        .into_iter()
        .filter(|r| r.rec.has_lyrics())
        .min_by(|a, b| {
            let rank = |r: &SearchRecord| (!(r.rec.synced_lyrics.is_some() && off(r) <= SAME_RECORDING), off(r));
            let (a, b) = (rank(a), rank(b));
            a.0.cmp(&b.0).then(a.1.total_cmp(&b.1))
        })?;
    if off(&best) > SAME_RECORDING
        && let Some(synced) = best.rec.synced_lyrics.take()
        && best.rec.plain_lyrics.is_none()
    {
        let words: Vec<String> = lrc::parse(&synced).into_iter().map(|l| l.text).collect();
        best.rec.plain_lyrics = Some(words.join("\n"));
    }
    Some(best.rec)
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
    use super::*;

    fn rec(duration: f64, synced: Option<&str>, plain: Option<&str>) -> SearchRecord {
        SearchRecord {
            duration: Some(duration),
            rec: Record { instrumental: false, synced_lyrics: synced.map(Into::into), plain_lyrics: plain.map(Into::into) },
        }
    }

    #[test]
    fn odd_entries_do_not_spoil_a_search() {
        let body = r#"[
            {"duration": null, "instrumental": false, "plainLyrics": "a", "syncedLyrics": "[00:01.00]a"},
            {"duration": 168.0, "instrumental": null, "plainLyrics": "b", "syncedLyrics": "[00:01.00]b"},
            {"duration": 168.0, "instrumental": false, "plainLyrics": "c", "syncedLyrics": "[00:01.00]c"}
        ]"#;
        let results = parse_search(body).unwrap();
        assert_eq!(results.len(), 2, "the length-less entry is kept, the broken one skipped");
        assert_eq!(pick(results, 167.7).unwrap().plain_lyrics.as_deref(), Some("c"));
    }

    #[test]
    fn times_from_another_recording_are_not_used() {
        let live = pick(vec![rec(210.0, Some("[00:01.00]hi\n[00:02.00]there"), None)], 400.0).unwrap();
        assert!(live.synced_lyrics.is_none());
        assert_eq!(live.plain_lyrics.as_deref(), Some("hi\nthere"));
    }

    #[test]
    fn prefers_times_that_fit_then_the_closest_words() {
        let r = pick(vec![rec(200.0, None, Some("exact")), rec(202.0, Some("[00:01.00]a"), None)], 200.0).unwrap();
        assert!(r.synced_lyrics.is_some());
        let r = pick(vec![rec(300.0, Some("[00:01.00]a"), None), rec(201.0, None, Some("near"))], 200.0).unwrap();
        assert_eq!(r.plain_lyrics.as_deref(), Some("near"));
    }

    #[test]
    fn cleans_titles() {
        assert_eq!(clean_title("Here Comes the Sun - Remastered 2009"), "Here Comes the Sun");
        assert_eq!(clean_title("Song (feat. Someone)"), "Song");
        assert_eq!(clean_title("Plain"), "Plain");
    }
}
