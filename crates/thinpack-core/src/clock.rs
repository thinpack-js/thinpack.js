//! Shared monotonic process clock anchored to a single wall-clock time origin.
//!
//! Capturing both `SystemTime::now()` and `Instant::now()` together once keeps
//! `performance.timeOrigin`, `performance.now()`, timers, `process.hrtime`, and
//! `process.uptime` mutually consistent with zero skew.

use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

static CLOCK_ORIGIN: LazyLock<(f64, Instant)> = LazyLock::new(|| {
    let origin_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |duration| duration.as_secs_f64() * 1_000.0);
    (origin_ms, Instant::now())
});

/// Elapsed monotonic milliseconds since [`time_origin_ms`].
#[must_use]
pub fn monotonic_now_ms() -> f64 {
    CLOCK_ORIGIN.1.elapsed().as_secs_f64() * 1_000.0
}

/// Elapsed monotonic nanoseconds since [`time_origin_ms`], saturating at `u64::MAX`.
#[must_use]
pub fn monotonic_now_ns() -> u64 {
    u64::try_from(CLOCK_ORIGIN.1.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Wall-clock milliseconds since `UNIX_EPOCH` recorded alongside the monotonic epoch.
#[must_use]
pub fn time_origin_ms() -> f64 {
    CLOCK_ORIGIN.0
}

#[cfg(test)]
mod tests {
    use super::{monotonic_now_ms, monotonic_now_ns, time_origin_ms};

    #[test]
    fn clock_is_monotonic_and_anchored_to_a_single_origin() {
        let origin_a = time_origin_ms();
        let origin_b = time_origin_ms();
        assert_eq!(origin_a.to_bits(), origin_b.to_bits());
        assert!(origin_a > 0.0);

        let ns_before = monotonic_now_ns();
        let ms = monotonic_now_ms();
        let ns_after = monotonic_now_ns();
        assert!(ms >= 0.0);
        assert!(ns_after >= ns_before);
    }
}
