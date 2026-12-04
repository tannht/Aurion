//! Tells the user when a newer release is on GitHub. It only looks: downloading
//! and installing stays with the user, from the release page.

use std::time::Duration;

use serde::{Deserialize, Serialize};

const LATEST: &str = "https://api.github.com/repos/tannht/Aurion/releases/latest";
pub const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Serialize)]
pub struct Update {
    /// "0.2.0", without the tag's "v".
    pub version: String,
    /// The release page.
    pub url: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
}

/// HTTPS client for Aurion's small web lookups (updates, radio search).
pub fn agent() -> ureq::Agent {
    let tls = ureq::tls::TlsConfig::builder()
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(15)))
        .user_agent(concat!("aurion/", env!("CARGO_PKG_VERSION")))
        .tls_config(tls)
        .build()
        .into()
}

/// The latest release when it is newer than this build, `None` when up to date.
pub fn check() -> Result<Option<Update>, String> {
    let release: Release = agent()
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .call()
        .and_then(|mut r| r.body_mut().read_json())
        .map_err(|e| e.to_string())?;
    let version = release.tag_name.trim_start_matches('v').to_string();
    Ok(
        is_newer(&version, env!("CARGO_PKG_VERSION")).then_some(Update {
            version,
            url: release.html_url,
        }),
    )
}

/// Compares dotted numeric versions; anything unparsable is not newer.
fn is_newer(candidate: &str, current: &str) -> bool {
    let parse = |v: &str| -> Option<Vec<u64>> { v.split('.').map(|p| p.parse().ok()).collect() };
    match (parse(candidate), parse(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Open the release page in the default browser.
pub fn open(url: &str) {
    #[cfg(target_os = "macos")]
    let result = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let result = std::process::Command::new("explorer").arg(url).spawn();
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let result = std::process::Command::new("xdg-open").arg(url).spawn();
    if let Err(e) = result {
        eprintln!("cannot open {url}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::is_newer;

    #[test]
    fn compares_versions_numerically() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("0.10.0", "0.9.3"));
        assert!(is_newer("1.0.0", "0.99.99"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.0.9", "0.1.0"));
        assert!(!is_newer("0.2.0-beta", "0.1.0"));
    }

    /// Network: `cargo test -p aurion-app -- --ignored`.
    #[test]
    #[ignore]
    fn reads_the_latest_release() {
        super::check().expect("GitHub answers");
    }
}
