//! System-wide audio capture for Aurion.

#[cfg(target_os = "macos")]
pub mod aggregate;
#[cfg(target_os = "macos")]
pub mod backend;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod render;
