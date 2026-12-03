//! The AutoEq results index (`results/INDEX.md`) and headphone search.
//!
//! Each entry line looks like
//! `- [Sennheiser HD 600](./oratory1990/over-ear/Sennheiser%20HD%20600) by oratory1990`
//! (optionally `... by crinacle on GRAS 43AG-7`). The same model often appears
//! once per measurement source; search ranks better matches and better-regarded
//! sources first.

use serde::{Deserialize, Serialize};

/// One headphone measurement in the index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    /// Who measured it (oratory1990, crinacle, ...).
    pub source: String,
    /// Measurement rig, when the source used several.
    pub rig: Option<String>,
    /// Percent-encoded folder path relative to `results/`, as written in the index.
    pub path: String,
}

impl Entry {
    /// `"Sennheiser HD 600 (oratory1990)"` or with the rig when present.
    pub fn label(&self) -> String {
        match &self.rig {
            Some(rig) => format!("{} ({} on {rig})", self.name, self.source),
            None => format!("{} ({})", self.name, self.source),
        }
    }

    /// Folder path segments, decoded.
    pub fn segments(&self) -> Vec<String> {
        self.path.split('/').map(percent_decode).collect()
    }
}

/// Sources in order of preference when the same model was measured by several.
const SOURCE_PREFERENCE: &[&str] = &[
    "oratory1990",
    "crinacle",
    "Rtings",
    "Innerfidelity",
    "Headphone.com Legacy",
    "HypetheSonics",
    "Super Review",
];

pub fn parse_index(markdown: &str) -> Vec<Entry> {
    markdown.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<Entry> {
    let rest = line.strip_prefix("- [")?;
    let split = rest.find("](./")?;
    let name = rest[..split].trim();
    let after = &rest[split + 4..];
    // The path may itself contain ')' (e.g. "(ANC%20Off)"), so split on ") by ".
    let by = after.find(") by ")?;
    let path = after[..by].trim_end_matches('/');
    let credit = after[by + 5..].trim();
    let (source, rig) = match credit.split_once(" on ") {
        Some((s, r)) => (s.trim(), Some(r.trim().to_string())),
        None => (credit, None),
    };
    if name.is_empty() || source.is_empty() || !is_safe_path(path) {
        return None;
    }
    Some(Entry {
        name: name.to_string(),
        source: source.to_string(),
        rig,
        path: path.to_string(),
    })
}

/// Index data comes from the network: refuse anything that could escape the
/// results folder or the cache directory.
fn is_safe_path(path: &str) -> bool {
    !path.is_empty()
        && path.split('/').all(|seg| {
            let decoded = percent_decode(seg);
            !decoded.is_empty()
                && decoded != "."
                && decoded != ".."
                && !decoded.contains(['/', '\\', '\0'])
        })
}

pub(crate) fn percent_decode(s: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        (b as char).to_digit(16).map(|d| d as u8)
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push(hi << 4 | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn normalize(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Entries matching `query` (case and punctuation ignored), best first: exact
/// name, then names starting with the query, then names containing every query
/// word as a word prefix or containing the query with spaces ignored ("hd600"
/// finds "HD 600"). Ties go to preferred sources and shorter names.
pub fn search<'a>(entries: &'a [Entry], query: &str) -> Vec<&'a Entry> {
    let q = normalize(query);
    if q.is_empty() {
        return Vec::new();
    }
    let words: Vec<&str> = q.split(' ').collect();
    let compact_query: String = q.split(' ').collect();
    let mut hits: Vec<(u8, usize, usize, &Entry)> = entries
        .iter()
        .filter_map(|e| {
            let name = normalize(&e.name);
            // Whole-word prefix match: "hd 6" matches "hd 600" but "600" does not match "6000".
            let name_words: Vec<&str> = name.split(' ').collect();
            let all_words = words
                .iter()
                .all(|w| name_words.iter().any(|nw| nw.starts_with(w)));
            let rank = if name == q {
                0
            } else if name.starts_with(&q) {
                1
            } else if all_words || name_words.concat().contains(&compact_query) {
                2
            } else {
                return None;
            };
            let source = SOURCE_PREFERENCE
                .iter()
                .position(|s| s.eq_ignore_ascii_case(&e.source))
                .unwrap_or(SOURCE_PREFERENCE.len());
            Some((rank, source, e.name.len(), e))
        })
        .collect();
    hits.sort_by(|a, b| (a.0, a.1, a.2, &a.3.name).cmp(&(b.0, b.1, b.2, &b.3.name)));
    hits.into_iter().map(|h| h.3).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = "\
# Index
This is a list of all equalization profiles.

- [Sennheiser HD 600](./crinacle/GRAS%2043AG-7%20over-ear/Sennheiser%20HD%20600) by crinacle on GRAS 43AG-7
- [Sennheiser HD 600](./oratory1990/over-ear/Sennheiser%20HD%20600) by oratory1990
- [Sennheiser HD 6XX](./Rtings/over-ear/Sennheiser%20HD%206XX) by Rtings
- [Sennheiser HD 660S](./oratory1990/over-ear/Sennheiser%20HD%20660S) by oratory1990
- [1MORE Aero (ANC Off)](./HypetheSonics/GRAS%20RA0045%20in-ear/1MORE%20Aero%20(ANC%20Off)) by HypetheSonics on GRAS RA0045
- [Evil](./../../etc/passwd) by nobody
- [Evil 2](./ok/%2E%2E/x) by nobody
";

    #[test]
    fn parses_entries_and_drops_unsafe_paths() {
        let entries = parse_index(INDEX);
        assert_eq!(entries.len(), 5);
        let aero = &entries[4];
        assert_eq!(aero.name, "1MORE Aero (ANC Off)");
        assert_eq!(aero.rig.as_deref(), Some("GRAS RA0045"));
        assert_eq!(aero.segments().last().unwrap(), "1MORE Aero (ANC Off)");
        assert_eq!(entries[1].rig, None);
        assert_eq!(entries[1].label(), "Sennheiser HD 600 (oratory1990)");
    }

    #[test]
    fn search_ranks_exact_names_and_good_sources_first() {
        let entries = parse_index(INDEX);
        let hits = search(&entries, "hd600");
        assert_eq!(hits.len(), 2, "spaces are optional");
        assert_eq!(hits[0].source, "oratory1990");
        assert!(search(&entries, "600 sennheiser").len() == 2);
        assert!(search(&entries, "hd 6000").is_empty());
        let hits = search(&entries, "sennheiser hd 600");
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].source, "oratory1990");
        let hits = search(&entries, "HD 6");
        assert_eq!(hits.len(), 4);
        assert_eq!(search(&entries, "aero anc").len(), 1);
        assert!(search(&entries, "  ").is_empty());
    }

    #[test]
    fn decoding() {
        assert_eq!(percent_decode("HD%20600%2B"), "HD 600+");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%é"), "%é");
        assert_eq!(percent_decode("%4"), "%4");
    }
}
