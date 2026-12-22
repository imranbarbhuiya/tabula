use std::error::Error;
use std::time::Duration;

type Source = Box<dyn Error + Send + Sync>;

/// No variant ever carries a credential, in its fields or in its text.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("model configuration: {0}")]
    Config(String),

    /// No response arrived at all.
    #[error("failed to reach the model provider")]
    Connect(#[source] Source),

    #[error("the model provider rejected the credentials: {message}")]
    Authentication { message: String },

    #[error("rate limited by the model provider: {message}")]
    RateLimited {
        message: String,
        /// How long the provider asked the caller to wait, when it said.
        retry_after: Option<Duration>,
    },

    /// The account has used up what it may spend. Requests keep failing
    /// until the limit is raised or its period ends, so waiting a moment
    /// does not help.
    #[error("the spend limit at the model provider is reached: {message}")]
    SpendLimit { message: String },

    #[error("the model provider is overloaded: {message}")]
    Overloaded {
        message: String,
        retry_after: Option<Duration>,
    },

    /// The provider refused the request because an
    /// [`Opaque`](crate::Opaque) block in it no longer fits the
    /// conversation: the system prompt, the tools or an earlier message
    /// changed after the block was produced, or a block between others is
    /// missing. [`Request`](crate::Request) lists what has to stay the same.
    ///
    /// The same request fails again. To recover, remove the opaque blocks
    /// from the stored history with
    /// [`Message::strip_opaque`](crate::Message::strip_opaque) and send the
    /// request once more. The model then answers without that reasoning,
    /// and the blocks it produces from here on are valid.
    #[error("the model provider refused stale opaque blocks: {message}")]
    StaleOpaque { message: String },

    /// Any other unsuccessful HTTP status. `body` is the start of the
    /// response body.
    #[error("the model provider answered HTTP {status}: {body}")]
    Http {
        status: u16,
        body: String,
        retryable: bool,
        retry_after: Option<Duration>,
    },

    /// An error the provider reported after the response had started, other
    /// than the ones with a variant of their own. `kind` is the provider's
    /// name for it.
    #[error("the model provider reported {kind}: {message}")]
    Provider {
        kind: String,
        message: String,
        retryable: bool,
    },

    #[error("malformed response stream: {0}")]
    MalformedStream(String),

    #[error("the connection was lost before the response was complete")]
    ConnectionLost(#[source] Option<Source>),

    #[error("the scripted model has no response left")]
    ScriptExhausted,
}

impl ModelError {
    /// Whether sending the same request again can succeed. Items already
    /// received from the failed response are not part of the retried one, so
    /// discard them first.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Connect(_)
            | Self::RateLimited { .. }
            | Self::Overloaded { .. }
            | Self::ConnectionLost(_) => true,
            Self::Http { retryable, .. } | Self::Provider { retryable, .. } => *retryable,
            Self::Config(_)
            | Self::Authentication { .. }
            | Self::SpendLimit { .. }
            | Self::StaleOpaque { .. }
            | Self::MalformedStream(_)
            | Self::ScriptExhausted => false,
        }
    }

    /// How long the provider asked the caller to wait before trying again,
    /// when it said.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::RateLimited { retry_after, .. }
            | Self::Overloaded { retry_after, .. }
            | Self::Http { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}
