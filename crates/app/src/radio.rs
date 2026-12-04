//! Internet radio stations from the Radio Browser directory
//! (<https://www.radio-browser.info>, a free, community-run station list).

use serde::{Deserialize, Serialize};

const SEARCH: &str = "https://all.api.radio-browser.info/json/stations/search";

#[derive(Serialize)]
pub struct Station {
    pub name: String,
    /// The stream itself (redirects and playlists already resolved).
    pub url: String,
    /// "MP3 128 kbps · DE · jazz, lounge"
    pub info: String,
    /// The station's logo (HTTPS only), when it has one.
    pub icon: Option<String>,
}

#[derive(Deserialize)]
struct Found {
    name: String,
    url_resolved: String,
    codec: String,
    bitrate: u32,
    countrycode: String,
    tags: String,
    favicon: String,
}

/// Up to 50 working HTTPS stations whose name matches `query` (the most played
/// first; an empty query lists the most played overall).
pub fn search(query: &str) -> Result<Vec<Station>, String> {
    let found: Vec<Found> = crate::update::agent()
        .get(SEARCH)
        .query("name", query.trim())
        .query("limit", "50")
        .query("hidebroken", "true")
        // The window may only load HTTPS media.
        .query("is_https", "true")
        .query("order", "clickcount")
        .query("reverse", "true")
        .call()
        .and_then(|mut r| r.body_mut().read_json())
        .map_err(|e| e.to_string())?;
    Ok(found
        .into_iter()
        .filter(|s| s.url_resolved.starts_with("https://"))
        .map(|s| {
            let mut info = Vec::new();
            if !s.codec.is_empty() {
                info.push(match s.bitrate {
                    0 => s.codec.clone(),
                    b => format!("{} {b} kbps", s.codec),
                });
            }
            if !s.countrycode.is_empty() {
                info.push(s.countrycode.clone());
            }
            let tags: Vec<&str> = s
                .tags
                .split(',')
                .filter(|t| !t.is_empty())
                .take(3)
                .collect();
            if !tags.is_empty() {
                info.push(tags.join(", "));
            }
            Station {
                name: s.name.trim().to_string(),
                url: s.url_resolved,
                info: info.join(" · "),
                icon: s.favicon.starts_with("https://").then_some(s.favicon),
            }
        })
        .collect())
}

#[cfg(test)]
mod tests {
    /// Network: `cargo test -p aurion-app -- --ignored`.
    #[test]
    #[ignore]
    fn finds_stations() {
        let found = super::search("jazz").expect("Radio Browser answers");
        assert!(!found.is_empty());
        assert!(found.iter().all(|s| s.url.starts_with("https://")));
    }
}
