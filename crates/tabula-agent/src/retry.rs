use std::time::Duration;

use tabula_model::ModelError;

/// When a request that failed is sent again. Only failures that
/// [`ModelError::is_retryable`] allows are retried at all.
///
/// The default is what a [`Writer`](crate::Writer) uses: two quick retries, since a document
/// that cannot be started soon is better reported as failed. A
/// [`TextProvider`](crate::TextProvider) is more patient by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// How many times one request is sent again before it is given up.
    pub retries: u32,
    /// The wait before the first retry. It doubles with every retry after that. A provider
    /// that says how long to wait is waited for that long instead.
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
