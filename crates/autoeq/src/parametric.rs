//! Parametric EQ text files as written by AutoEq (`... ParametricEQ.txt`) and
//! Equalizer APO:
//!
//! ```text
//! Preamp: -6.1 dB
//! Filter 1: ON LSC Fc 105 Hz Gain 6.0 dB Q 0.70
//! Filter 2: ON PK Fc 150 Hz Gain -2.5 dB Q 0.50
//! Filter 3: ON HSC Fc 10000 Hz Gain -3.0 dB Q 0.70
//! ```
//!
//! Disabled (`OFF`) filters, blank lines and `#` comments are skipped. Filters
//! may give `BW Oct` instead of `Q`, and shelves may omit `Q`.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Most filters accepted from one file (AutoEq uses 10).
pub const MAX_FILTERS: usize = 20;
const DEFAULT_SHELF_Q: f32 = std::f32::consts::FRAC_1_SQRT_2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterType {
    Peaking,
    LowShelf,
    HighShelf,
    LowPass,
    HighPass,
    Notch,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Filter {
    #[serde(rename = "type")]
    pub kind: FilterType,
    pub freq_hz: f32,
    pub gain_db: f32,
    pub q: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ParametricEq {
    /// The file's own pre-amp (Aurion computes its own from all active EQ).
    pub preamp_db: f32,
    pub filters: Vec<Filter>,
}

#[derive(Debug, PartialEq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

impl ParametricEq {
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let mut eq = ParametricEq::default();
        for (i, raw) in text.lines().enumerate() {
            let line = raw.trim();
            let err = |message: String| ParseError {
                line: i + 1,
                message,
            };
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, rest) = line
                .split_once(':')
                .ok_or_else(|| err(format!("expected 'Key: value', got '{line}'")))?;
            let key = key.trim().to_ascii_lowercase();
            let words: Vec<&str> = rest.split_whitespace().collect();
            if key == "preamp" {
                eq.preamp_db = parse_number(words.first().copied(), "pre-amp").map_err(err)?;
            } else if key.starts_with("filter") {
                if let Some(filter) = parse_filter(&words).map_err(err)? {
                    if eq.filters.len() == MAX_FILTERS {
                        return Err(err(format!("more than {MAX_FILTERS} filters")));
                    }
                    eq.filters.push(filter);
                }
            }
            // Other keys (Device, Include, ...) carry nothing Aurion uses.
        }
        if eq.filters.is_empty() {
            return Err(ParseError {
                line: 0,
                message: "no enabled filters found".into(),
            });
        }
        Ok(eq)
    }
}

fn parse_number(word: Option<&str>, what: &str) -> Result<f32, String> {
    let word = word.ok_or_else(|| format!("missing {what}"))?;
    match word.replace(',', ".").parse::<f32>() {
        Ok(v) if v.is_finite() => Ok(v),
        _ => Err(format!("invalid {what} '{word}'")),
    }
}

/// Value following `label` (case-insensitive) in `words`.
fn value_after<'a>(words: &[&'a str], label: &str) -> Option<&'a str> {
    words
        .iter()
        .position(|w| w.eq_ignore_ascii_case(label))
        .and_then(|i| words.get(i + 1).copied())
}

