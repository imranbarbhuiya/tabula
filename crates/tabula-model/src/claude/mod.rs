//! The adapter for the Claude Messages API, streamed over server-sent events.

mod decode;
mod sse;
mod wire;

use std::env::{self, VarError};
use std::fmt;
use std::time::Duration;

use reqwest::Url;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderValue, RETRY_AFTER};
use reqwest::redirect::Policy;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::timeout;

use self::decode::Decoder;
use self::wire::{ApiError, Settings};
use crate::{Model, ModelError, ModelFuture, Request, ResponseStream, StreamItem};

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
/// How long to wait for the body to end once the message is complete.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const CHANNEL_CAPACITY: usize = 64;
const ERROR_BODY_LIMIT: usize = 64 * 1024;
const EXCERPT_CHARS: usize = 500;

/// How much the model thinks and writes for a reply. A lower level answers
/// sooner and costs less, a higher one is more thorough. Which levels a
/// model takes, and which one it uses when none is set, differs by model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
    Low,
    Medium,
    High,
    XHigh,
    Max,
}

/// What the API keeps ready between requests, so that a later request with
/// the same beginning starts sooner and costs less. Only a beginning that is
/// byte for byte the same is found again, which is one more reason to follow
/// the rules on [`Request`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PromptCache {
    Off,
    /// The tools and the system prompt. For requests that share those and
    /// differ in their messages, such as one-shot requests.
    Prefix,
    /// The tools, the system prompt and the conversation up to its last
    /// message. For a history that grows by appending, as in a tool loop.
    /// A request whose last message is never sent again pays for writing a
    /// cache entry that nothing reads, so use [`Prefix`](Self::Prefix) there.
    #[default]
    Conversation,
}

/// How long a cached prompt stays ready after it was last used. Writing an
/// entry that lasts an hour costs more, so it pays off only when requests of
/// one conversation are regularly more than five minutes apart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CacheLifetime {
    #[default]
    FiveMinutes,
    OneHour,
}

/// A Claude model behind the streaming Messages API.
///
/// Requests are sent once: nothing is retried here, and
/// [`ModelError::is_retryable`] tells the caller when trying again can help.
/// Cloning is cheap, and clones share one connection pool, also after they
/// were given different settings. A connection is free for the next request
/// once the stream of the one before has ended, a moment after its `Finish`.
///
/// The settings are sent with every request, and changing one in the middle
/// of a conversation discards what the API cached for it. Give each use its
/// own `ClaudeModel` and keep it for the whole conversation.
///
/// A history built the way the crate documentation describes is always sent
/// in a form the API accepts: a message with nothing to send is left out,
/// neighbouring messages of one role go as one, tool results move to the
/// front of their message, and a call without a result gets one that says
/// it was not run.
#[derive(Clone)]
pub struct ClaudeModel {
    http: reqwest::Client,
    api_key: ApiKey,
    endpoint: Url,
    settings: Settings,
}

impl ClaudeModel {
    pub const DEFAULT_MODEL: &'static str = "claude-opus-5-6";

    /// A client for [`DEFAULT_MODEL`](Self::DEFAULT_MODEL) at the public API.
    pub fn new(api_key: impl Into<String>) -> Result<Self, ModelError> {
        let api_key = ApiKey::new(api_key.into())?;
        // A redirect would carry the key to wherever it points.
        let http = reqwest::Client::builder()
            .redirect(Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(IDLE_TIMEOUT)
            .build()
            .map_err(|error| {
                ModelError::Config(format!("the HTTP client failed to start: {error}"))
            })?;
        Ok(Self {
            http,
            api_key,
            endpoint: endpoint(DEFAULT_BASE_URL)?,
            settings: Settings {
                model: Self::DEFAULT_MODEL.to_owned(),
                effort: None,
                cache: PromptCache::default(),
                cache_lifetime: CacheLifetime::default(),
            },
        })
    }

    /// Like [`new`](Self::new), with the key read from `ANTHROPIC_API_KEY`.
    pub fn from_env() -> Result<Self, ModelError> {
        Self::new(key_from(env::var(API_KEY_VARIABLE))?)
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.settings.model = model.into();
        self
    }

    /// Sends requests to another origin, such as a local stand-in for the
    /// API. It has to be an absolute `http` or `https` URL, and the path of
    /// the endpoint is appended to it.
    pub fn with_base_url(mut self, base_url: impl AsRef<str>) -> Result<Self, ModelError> {
        self.endpoint = endpoint(base_url.as_ref())?;
        Ok(self)
    }

    /// Sets the effort instead of leaving it to the model's default, which
    /// is `Medium` for [`DEFAULT_MODEL`](Self::DEFAULT_MODEL). The model
    /// thinks before it writes, so where the time to the first text matters
    /// more than depth, `Low` is the setting to try first.
    pub fn with_effort(mut self, effort: Effort) -> Self {
        self.settings.effort = Some(effort);
        self
    }

    pub fn with_prompt_cache(mut self, cache: PromptCache) -> Self {
        self.settings.cache = cache;
        self
    }

    pub fn with_cache_lifetime(mut self, lifetime: CacheLifetime) -> Self {
        self.settings.cache_lifetime = lifetime;
        self
    }

    async fn start(&self, request: Request) -> Result<ResponseStream, ModelError> {
        let response = self
            .http
            .post(self.endpoint.clone())
            .header("x-api-key", self.api_key.header.clone())
            .header("anthropic-version", API_VERSION)
            .header(CONTENT_TYPE, "application/json")
            .body(wire::body(&self.settings, &request).to_string())
            .send()
            .await
            .map_err(|error| {
                if error.is_builder() {
                    ModelError::Config("the request could not be built".to_owned())
                } else {
                    ModelError::Connect(Box::new(error.without_url()))
                }
            })?;
        if !response.status().is_success() {
            return Err(status_error(response, &self.api_key).await);
        }

        let (sender, items) = mpsc::channel(CHANNEL_CAPACITY);
        tokio::spawn(pump(response, sender, self.api_key.clone()));
        Ok(ResponseStream { items })
    }
}

impl fmt::Debug for ClaudeModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaudeModel")
            .field("model", &self.settings.model)
            .field("origin", &self.endpoint.origin().ascii_serialization())
            .finish_non_exhaustive()
    }
}

