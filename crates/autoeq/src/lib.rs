//! Headphone correction profiles from the AutoEq project
//! (<https://github.com/jaakkopasanen/AutoEq>, MIT licence).
//!
//! - [`parametric`]: parse `ParametricEQ.txt` / Equalizer APO filter files.
//! - [`index`]: parse the results index and search it by headphone name.
//! - [`fetch`] (feature `fetch`): download the index and profiles with a cache.
//!
//! Profiles are downloaded on demand rather than bundled, so Aurion stays small
//! and always sees the current measurements.

#![forbid(unsafe_code)]

#[cfg(feature = "fetch")]
pub mod fetch;
pub mod index;
pub mod parametric;

pub use index::{Entry, parse_index, search};
pub use parametric::{Filter, FilterType, ParametricEq};
