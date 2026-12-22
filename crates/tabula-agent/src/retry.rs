use std::time::Duration;

use tabula_model::ModelError;

/// When a request that failed is sent again. Only failures that
/// [`ModelError::is_retryable`] allows are retried at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// How many times one request is sent again before the session fails.
    pub retries: u32,
    /// The wait before the first retry when the provider did not ask for one of its own. It
    /// doubles with every retry after that.
    pub first_delay: Duration,
    /// The longest wait before any retry, whatever the provider asked for.
    pub longest_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            retries: 2,
            first_delay: Duration::from_millis(500),
            longest_delay: Duration::from_secs(10),
        }
    }
}

impl RetryPolicy {
    pub(crate) fn delay(&self, retries_so_far: u32, error: &ModelError) -> Duration {
        let doubled = self.first_delay.saturating_mul(1 << retries_so_far.min(16));
        error
            .retry_after()
            .unwrap_or(doubled)
            .min(self.longest_delay)
    }
}
