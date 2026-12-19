//! Per-song tweaks kept on this Mac: a timing nudge, and line times the user tapped in.

use crate::lrc::Line;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::{Path, PathBuf}};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    /// Seconds added to every line time; positive shows lyrics later.
    #[serde(default)]
    pub offset: f64,
    #[serde(default)]
    pub lines: Option<Vec<Line>>,
}

/// What the page sends: `lines` is omitted for a nudge, which keeps any tapped times.
#[derive(Debug, Deserialize)]
pub struct Change {
    pub id: String,
    pub offset: f64,
    pub lines: Option<Vec<Line>>,
}

type Songs = BTreeMap<String, Saved>;

pub fn path() -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
    Ok(PathBuf::from(home).join("Library/Application Support/lyricpip/songs.json"))
}

fn load(path: &Path) -> Result<Songs, String> {
    match fs::read_to_string(path) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Songs::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub fn get(path: &Path, id: &str) -> Result<Saved, String> {
    Ok(load(path)?.remove(id).unwrap_or_default())
}

/// An unreadable file is an error, never overwritten: it may hold times the user tapped in.
pub fn apply(path: &Path, change: Change) -> Result<(), String> {
    let mut songs = load(path)?;
    let entry = songs.entry(change.id.clone()).or_default();
    entry.offset = change.offset;
    if change.lines.is_some() {
        entry.lines = change.lines;
    }
    if *entry == Saved::default() {
        songs.remove(&change.id);
    }
    let json = serde_json::to_string_pretty(&songs).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    let write = || -> io::Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        fs::write(&tmp, json)?;
        fs::rename(&tmp, path)
    };
    write().map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lyricpip-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("songs.json")
    }
    fn change(offset: f64, lines: Option<Vec<Line>>) -> Change {
        Change { id: "a".into(), offset, lines }
    }

    #[test]
    fn nudge_keeps_tapped_lines() {
        let p = temp("nudge");
        let lines = vec![
            Line { t: 1.5, text: "x".into(), guess: false },
            Line { t: 4.0, text: "y".into(), guess: true },
        ];
        apply(&p, change(0.0, Some(lines.clone()))).unwrap();
        apply(&p, change(-0.5, None)).unwrap();
        assert_eq!(get(&p, "a").unwrap(), Saved { offset: -0.5, lines: Some(lines) });
        assert_eq!(get(&p, "other").unwrap(), Saved::default());
    }

    #[test]
    fn nudging_back_to_zero_forgets_the_song() {
        let p = temp("zero");
        apply(&p, change(0.5, None)).unwrap();
        apply(&p, change(0.0, None)).unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "{}");
    }

    #[test]
    fn never_overwrites_an_unreadable_file() {
        let p = temp("corrupt");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, "oops").unwrap();
        assert!(apply(&p, change(0.5, None)).is_err());
        assert_eq!(fs::read_to_string(&p).unwrap(), "oops");
    }
}
