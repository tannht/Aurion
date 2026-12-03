//! Downloading the AutoEq index and profiles, with an on-disk cache.
//!
//! ```text
//! <cache dir>/Aurion/autoeq/
//!   INDEX.md                               refreshed when older than a week
//!   results/<source>/<rig>/<name>/<name> ParametricEQ.txt
//! ```
//!
//! When the network is unavailable, a stale cached index or a cached profile is
//! used instead. Downloads are size-limited and validated before being cached.

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::index::{Entry, parse_index};
use crate::parametric::{ParametricEq, ParseError};

pub const DEFAULT_BASE_URL: &str =
    "https://raw.githubusercontent.com/jaakkopasanen/AutoEq/master/results";
const INDEX_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
const INDEX_MAX_BYTES: u64 = 16 * 1024 * 1024;
const PROFILE_MAX_BYTES: u64 = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug)]
pub enum FetchError {
    Http(String),
    Io(io::Error),
    Parse(ParseError),
    /// The downloaded index contained no entries.
    EmptyIndex,
    NoCacheDir,
}

impl fmt::Display for FetchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Http(e) => write!(f, "download failed: {e}"),
            Self::Io(e) => write!(f, "{e}"),
            Self::Parse(e) => write!(f, "invalid profile ({e})"),
            Self::EmptyIndex => write!(f, "the AutoEq index is empty or unreadable"),
            Self::NoCacheDir => write!(f, "no cache folder on this system"),
        }
    }
}

impl std::error::Error for FetchError {}

impl From<io::Error> for FetchError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Where the index came from, so callers can warn about stale data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Freshness {
    Downloaded,
    Cached,
    /// The cache is old but the download failed.
    Stale,
}

pub struct AutoEq {
    base_url: String,
    cache: PathBuf,
    agent: ureq::Agent,
}

impl AutoEq {
    /// Client using the public AutoEq repository and the platform cache folder.
    pub fn new() -> Result<Self, FetchError> {
        let cache = dirs::cache_dir()
            .ok_or(FetchError::NoCacheDir)?
            .join("Aurion")
            .join("autoeq");
        Ok(Self::with(DEFAULT_BASE_URL, cache))
    }

    pub fn with(base_url: &str, cache: impl Into<PathBuf>) -> Self {
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::NativeTls)
            .root_certs(ureq::tls::RootCerts::PlatformVerifier)
            .build();
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(TIMEOUT))
            .user_agent("aurion")
            .tls_config(tls)
            .build();
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            cache: cache.into(),
            agent: config.into(),
        }
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }

    fn download(&self, url: &str, limit: u64) -> Result<String, FetchError> {
        self.agent
            .get(url)
            .call()
            .map_err(|e| FetchError::Http(e.to_string()))?
            .body_mut()
            .with_config()
            .limit(limit)
            .read_to_string()
            .map_err(|e| FetchError::Http(e.to_string()))
    }

    /// The headphone index: cached if fresh, else downloaded, else the stale cache.
    pub fn index(&self) -> Result<(Vec<Entry>, Freshness), FetchError> {
        let path = self.cache.join("INDEX.md");
        let cached_age = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok());
        if cached_age.is_some_and(|age| age < INDEX_MAX_AGE)
            && let Some(entries) = read_index(&path)
        {
            return Ok((entries, Freshness::Cached));
        }
        match self.download(&format!("{}/INDEX.md", self.base_url), INDEX_MAX_BYTES) {
            Ok(text) => {
                let entries = parse_index(&text);
                if entries.is_empty() {
                    return Err(FetchError::EmptyIndex);
                }
                write_atomic(&path, &text)?;
                Ok((entries, Freshness::Downloaded))
            }
            Err(e) => match read_index(&path) {
                Some(entries) => Ok((entries, Freshness::Stale)),
                None => Err(e),
            },
        }
    }

    /// The parametric EQ for `entry`, from the cache or downloaded.
    pub fn profile(&self, entry: &Entry) -> Result<ParametricEq, FetchError> {
        let segments = entry.segments();
        let folder = segments.last().expect("index paths are non-empty");
        let file_name = format!("{folder} ParametricEQ.txt");
        let mut cached = self.cache.join("results");
        for seg in &segments {
            cached.push(seg);
        }
        cached.push(&file_name);

        if let Ok(text) = fs::read_to_string(&cached)
            && let Ok(eq) = ParametricEq::parse(&text)
        {
            return Ok(eq);
        }
        let encoded_file = entry.path.rsplit('/').next().unwrap_or_default();
        let url = format!(
            "{}/{}/{encoded_file}%20ParametricEQ.txt",
            self.base_url, entry.path
        );
        let text = self.download(&url, PROFILE_MAX_BYTES)?;
        let eq = ParametricEq::parse(&text).map_err(FetchError::Parse)?;
        write_atomic(&cached, &text)?;
        Ok(eq)
    }
}

fn read_index(path: &Path) -> Option<Vec<Entry>> {
    let entries = parse_index(&fs::read_to_string(path).ok()?);
    (!entries.is_empty()).then_some(entries)
}

fn write_atomic(path: &Path, text: &str) -> Result<(), FetchError> {
    fs::create_dir_all(path.parent().expect("cache paths have a parent"))?;
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "aurion-autoeq-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ))
    }

    /// Without network (an unroutable base URL), cached data is still served.
    #[test]
    fn offline_uses_cache() {
        let cache = temp_dir("offline");
        let client = AutoEq::with("http://127.0.0.1:9", &cache);
        assert!(client.index().is_err(), "no cache and no network");

        let index = "- [Test Phone](./src/over-ear/Test%20Phone) by src\n";
        write_atomic(&cache.join("INDEX.md"), index).unwrap();
        let (entries, freshness) = client.index().unwrap();
        assert_eq!(freshness, Freshness::Cached);
        assert_eq!(entries[0].name, "Test Phone");

        let profile = "Preamp: -2 dB\nFilter 1: ON PK Fc 1000 Hz Gain -2 dB Q 1.0\n";
        write_atomic(
            &cache.join("results/src/over-ear/Test Phone/Test Phone ParametricEQ.txt"),
            profile,
        )
        .unwrap();
        let eq = client.profile(&entries[0]).unwrap();
        assert_eq!(eq.filters.len(), 1);
        fs::remove_dir_all(&cache).ok();
    }

    /// Downloads from the real repository; run with `AURION_TEST_NETWORK=1`.
    #[test]
    fn real_download() {
        if std::env::var("AURION_TEST_NETWORK").is_err() {
            eprintln!("AURION_TEST_NETWORK not set; skipping");
            return;
        }
        let cache = temp_dir("network");
        let client = AutoEq::with(DEFAULT_BASE_URL, &cache);
        let (entries, freshness) = client.index().unwrap();
        assert_eq!(freshness, Freshness::Downloaded);
        assert!(entries.len() > 1000);
        let hit = crate::index::search(&entries, "Sennheiser HD 600")[0].clone();
        let eq = client.profile(&hit).unwrap();
        assert!(eq.filters.len() >= 5);
        // Second call comes from the cache.
        assert_eq!(client.index().unwrap().1, Freshness::Cached);
        fs::remove_dir_all(&cache).ok();
    }
}
