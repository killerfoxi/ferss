//! Timestamps and Hybrid Logical Clock (HLC) ordering for local-first sync.

use std::fmt;
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::ids::DeviceId;

/// Timestamp represented as signed milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UnixMillis(i64);

impl UnixMillis {
    /// Zero epoch (`1970-01-01T00:00:00Z`).
    pub const EPOCH: Self = Self(0);

    /// Captures the current wall-clock time in Unix milliseconds.
    #[must_use]
    pub fn now() -> Self {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        Self(millis)
    }

    /// Constructs a [`UnixMillis`] from a raw millisecond count.
    #[must_use]
    pub const fn from_millis(millis: i64) -> Self {
        Self(millis)
    }

    /// Returns the underlying millisecond value.
    #[must_use]
    pub const fn as_millis(self) -> i64 {
        self.0
    }

    /// Adds a duration, saturating on overflow.
    #[must_use]
    pub fn saturating_add(self, duration: Duration) -> Self {
        let delta = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        Self(self.0.saturating_add(delta))
    }

    /// Subtracts a duration, saturating at [`UnixMillis::EPOCH`].
    #[must_use]
    pub fn saturating_sub(self, duration: Duration) -> Self {
        let delta = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
        Self(self.0.saturating_sub(delta).max(0))
    }

    /// Returns the non-negative elapsed milliseconds since `earlier`, or `0` if `self <= earlier`.
    #[must_use]
    pub fn millis_since(self, earlier: Self) -> u64 {
        u64::try_from(self.0.saturating_sub(earlier.0)).unwrap_or(0)
    }
}

impl fmt::Display for UnixMillis {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Error returned when parsing a stored [`HlcTimestamp`].
#[derive(Debug, Error)]
#[error("invalid HLC timestamp '{input}'")]
pub struct ParseHlcError {
    /// Raw string that failed to parse.
    pub input: String,
}

/// Lexicographically sortable Hybrid Logical Clock timestamp for deterministic LWW sync.
///
/// Format: `{physical_ms:016x}-{logical:04x}-{device_id}`
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HlcTimestamp(String);

impl HlcTimestamp {
    /// Returns the formatted HLC timestamp string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for HlcTimestamp {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for HlcTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<HlcTimestamp> for String {
    fn from(ts: HlcTimestamp) -> Self {
        ts.0
    }
}

fn parse_hlc_components(s: &str) -> Option<(u64, u16, DeviceId)> {
    let mut parts = s.splitn(3, '-');
    let (Some(phys_str), Some(logical_str), Some(device_str)) =
        (parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if phys_str.len() != 16 || logical_str.len() != 4 {
        return None;
    }
    // Conversion failures uniformly indicate a malformed HLC string.
    let phys = u64::from_str_radix(phys_str, 16).ok()?;
    let logical = u16::from_str_radix(logical_str, 16).ok()?;
    let device = device_str.parse::<DeviceId>().ok()?;
    Some((phys, logical, device))
}

impl FromStr for HlcTimestamp {
    type Err = ParseHlcError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_hlc_components(s)
            .map(|_| Self(s.to_owned()))
            .ok_or_else(|| ParseHlcError {
                input: s.to_owned(),
            })
    }
}

impl TryFrom<String> for HlcTimestamp {
    type Error = ParseHlcError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

/// Monotonic Hybrid Logical Clock generator bound to a [`DeviceId`].
#[derive(Debug)]
pub struct HlcClock {
    device_id: DeviceId,
    state: Mutex<(u64, u16)>,
}

impl HlcClock {
    /// Creates a new clock for the given device.
    #[must_use]
    pub const fn new(device_id: DeviceId) -> Self {
        Self {
            device_id,
            state: Mutex::new((0, 0)),
        }
    }

    /// Creates a new clock seeded from an existing maximum persisted [`HlcTimestamp`].
    #[must_use]
    pub fn seeded(device_id: DeviceId, last_ts: Option<&HlcTimestamp>) -> Self {
        let initial = last_ts
            .and_then(|ts| parse_hlc_components(ts.as_str()))
            .map_or((0, 0), |(phys, logical, _)| (phys, logical));
        Self {
            device_id,
            state: Mutex::new(initial),
        }
    }

    /// Generates the next strictly monotonic [`HlcTimestamp`] for the given physical wall clock.
    #[must_use]
    pub fn tick(&self, now: UnixMillis) -> HlcTimestamp {
        let wall = u64::try_from(now.as_millis()).unwrap_or(0);
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (last_phys, last_logical) = *guard;

        let next = if wall > last_phys {
            (wall, 0)
        } else {
            last_logical
                .checked_add(1)
                .map_or_else(|| (last_phys.saturating_add(1), 0), |l| (last_phys, l))
        };

        *guard = next;
        drop(guard);

        HlcTimestamp(format!("{:016x}-{:04x}-{}", next.0, next.1, self.device_id))
    }
}
