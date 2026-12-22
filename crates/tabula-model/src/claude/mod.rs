//! The adapter for the Claude Messages API, streamed over server-sent events.

mod decode;
mod sse;
mod wire;

use std::env::{self, VarError};
use std::fmt;
use std::time::Duration;

use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use serde::Deserialize;
use tokio::sync::mpsc;

use self::decode::Decoder;
use self::wire::ApiError;
use crate::{Model, ModelError, Request, ResponseStream, StreamItem};

/// The provider name on the opaque blocks this adapter produces and replays.
const PROVIDER: &str = "claude";
const API_KEY_VARIABLE: &str = "ANTHROPIC_API_KEY";
const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const API_VERSION: &str = "2026-10-21";
const REDACTED: &str = "[redacted]";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The API sends keep-alive events while the model is busy, so silence for
/// this long means the connection is dead.
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const CHANNEL_CAPACITY: usize = 64;
const ERROR_BODY_LIMIT: usize = 64 * 1024;
const EXCERPT_CHARS: usize = 500;

/// A Claude model behind the streaming Messages API.
///
/// Requests are sent once: nothing is retried here, and
/// [`ModelError::is_retryable`] tells the caller when trying again can help.
/// Cloning is cheap, and clones share one connection pool.
#[derive(Clone)]
pub struct ClaudeModel {
    http: reqwest::Client,
    api_key: ApiKey,
    model: String,
    base_url: String,
}

impl ClaudeModel {
    pub const DEFAULT_MODEL: &'static str = "claude-opus-5-6";

    /// A client for [`DEFAULT_MODEL`](Self::DEFAULT_MODEL) at the public API.
    pub fn new(api_key: impl Into<String>) -> Result<Self, ModelError> {
        let api_key = ApiKey::new(api_key.into())?;
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(IDLE_TIMEOUT)
            .build()
            .map_err(|error| {
                ModelError::Config(format!("the HTTP client failed to start: {error}"))
            })?;
        Ok(Self {
            http,
            api_key,
            model: Self::DEFAULT_MODEL.to_owned(),
            base_url: DEFAULT_BASE_URL.to_owned(),
        })
    }

    /// Like [`new`](Self::new), with the key read from `ANTHROPIC_API_KEY`.
    pub fn from_env() -> Result<Self, ModelError> {
        Self::new(key_from(env::var(API_KEY_VARIABLE))?)
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = model.into();
        self
    }

    /// Sends requests to another origin, such as a local stand-in for the
    /// API. The path of the endpoint is appended to it.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }
}

impl fmt::Debug for ClaudeModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeModel")
            .field("model", &self.model)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl Model for ClaudeModel {
    async fn stream(&self, request: Request) -> Result<ResponseStream, ModelError> {
        let url = format!("{}/v1/messages", self.base_url.trim_end_matches('/'));
        let response = self
            .http
            .post(url)
            .header("x-api-key", self.api_key.header.clone())
            .header("anthropic-version", API_VERSION)
            .header(CONTENT_TYPE, "application/json")
            .body(wire::body(&self.model, &request).to_string())
            .send()
            .await
            .map_err(|error| ModelError::Connect(Box::new(error.without_url())))?;
        if !response.status().is_success() {
            return Err(self.api_key.redact(status_error(response).await));
        }

        let (sender, items) = mpsc::channel(CHANNEL_CAPACITY);
        tokio::spawn(pump(response, sender, self.api_key.clone()));
        Ok(ResponseStream { items })
    }
}

/// Reads the response body until it is complete, it fails, or the stream is
/// dropped. Returning drops the response, which closes its connection and
/// with it the request.
async fn pump(
    mut response: reqwest::Response,
    sender: mpsc::Sender<Result<StreamItem, ModelError>>,
    api_key: ApiKey,
) {
    let mut decoder = Decoder::default();
    let mut items = Vec::new();
    loop {
        let chunk = tokio::select! {
            biased;
            () = sender.closed() => return,
            chunk = response.chunk() => chunk,
        };
        let outcome = match chunk {
            Ok(Some(bytes)) => decoder.feed(&bytes, &mut items),
            Ok(None) => Err(ModelError::ConnectionLost(None)),
            Err(error) => Err(ModelError::ConnectionLost(Some(Box::new(
                error.without_url(),
            )))),
        };
        for item in items.drain(..) {
            if sender.send(Ok(item)).await.is_err() {
                return;
            }
        }
        match outcome {
            Ok(false) => {}
            Ok(true) => return,
            Err(error) => {
                let _ = sender.send(Err(api_key.redact(error))).await;
                return;
            }
        }
    }
}

#[derive(Deserialize)]
struct ErrorBody {
    error: ApiError,
}

