//! System-wide audio capture for Aurion.
//!
//! - macOS 14.2+: Core Audio process tap ([`macos`]).
//! - Windows: VB-CABLE virtual cable captured and replayed with WASAPI ([`windows`]).
//!
//! Both expose a `SystemTap` with the same methods, wrapped for the engine by
//! [`backend::TapFactory`].

#[cfg(target_os = "macos")]
pub mod aggregate;
#[cfg(target_os = "macos")]
pub mod apps;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub mod backend;
pub mod bridge;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod render;
pub mod routing;
#[cfg(target_os = "windows")]
pub mod windows;

/// Watches the system's default output device (platform implementation).
#[cfg(target_os = "macos")]
pub use macos::DefaultOutputWatcher;
#[cfg(target_os = "windows")]
pub use windows::DefaultOutputWatcher;
