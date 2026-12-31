//! Notices when a disk fills up with something that entrepot doesn't know.
//!
//! What is used beyond entrepot's own files is noted after runs. No search of
//! the disk is needed for that, and how fast it grows says more than how full
//! the disk is.

use crate::disk::Space;
use entrepot_core::size::Size;
use entrepot_core::write_atomic;
use jdx_err::Result;
use std::fs;
use std::path::Path;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sample {
    time: u64,
    /// Used on the disk, but not by anything on record.
    other: u64,
}

/// Note the disk's state, and say so if it will soon be full.
pub fn check(file: &Path, now: u64, space: Space, recorded: u64) -> Result<Option<String>> {
    let sample = Sample {
        time: now,
        other: (space.total - space.free).saturating_sub(recorded),
    };
    let mut samples = read(file);
    samples.retain(|s| s.time <= now && now - s.time <= 24 * HOUR);
    let warning = warning(&samples, sample, space.free);
    if samples
        .last()
        .is_none_or(|last| now - last.time >= 10 * MINUTE)
    {
        samples.push(sample);
        let text: String = samples
            .iter()
            .map(|s| format!("{} {}\n", s.time, s.other))
            .collect();
        write_atomic(file, text.as_bytes())?;
    }
    Ok(warning)
}

fn read(file: &Path) -> Vec<Sample> {
    fs::read_to_string(file)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let (time, other) = line.split_once(' ')?;
            Some(Sample {
                time: time.parse().ok()?,
                other: other.parse().ok()?,
            })
        })
        .collect()
}

fn warning(samples: &[Sample], now: Sample, free: u64) -> Option<String> {
    let first = samples.first()?;
    let elapsed = now.time - first.time;
    if elapsed < HOUR {
        return None;
    }
    // A single large file is no trend: it has to have grown both before and
    // lately.
    let middle = samples
        .iter()
        .rev()
        .find(|s| now.time - s.time >= elapsed / 3)?;
    let grown = now.other.checked_sub(first.other)?;
    if middle.other <= first.other || now.other <= middle.other {
        return None;
    }
    let left = (u128::from(free) * u128::from(elapsed) / u128::from(grown)) as u64;
    (left < 48 * HOUR).then(|| {
        format!(
            "the worker's disk will be full in about {} hours: something other than entrepot added {} in the last {} hours, and {} are free",
            left / HOUR,
            Size(grown),
            elapsed.div_ceil(HOUR),
            Size(free)
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1 << 30;

    /// Samples every half hour, then the warning for the last one.
    fn after(others: &[u64], free: u64) -> Option<String> {
        let dir = tempfile::tempdir().unwrap();
        let mut warning = None;
        for (i, other) in others.iter().enumerate() {
            let space = Space {
                used: 0,
                free: free * GIB,
                total: (free + other + 7) * GIB,
                files: 1.0,
            };
            let time = 1_000_000 + i as u64 * HOUR / 2;
            warning = check(&dir.path().join("disk"), time, space, 7 * GIB).unwrap();
        }
        warning
    }

    #[test]
    fn steady_growth_is_reported_with_its_speed() {
        // 10 GiB an hour.
        let warning = after(&[100, 105, 110, 115, 120], 100).unwrap();
        assert!(warning.contains("full in about 10 hours"), "{warning}");
        assert!(
            warning.contains("added 20.0 GiB in the last 2 hours"),
            "{warning}"
        );
    }

    #[test]
    fn what_is_no_trend_is_not_reported() {
        // It would take weeks.
        assert_eq!(after(&[100, 105, 110, 115, 120], 5000), None);
        // Once, and not since.
        assert_eq!(after(&[100, 150, 150, 150, 150], 100), None);
        // Once, just now.
        assert_eq!(after(&[100, 100, 100, 100, 150], 100), None);
        // Up and down.
        assert_eq!(after(&[100, 150, 100, 150, 100], 100), None);
        // Too early to say.
        assert_eq!(after(&[100, 150], 100), None);
    }
}