async fn status_error(mut response: reqwest::Response) -> ModelError {
    let status = response.status().as_u16();
    let should_retry = should_retry(response.headers());
    let retry_after = retry_after(response.headers());

    let mut body = Vec::new();
    while body.len() < ERROR_BODY_LIMIT {
        match response.chunk().await {
            Ok(Some(bytes)) => body.extend_from_slice(&bytes),
            Ok(None) | Err(_) => break,
        }
    }
    let body = String::from_utf8_lossy(&body);
    let excerpt = || body.chars().take(EXCERPT_CHARS).collect::<String>();
    let message = || match serde_json::from_str::<ErrorBody>(&body) {
        Ok(parsed) if !parsed.error.message.is_empty() => parsed.error.message,
        _ => excerpt(),
    };

    // When the API asks for no retry, the error is reported by its status,
    // so that every rate limit and overload a caller sees is worth retrying.
    let retry_refused = should_retry == Some(false);
    match status {
        401 => ModelError::Authentication { message: message() },
        429 if !retry_refused => ModelError::RateLimited {
            message: message(),
            retry_after,
        },
        529 if !retry_refused => ModelError::Overloaded { message: message() },
        _ => ModelError::Http {
            status,
            body: excerpt(),
            retryable: should_retry.unwrap_or(matches!(status, 408 | 409) || status >= 500),
        },
    }
}

fn should_retry(headers: &HeaderMap) -> Option<bool> {
    match headers.get("x-should-retry")?.as_bytes() {
        b"true" => Some(true),
        b"false" => Some(false),
        _ => None,
    }
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let seconds = headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Duration::try_from_secs_f64(seconds).ok()
}

fn key_from(variable: Result<String, VarError>) -> Result<String, ModelError> {
    match variable {
        Ok(key) if !key.is_empty() => Ok(key),
        Ok(_) | Err(VarError::NotPresent) => {
            Err(ModelError::Config(format!("{API_KEY_VARIABLE} is not set")))
        }
        Err(VarError::NotUnicode(_)) => Err(ModelError::Config(format!(
            "{API_KEY_VARIABLE} is not valid Unicode"
        ))),
    }
}

/// The API key, kept out of everything this adapter prints or returns.
#[derive(Clone)]
struct ApiKey {
    text: String,
    header: HeaderValue,
}

impl ApiKey {
    fn new(text: String) -> Result<Self, ModelError> {
        if text.is_empty() {
            return Err(ModelError::Config("the API key is empty".to_owned()));
        }
        let mut header = HeaderValue::from_str(&text).map_err(|_| {
            ModelError::Config("the API key cannot be sent as an HTTP header".to_owned())
        })?;
        header.set_sensitive(true);
        Ok(Self { text, header })
    }

    /// Removes the key from text that came from outside, in case a server
    /// or proxy echoed it.
    fn redact(&self, error: ModelError) -> ModelError {
        let clean = |text: String| text.replace(&self.text, REDACTED);
        match error {
            ModelError::Authentication { message } => ModelError::Authentication {
                message: clean(message),
            },
            ModelError::RateLimited {
                message,
                retry_after,
            } => ModelError::RateLimited {
                message: clean(message),
                retry_after,
            },
            ModelError::Overloaded { message } => ModelError::Overloaded {
                message: clean(message),
            },
            ModelError::Http {
                status,
                body,
                retryable,
            } => ModelError::Http {
                status,
                body: clean(body),
                retryable,
            },
            ModelError::Provider {
                kind,
                message,
                retryable,
            } => ModelError::Provider {
                kind: clean(kind),
                message: clean(message),
                retryable,
            },
            ModelError::MalformedStream(reason) => ModelError::MalformedStream(clean(reason)),
            error @ (ModelError::Config(_)
            | ModelError::Connect(_)
            | ModelError::ConnectionLost(_)
            | ModelError::ScriptExhausted) => error,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn the_key_comes_from_the_environment_variable() {
        assert_eq!(
            key_from(Ok("sk-ant-test".to_owned())).unwrap(),
            "sk-ant-test"
        );
    }

    #[test]
    fn a_missing_or_unusable_variable_is_a_configuration_error() {
        let cases = [
            Err(VarError::NotPresent),
            Ok(String::new()),
            Err(VarError::NotUnicode(OsString::from("key"))),
        ];
        for variable in cases {
            let error = key_from(variable).unwrap_err();

            assert!(
                matches!(&error, ModelError::Config(reason) if reason.contains("ANTHROPIC_API_KEY")),
                "got {error:?}"
            );
            assert!(!error.is_retryable());
        }
    }

    #[test]
    fn a_key_that_cannot_be_a_header_is_rejected_without_being_shown() {
        for key in ["", "sk-ant-\nsecret"] {
            let error = ClaudeModel::new(key).unwrap_err();

            assert!(matches!(error, ModelError::Config(_)));
            assert!(!format!("{error} {error:?}").contains("secret"));
        }
    }

    #[test]
    fn retry_after_is_read_as_seconds() {
        let headers = |value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, HeaderValue::from_static(value));
            headers
        };

        assert_eq!(retry_after(&headers("7")), Some(Duration::from_secs(7)));
        assert_eq!(
            retry_after(&headers("1.5")),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(retry_after(&headers("Wed, 21 Oct 2026 07:28:00 GMT")), None);
        assert_eq!(retry_after(&headers("-1")), None);
        assert_eq!(retry_after(&HeaderMap::new()), None);
    }
}
