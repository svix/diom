use diom_core::{
    PersistableValue,
    types::{DurationMs, UnixTimestampMs},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PersistableValue)]
pub struct TokenBucket {
    /// Token refill rate in tokens per refill interval
    pub refill_rate: u64,
    /// Token refill interval
    pub refill_interval: DurationMs,
    /// Max tokens allowed in the bucket
    pub bucket_size: u64,
}

impl TokenBucket {
    pub(crate) fn get_new_capacity(
        &self,
        current: u64,
        now: UnixTimestampMs,
        last_refill: UnixTimestampMs,
    ) -> (u64, UnixTimestampMs) {
        let mut capacity = current;
        let mut new_last_refill = last_refill;

        if last_refill < now {
            let elapsed_ms: u64 = now.saturating_duration_since(last_refill).as_millis();
            let refill_interval_ms: u64 = self.refill_interval.as_millis();
            let intervals = elapsed_ms / refill_interval_ms;

            // Saturate, since refill_rate and bucket_size can be as large as `u64::MAX`
            capacity = capacity
                .saturating_add(intervals.saturating_mul(self.refill_rate))
                .min(self.bucket_size);

            new_last_refill += self.refill_interval.saturating_mul(intervals);
        }

        (capacity, new_last_refill)
    }

    pub(crate) fn calculate_retry_after(&self, current: u64, wanted: u64) -> DurationMs {
        let wanted = wanted.saturating_sub(current);
        let intervals = wanted.div_ceil(self.refill_rate);
        intervals * self.refill_interval
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(ms: i64) -> UnixTimestampMs {
        UnixTimestampMs::try_from_millisecond(ms).unwrap()
    }

    /// The API accepts any nonzero u64 for refill_rate and bucket_size, so refilling must not
    /// overflow (a panic in debug builds, a wrapped token count in release builds).
    #[test]
    fn refill_saturates_at_bucket_size() {
        let bucket = TokenBucket {
            refill_rate: u64::MAX,
            refill_interval: DurationMs::from(1),
            bucket_size: u64::MAX,
        };
        let (capacity, last) = bucket.get_new_capacity(u64::MAX, ts(10), ts(0));
        assert_eq!(capacity, u64::MAX);
        assert_eq!(last, ts(10));
    }

    /// More than `u32::MAX` intervals can pass (about 50 days at a 1ms interval). Truncating the
    /// interval count left last_refill far in the past, so the next call refilled again.
    #[test]
    fn long_idle_period_advances_last_refill_fully() {
        let bucket = TokenBucket {
            refill_rate: 1,
            refill_interval: DurationMs::from(1),
            bucket_size: 1,
        };
        let idle = (u32::MAX as i64) + 5;
        let (capacity, last) = bucket.get_new_capacity(0, ts(idle), ts(0));
        assert_eq!(capacity, 1);
        assert_eq!(last, ts(idle));
    }

    /// A huge refill interval must not overflow either the refill or the retry-after calculation.
    #[test]
    fn huge_refill_interval_does_not_overflow() {
        let bucket = TokenBucket {
            refill_rate: 1,
            refill_interval: DurationMs::from_millis(u64::MAX),
            bucket_size: 10,
        };
        let (capacity, last) = bucket.get_new_capacity(0, UnixTimestampMs::MAX, ts(0));
        assert_eq!(capacity, 0);
        assert_eq!(last, ts(0));
        assert_eq!(
            bucket.calculate_retry_after(0, 10),
            DurationMs::from_millis(u64::MAX)
        );
    }
}