fn parse_filter(words: &[&str]) -> Result<Option<Filter>, String> {
    match words.first().map(|w| w.to_ascii_uppercase()) {
        Some(state) if state == "ON" => {}
        Some(state) if state == "OFF" => return Ok(None),
        _ => return Err("filter must start with ON or OFF".into()),
    }
    let type_word = words
        .get(1)
        .ok_or("missing filter type")?
        .to_ascii_uppercase();
    let kind = match type_word.as_str() {
        "PK" | "PEQ" | "MODAL" => FilterType::Peaking,
        "LSC" | "LS" | "LSQ" => FilterType::LowShelf,
        "HSC" | "HS" | "HSQ" => FilterType::HighShelf,
        "LP" | "LPQ" => FilterType::LowPass,
        "HP" | "HPQ" => FilterType::HighPass,
        "NO" => FilterType::Notch,
        other => return Err(format!("unsupported filter type '{other}'")),
    };
    let freq_hz = parse_number(value_after(words, "Fc"), "frequency")?;
    if !(1.0..=48_000.0).contains(&freq_hz) {
        return Err(format!("frequency {freq_hz} Hz out of range"));
    }
    let gain_db = match kind {
        FilterType::Peaking | FilterType::LowShelf | FilterType::HighShelf => {
            parse_number(value_after(words, "Gain"), "gain")?
        }
        _ => 0.0,
    };
    if gain_db.abs() > 30.0 {
        return Err(format!("gain {gain_db} dB out of range"));
    }
    let q = if let Some(q) = value_after(words, "Q") {
        parse_number(Some(q), "Q")?
    } else if let Some(bw) = value_after(words, "BW") {
        // Bandwidth in octaves, written "BW Oct 1.0" (or "BW 1.0").
        let bw = if bw.eq_ignore_ascii_case("oct") {
            value_after(words, bw)
        } else {
            Some(bw)
        };
        let n = parse_number(bw, "bandwidth")?;
        if n <= 0.0 {
            return Err(format!("bandwidth {n} must be positive"));
        }
        let p = 2f32.powf(n);
        p.sqrt() / (p - 1.0)
    } else if kind == FilterType::Peaking {
        return Err("peaking filter without Q".into());
    } else {
        DEFAULT_SHELF_Q
    };
    if !(0.01..=100.0).contains(&q) {
        return Err(format!("Q {q} out of range"));
    }
    Ok(Some(Filter {
        kind,
        freq_hz,
        gain_db,
        q,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
Preamp: -5.5 dB
Filter 1: ON LSC Fc 100 Hz Gain 5.0 dB Q 0.70
Filter 2: ON PK Fc 200 Hz Gain -2.0 dB Q 0.60
Filter 3: OFF PK Fc 1000 Hz Gain 9.0 dB Q 1.00
Filter 4: ON HSC Fc 10000 Hz Gain -3.0 dB Q 0.70
";

    #[test]
    fn parses_autoeq_file() {
        let eq = ParametricEq::parse(SAMPLE).unwrap();
        assert_eq!(eq.preamp_db, -5.5);
        assert_eq!(eq.filters.len(), 3);
        assert_eq!(
            eq.filters[1],
            Filter {
                kind: FilterType::Peaking,
                freq_hz: 200.0,
                gain_db: -2.0,
                q: 0.6
            }
        );
        assert_eq!(eq.filters[2].kind, FilterType::HighShelf);
    }

    #[test]
    fn accepts_apo_variants() {
        let eq = ParametricEq::parse(
            "# comment\r\nPreamp: -3 dB\r\nFilter: ON LS Fc 80 Hz Gain 4 dB\r\n\
             Filter: ON PK Fc 3000 Hz Gain -2 dB BW Oct 1.0\r\nFilter: ON HP Fc 20 Hz\r\n",
        )
        .unwrap();
        assert_eq!(eq.filters.len(), 3);
        assert!((eq.filters[0].q - DEFAULT_SHELF_Q).abs() < 1e-6);
        assert!((eq.filters[1].q - std::f32::consts::SQRT_2).abs() < 1e-4);
        assert_eq!(eq.filters[2].kind, FilterType::HighPass);
    }

    #[test]
    fn rejects_bad_input_with_line_numbers() {
        let e = ParametricEq::parse("Preamp: -1 dB\nFilter 1: ON XX Fc 1 Hz").unwrap_err();
        assert_eq!(e.line, 2);
        assert!(ParametricEq::parse("Filter 1: ON PK Fc 100 Hz Gain 90 dB Q 1").is_err());
        assert!(ParametricEq::parse("Filter 1: ON PK Fc 100 Hz Gain 1 dB").is_err());
        assert!(ParametricEq::parse("<html>Not Found</html>").is_err());
        assert!(ParametricEq::parse("").is_err());
    }
}