impl Model for ClaudeModel {
    fn stream(&self, request: Request) -> ModelFuture<'_> {
        Box::pin(self.start(request))
    }
}

fn endpoint(base_url: &str) -> Result<Url, ModelError> {
    let unusable =
        |reason: String| ModelError::Config(format!("the base URL cannot be used: {reason}"));
    let url = Url::parse(&format!("{}/v1/messages", base_url.trim_end_matches('/')))
        .map_err(|error| unusable(error.to_string()))?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(unusable(
            "it has to start with http:// or https://".to_owned(),
        ));
    }
    Ok(url)
}

/// Reads the response body until it is complete, it fails, or the stream is
/// dropped. Returning before the body ended drops the response, which closes
/// its connection and with it the request.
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
            Ok(true) => {
                // A connection goes back to the pool only once its body was
                // read to the end, which comes a moment after the last
                // event. The stream stays open meanwhile, so that its end
                // means the connection is free.
                let rest = async { while let Ok(Some(_)) = response.chunk().await {} };
                let _ = timeout(DRAIN_TIMEOUT, rest).await;
                return;
            }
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

async fn status_error(mut response: reqwest::Response, api_key: &ApiKey) -> ModelError {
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
    // The key is removed before anything is cut, because a cut through the
    // key would leave a part of it that no longer matches.
    let body = api_key.clean(String::from_utf8_lossy(&body).into_owned());
    let excerpt: String = body.chars().take(EXCERPT_CHARS).collect();
    let reported = serde_json::from_str::<ErrorBody>(&body)
        .ok()
        .map(|body| body.error);
    let spend_limit = reported.as_ref().is_some_and(ApiError::is_spend_limit);
    let stale_reasoning = reported.as_ref().is_some_and(ApiError::is_stale_reasoning);
    let message = match reported {
        Some(error) if !error.message.is_empty() => error.message,
        _ => excerpt.clone(),
    };

    // When the API asks for no retry, the error is reported by its status,
    // so that every rate limit and overload a caller sees is worth retrying.
    let retry_refused = should_retry == Some(false);
    let error = match status {
        400 if stale_reasoning => ModelError::StaleOpaque { message },
        401 => ModelError::Authentication { message },
        429 if spend_limit => ModelError::SpendLimit { message },
        429 if !retry_refused => ModelError::RateLimited {
            message,
            retry_after,
        },
        529 if !retry_refused => ModelError::Overloaded {
            message,
            retry_after,
        },
        _ => ModelError::Http {
            status,
            body: excerpt,
            retryable: should_retry.unwrap_or(matches!(status, 408 | 409) || status >= 500),
            retry_after,
        },
    };
    api_key.redact(error)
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
    /// The key as it reads inside a JSON string.
    escaped: String,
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
        let quoted = Value::from(text.as_str()).to_string();
        let escaped = quoted[1..quoted.len() - 1].to_owned();
        Ok(Self {
            text,
            escaped,
            header,
        })
    }

    /// Removes the key from text that came from outside, in case a server
    /// or proxy echoed it.
    fn clean(&self, text: String) -> String {
        let text = text.replace(&self.text, REDACTED);
        if self.escaped == self.text {
            text
        } else {
            text.replace(&self.escaped, REDACTED)
        }
    }

    fn redact(&self, error: ModelError) -> ModelError {
        let clean = |text| self.clean(text);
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
            ModelError::SpendLimit { message } => ModelError::SpendLimit {
                message: clean(message),
            },
            ModelError::Overloaded {
                message,
                retry_after,
            } => ModelError::Overloaded {
                message: clean(message),
                retry_after,
            },
            ModelError::StaleOpaque { message } => ModelError::StaleOpaque {
                message: clean(message),
            },
            ModelError::Http {
                status,
                body,
                retryable,
                retry_after,
            } => ModelError::Http {
                status,
                body: clean(body),
                retryable,
                retry_after,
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
    fn the_key_is_removed_as_it_is_and_as_json_writes_it() {
        let key = ApiKey::new(r#"sk-ant-"quoted"\key"#.to_owned()).unwrap();
        let body = serde_json::json!({ "error": { "message": key.text } }).to_string();
        assert!(!body.contains(&key.text));

        let cleaned = key.clean(format!("{body} {}", key.text));

        assert_eq!(cleaned, r#"{"error":{"message":"[redacted]"}} [redacted]"#);
    }

    #[test]
    fn the_endpoint_is_appended_to_the_base_url() {
        let endpoint = |base_url| endpoint(base_url).unwrap().to_string();

        assert_eq!(
            endpoint("http://127.0.0.1:8080/"),
            "http://127.0.0.1:8080/v1/messages"
        );
        assert_eq!(
            endpoint("https://gateway.example/claude"),
            "https://gateway.example/claude/v1/messages"
        );
    }

    #[test]
    fn a_base_url_without_an_http_scheme_is_a_configuration_error() {
        for base_url in [
            "",
            "api.anthropic.com",
            "localhost:8080",
            "ftp://example.com",
        ] {
            let error = endpoint(base_url).unwrap_err();

            assert!(matches!(error, ModelError::Config(_)), "got {error:?}");
            assert!(!error.is_retryable());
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
