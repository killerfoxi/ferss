//! Adaptive polling configuration and backoff scheduling.

use std::time::Duration;

use crate::domain::UnixMillis;

const DEFAULT_POLL_INTERVAL: Duration = Duration::from_mins(30);
const DEFAULT_MAX_CONCURRENT_FETCHES: usize = 6;
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_MAX_BODY_BYTES: usize = 10 * 1024 * 1024;
const DEFAULT_PRUNE_INTERVAL: Duration = Duration::from_hours(1);
const MAX_BACKOFF: Duration = Duration::from_hours(24);

/// Configuration governing background feed polling and HTTP limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollerConfig {
    /// Default interval between polls of a healthy feed.
    pub default_interval: Duration,
    /// Maximum number of concurrent outbound feed fetches.
    pub max_concurrent_fetches: usize,
    /// Per-request HTTP timeout.
    pub request_timeout: Duration,
    /// Hard cap on downloaded HTTP response body size in bytes.
    pub max_body_bytes: usize,
    /// Interval between background retention-pruning passes.
    pub prune_interval: Duration,
}

impl Default for PollerConfig {
    fn default() -> Self {
        Self {
            default_interval: DEFAULT_POLL_INTERVAL,
            max_concurrent_fetches: DEFAULT_MAX_CONCURRENT_FETCHES,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            prune_interval: DEFAULT_PRUNE_INTERVAL,
        }
    }
}

/// Computes the next scheduled poll timestamp using adaptive backoff and HTTP hints.
///
/// - On success (`consecutive_failures == 0`): waits `max(base_interval, cache_max_age)`.
/// - On failure (`consecutive_failures >= 1`): waits `min(base_interval * 2^(failures - 1), 24h)`,
///   or `retry_after` if the server asked for a longer delay.
#[must_use]
pub fn compute_next_poll_at(
    now: UnixMillis,
    base_interval: Duration,
    consecutive_failures: u32,
    retry_after: Option<Duration>,
    cache_max_age: Option<Duration>,
) -> UnixMillis {
    let delay = if consecutive_failures == 0 {
        cache_max_age.map_or(base_interval, |max_age| base_interval.max(max_age))
    } else {
        let exponent = consecutive_failures.saturating_sub(1).min(20);
        let multiplier = 1u32.checked_shl(exponent).unwrap_or(u32::MAX);
        let backoff = base_interval.saturating_mul(multiplier).min(MAX_BACKOFF);
        retry_after.map_or(backoff, |ra| backoff.max(ra))
    };

    now.saturating_add(delay)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: Duration = Duration::from_mins(30);

    #[test]
    fn success_uses_max_of_base_and_cache_max_age() {
        let now = UnixMillis::from_millis(1_000_000);
        let normal = compute_next_poll_at(now, BASE, 0, None, None);
        assert_eq!(normal.millis_since(now), 30 * 60 * 1000);

        let shorter_cache = compute_next_poll_at(now, BASE, 0, None, Some(Duration::from_secs(60)));
        assert_eq!(shorter_cache.millis_since(now), 30 * 60 * 1000);

        let longer_cache =
            compute_next_poll_at(now, BASE, 0, None, Some(Duration::from_secs(7200)));
        assert_eq!(longer_cache.millis_since(now), 7200 * 1000);
    }

    #[test]
    fn failure_backs_off_exponentially_capped_at_24h() {
        let now = UnixMillis::from_millis(1_000_000);
        let expected_mins = [30u64, 60, 120, 240, 480, 960, 1440, 1440];
        for (idx, mins) in expected_mins.iter().enumerate() {
            let failures = u32::try_from(idx + 1).unwrap_or(u32::MAX);
            let next = compute_next_poll_at(now, BASE, failures, None, None);
            assert_eq!(next.millis_since(now), mins * 60 * 1000);
        }
    }

    #[test]
    fn failure_honors_longer_retry_after() {
        let now = UnixMillis::from_millis(1_000_000);
        let next = compute_next_poll_at(now, BASE, 1, Some(Duration::from_hours(3)), None);
        assert_eq!(next.millis_since(now), 3 * 3600 * 1000);

        let shorter = compute_next_poll_at(now, BASE, 3, Some(Duration::from_secs(60)), None);
        assert_eq!(shorter.millis_since(now), 2 * 3600 * 1000);
    }
}
