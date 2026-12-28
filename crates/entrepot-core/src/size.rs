//! Sizes such as `50GiB`, as written in the worker's configuration.

use serde::{Deserialize, Deserializer, de::Error as _};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Size(pub u64);

const UNITS: [(&str, u64); 5] = [
    ("TiB", 1 << 40),
    ("GiB", 1 << 30),
    ("MiB", 1 << 20),
    ("KiB", 1 << 10),
    ("B", 1),
];

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (unit, bytes) in UNITS {
            if self.0 >= bytes && bytes > 1 {
                return write!(f, "{:.1} {unit}", self.0 as f64 / bytes as f64);
            }
        }
        write!(f, "{} B", self.0)
    }
}

impl FromStr for Size {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let s = s.trim();
        let (number, bytes) = UNITS
            .iter()
            .find_map(|(unit, bytes)| Some((s.strip_suffix(unit)?, *bytes)))
            .unwrap_or((s, 1));
        let number: f64 = number
            .trim()
            .parse()
            .map_err(|_| format!("`{s}` is not a size such as `50GiB` or `512MiB`"))?;
        if !number.is_finite() || number < 0.0 {
            return Err(format!("`{s}` is not a size"));
        }
        Ok(Size((number * bytes as f64) as u64))
    }
}

impl<'de> Deserialize<'de> for Size {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?.parse().map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_prints() {
        assert_eq!("50GiB".parse(), Ok(Size(50 << 30)));
        assert_eq!("1.5 MiB".parse(), Ok(Size(3 << 19)));
        assert_eq!("7".parse(), Ok(Size(7)));
        assert!("50 gigs".parse::<Size>().is_err());
        assert!("-1GiB".parse::<Size>().is_err());
        assert_eq!(Size(3 << 29).to_string(), "1.5 GiB");
        assert_eq!(Size(12).to_string(), "12 B");
    }
}
