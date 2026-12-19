//! Minimal LRC parser: `[mm:ss.xx]text`, multiple timestamps per line, metadata tags ignored.

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Line {
    /// Seconds from track start.
    pub t: f64,
    pub text: String,
    /// Estimated from the lines the user did time, rather than known.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guess: bool,
}

pub fn parse(lrc: &str) -> Vec<Line> {
    let mut out = Vec::new();
    for raw in lrc.lines() {
        let mut rest = raw.trim();
        let mut stamps = Vec::new();
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            match parse_stamp(&stripped[..end]) {
                Some(t) => stamps.push(t),
                None => break, // metadata tag like [ar:Artist] — not a lyric line
            }
            rest = &stripped[end + 1..];
        }
        let text = rest.trim().to_string();
        for t in stamps {
            out.push(Line { t, text: text.clone(), guess: false });
        }
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t));
    out
}

fn parse_stamp(s: &str) -> Option<f64> {
    let (m, sec) = s.split_once(':')?;
    let m: f64 = m.trim().parse().ok()?;
    let sec: f64 = sec.trim().replace(':', ".").parse().ok()?;
    Some(m * 60.0 + sec)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_lines() {
        let l = parse("[00:12.50] Hello\n[01:02.00]World");
        assert_eq!(l, vec![
            Line { t: 12.5, text: "Hello".into(), guess: false },
            Line { t: 62.0, text: "World".into(), guess: false },
        ]);
    }

    #[test]
    fn skips_metadata_and_keeps_empty_lines() {
        let l = parse("[ar:Someone]\n[ti:Song]\n[00:01.00]\n[00:02.00]x");
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].text, "");
    }

    #[test]
    fn expands_multiple_stamps_and_sorts() {
        let l = parse("[00:30.00][00:10.00]chorus\n[00:20.00]verse");
        let ts: Vec<f64> = l.iter().map(|x| x.t).collect();
        assert_eq!(ts, vec![10.0, 20.0, 30.0]);
        assert_eq!(l[0].text, "chorus");
    }
}
