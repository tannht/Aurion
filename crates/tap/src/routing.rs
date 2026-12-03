//! Device routing for capture through a virtual cable (Windows, VB-CABLE).
//!
//! ```text
//! apps ─► "CABLE Input" (set as the default playback device)
//!         "CABLE Output" (recording side) ─► Aurion ─► real output device
//! ```
//!
//! Pure logic so it is tested on every platform.

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Route {
    /// Recording side of the cable, where the apps' audio arrives.
    pub capture: Endpoint,
    /// Real device that plays the processed audio.
    pub output: Endpoint,
    /// Whether the cable is the default playback device. When it is not, apps
    /// play straight to the speakers and nothing reaches Aurion.
    pub cable_is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteError {
    CableNotInstalled,
    /// No playback device other than the cable is active.
    NoOutputDevice,
}

impl fmt::Display for RouteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CableNotInstalled => write!(
                f,
                "VB-CABLE is not installed. Install it from https://vb-audio.com/Cable/, then \
                 choose \"CABLE Input\" as the default playback device in Windows Sound settings"
            ),
            Self::NoOutputDevice => write!(
                f,
                "no speakers or headphones found besides the virtual cable"
            ),
        }
    }
}

impl std::error::Error for RouteError {}

/// Whether an endpoint belongs to VB-Audio's virtual cable
/// ("CABLE Input (VB-Audio Virtual Cable)", "CABLE Output (...)", Hi-Fi Cable, ...).
pub fn is_virtual_cable(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("cable") && n.contains("vb-audio")
}

/// Pick the cable's recording endpoint and the real output device.
///
/// The output is `preferred_output` (matched by name, ignoring case) when it is
/// active, else the default playback device unless that is the cable, else the
/// first active playback device that is not a cable.
pub fn choose_route(
    captures: &[Endpoint],
    renders: &[Endpoint],
    default_render_id: Option<&str>,
    preferred_output: Option<&str>,
) -> Result<Route, RouteError> {
    let capture = captures
        .iter()
        .find(|e| is_virtual_cable(&e.name))
        .ok_or(RouteError::CableNotInstalled)?
        .clone();
    let real = |e: &&Endpoint| !is_virtual_cable(&e.name);
    let default = default_render_id.and_then(|id| renders.iter().find(|e| e.id == id));
    let cable_is_default = default.is_some_and(|e| is_virtual_cable(&e.name));

    let output = preferred_output
        .and_then(|want| {
            renders
                .iter()
                .filter(real)
                .find(|e| e.name.eq_ignore_ascii_case(want))
        })
        .or_else(|| default.filter(real))
        .or_else(|| renders.iter().find(real))
        .ok_or(RouteError::NoOutputDevice)?
        .clone();

    Ok(Route {
        capture,
        output,
        cable_is_default,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(id: &str, name: &str) -> Endpoint {
        Endpoint {
            id: id.into(),
            name: name.into(),
        }
    }

    fn devices() -> (Vec<Endpoint>, Vec<Endpoint>) {
        let captures = vec![
            ep("mic", "Microphone (Realtek Audio)"),
            ep("cable-out", "CABLE Output (VB-Audio Virtual Cable)"),
        ];
        let renders = vec![
            ep("cable-in", "CABLE Input (VB-Audio Virtual Cable)"),
            ep("spk", "Speakers (Realtek Audio)"),
            ep("hp", "Headphones (USB DAC)"),
        ];
        (captures, renders)
    }

    #[test]
    fn cable_default_routes_to_first_real_device() {
        let (c, r) = devices();
        let route = choose_route(&c, &r, Some("cable-in"), None).unwrap();
        assert_eq!(route.capture.id, "cable-out");
        assert_eq!(route.output.id, "spk");
        assert!(route.cable_is_default);
    }

    #[test]
    fn preferred_output_wins_and_cannot_be_the_cable() {
        let (c, r) = devices();
        let route = choose_route(&c, &r, Some("cable-in"), Some("headphones (usb dac)")).unwrap();
        assert_eq!(route.output.id, "hp");
        let route = choose_route(
            &c,
            &r,
            Some("cable-in"),
            Some("CABLE Input (VB-Audio Virtual Cable)"),
        )
        .unwrap();
        assert_eq!(route.output.id, "spk");
    }

    #[test]
    fn real_default_is_used_but_flagged() {
        let (c, r) = devices();
        let route = choose_route(&c, &r, Some("hp"), None).unwrap();
        assert_eq!(route.output.id, "hp");
        assert!(!route.cable_is_default);
    }

    #[test]
    fn missing_pieces_are_reported() {
        let (_, r) = devices();
        assert_eq!(
            choose_route(&[ep("mic", "Microphone")], &r, None, None),
            Err(RouteError::CableNotInstalled)
        );
        let (c, _) = devices();
        let only_cable = [ep("cable-in", "CABLE Input (VB-Audio Virtual Cable)")];
        assert_eq!(
            choose_route(&c, &only_cable, Some("cable-in"), None),
            Err(RouteError::NoOutputDevice)
        );
    }
}
