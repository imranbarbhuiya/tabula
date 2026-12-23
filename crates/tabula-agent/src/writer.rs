use std::fmt;
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use tabula_model::{Message, Model, ModelError, Request, StopReason, StreamItem};
use tabula_scene::{Placement, SurfaceId};
use tabula_shell::StageSize;
use tokio::sync::mpsc;
use tokio::time::{Interval, MissedTickBehavior, interval, sleep, timeout};

use crate::fence::Unfence;
use crate::prompts::WRITER_INSTRUCTIONS;
use crate::retry::RetryPolicy;
use crate::{release, with_causes};

/// A document can be long, and thinking counts towards the limit as well.
const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 64_000;

/// Twenty patches a second reads as continuous writing, and costs every page far less than a
/// patch for each token would.
const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// Longer than a model that is still working stays silent for.
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// The shape a screen is taken to have until a page has said what shape its stage is.
const USUAL_ASPECT: f64 = 16.0 / 9.0;

/// Writes the document of one surface at a time with a text model. Cloning is cheap, and
/// clones share the model.
///
/// Each document is one request: [`WRITER_INSTRUCTIONS`] as the system prompt and a single
/// message that holds the brief, where the surface sits, what shape that makes it and, for an
/// amendment, the document it shows now. The model's text is the document. It is passed on in pieces no more often
/// than the flush interval, with a Markdown code fence around it taken off.
///
/// A request that fails before any of the document was passed on is sent again as the
/// [`RetryPolicy`] allows. Once a part is on screen, a failure fails the document. So does a
/// model that stays silent for longer than the idle timeout.
#[derive(Clone)]
pub struct Writer {
    model: Arc<dyn Model>,
    max_output_tokens: u32,
    flush_interval: Duration,
    idle_timeout: Duration,
    retry: RetryPolicy,
}

impl Writer {
    pub fn new(model: impl Model + 'static) -> Self {
        Self {
            model: Arc::new(model),
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            flush_interval: DEFAULT_FLUSH_INTERVAL,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            retry: RetryPolicy::default(),
        }
    }

    /// The most tokens the model may generate for one document, thinking included.
    pub fn with_max_output_tokens(mut self, max_output_tokens: u32) -> Self {
        self.max_output_tokens = max_output_tokens;
        self
    }

    /// The least time between two pieces of one document reaching the screen. Zero passes
    /// every piece on as the model sends it.
    pub fn with_flush_interval(mut self, flush_interval: Duration) -> Self {
        self.flush_interval = flush_interval;
        self
    }

    /// How long the model may go without sending anything before its document is failed.
    pub fn with_idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// Writes one document, sending its pieces to `chunks` as they are ready, and returns how
    /// it ended. Every piece has been sent by the time this returns.
    pub(crate) async fn write(
        self,
        commission: Commission,
        surface: SurfaceId,
        serial: u64,
        chunks: mpsc::Sender<Chunk>,
    ) -> Outcome {
        let request = Request {
            system: WRITER_INSTRUCTIONS.to_owned(),
            messages: vec![Message::user(commission.message())],
            tools: Vec::new(),
            max_output_tokens: self.max_output_tokens,
        };
        let mut retries = 0;
        loop {
            let mut page = Page {
                surface: surface.clone(),
                serial,
                chunks: &chunks,
                unfence: Unfence::default(),
                unsent: String::new(),
                sent_any: false,
            };
            let error = match self.attempt(request.clone(), &mut page).await {
                Ok(outcome) => return outcome,
                Err(Stop::Unwanted) => {
                    return Outcome::failed(Failure::Other, "no one is waiting for the document");
                }
                Err(Stop::Silent) => {
                    let waited = self.idle_timeout.as_secs_f64();
                    return Outcome::Failed {
                        failure: Failure::TooSlow,
                        raw: format!("the model sent nothing for {waited} seconds"),
                    };
                }
                Err(Stop::Model(error)) => error,
            };
            if page.sent_any || !error.is_retryable() || retries == self.retry.retries {
                return Outcome::Failed {
                    failure: Failure::of(&error),
                    raw: with_causes(&error),
                };
            }
            sleep(self.retry.delay(retries, &error)).await;
            retries += 1;
        }
    }

    async fn attempt(&self, request: Request, page: &mut Page<'_>) -> Result<Outcome, Stop> {
        let mut stream = timeout(self.idle_timeout, self.model.stream(request))
            .await
            .map_err(|_| Stop::Silent)?
            .map_err(Stop::Model)?;
        // An interval cannot be zero. Without one, nothing is held back.
        let mut flush = (!self.flush_interval.is_zero()).then(|| {
            let mut flush = interval(self.flush_interval);
            flush.set_missed_tick_behavior(MissedTickBehavior::Delay);
            flush
        });
        loop {
            let item = tokio::select! {
                biased;
                () = due(&mut flush), if !page.unsent.is_empty() => {
                    page.send().await?;
                    continue;
                }
                item = timeout(self.idle_timeout, stream.next_item()) => item,
            };
            match item.map_err(|_| Stop::Silent)? {
                Some(Ok(StreamItem::TextDelta(text))) => page.take(&text),
                Some(Ok(StreamItem::ToolCall(_) | StreamItem::Opaque(_))) => {}
                Some(Ok(StreamItem::Finish { stop_reason, .. })) => {
                    release(stream);
                    return page.close(stop_reason).await;
                }
                Some(Err(error)) => return Err(Stop::Model(error)),
                // A complete response ends with `Finish`, so this one was cut short.
                None => return Err(Stop::Model(ModelError::ConnectionLost(None))),
            }
        }
    }
}

/// Waits until the next piece may go to the screen, which is at once when none is held back.
async fn due(flush: &mut Option<Interval>) {
    if let Some(flush) = flush {
        flush.tick().await;
    }
}

impl fmt::Debug for Writer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Writer")
            .field("max_output_tokens", &self.max_output_tokens)
            .field("flush_interval", &self.flush_interval)
            .field("idle_timeout", &self.idle_timeout)
            .field("retry", &self.retry)
            .finish_non_exhaustive()
    }
}

/// What a writer is asked to write.
#[derive(Debug)]
pub(crate) struct Commission {
    pub title: String,
    pub placement: Placement,
    /// How large the stage is that the placement is a share of, when a page has said.
    pub stage: Option<StageSize>,
    /// What the document should contain, or the change to make to `current`.
    pub brief: String,
    /// The document to amend, when the surface is to keep what it shows apart from a change.
    pub current: Option<String>,
}

impl Commission {
    /// The one message of the writer's request.
    fn message(&self) -> String {
        let Self {
            title,
            placement,
            stage,
            brief,
            current,
        } = self;
        let place = describe(placement, *stage);
        match current {
            None => format!("Surface title: {title}\nWhere it sits: {place}\n\nBrief:\n{brief}"),
            Some(current) => format!(
                "Surface title: {title}\nWhere it sits: {place}\n\n\
                 The surface shows this document now:\n\n\
                 <current_document>\n{current}\n</current_document>\n\n\
                 Change to make:\n{brief}"
            ),
        }
    }
}

/// A placement in words a model lays a document out by. The shape it comes to is worked out
/// from the stage a page reported. Until one has, the screen is taken to be a television.
fn describe(placement: &Placement, stage: Option<StageSize>) -> String {
    let aspect = stage.map_or(USUAL_ASPECT, StageSize::aspect);
    let television = match stage {
        Some(_) => "",
        None => ", a television in landscape, most often 16:9",
    };
    match placement {
        Placement::Fullscreen if stage.is_some() => format!(
            "the surface fills the whole screen, which makes its viewport {}.",
            shape(aspect)
        ),
        Placement::Fullscreen => format!("the surface fills the whole screen{television}."),
        Placement::Region(region) => format!(
            "the surface is a region of the screen{television}. It covers {}% of the screen's \
             width and {}% of its height, with its left edge {}% of the way across and its top \
             edge {}% of the way down, which makes its viewport {}.",
            percent(region.w()),
            percent(region.h()),
            percent(region.x()),
            percent(region.y()),
            shape(region.w() * aspect / region.h()),
        ),
    }
}

/// The shape of a viewport that is `aspect` times as wide as it is tall, said by its longer
/// side: a tall one would otherwise come to a share of one that rounds to nothing.
fn shape(aspect: f64) -> String {
    if aspect < 1.0 {
        let tall = 1.0 / aspect;
        format!("about {tall:.1} times as tall as it is wide")
    } else {
        format!("about {aspect:.1} times as wide as it is tall")
    }
}

/// A share of the screen in whole percents, which is as finely as a writer is told one.
pub(crate) fn percent(share: f64) -> f64 {
    (share * 100.0).round()
}

/// The next piece of a document.
#[derive(Debug)]
pub(crate) struct Chunk {
    pub surface: SurfaceId,
    /// Which writing of the surface's document this piece belongs to.
    pub serial: u64,
    pub html: String,
}

/// How the writing of a document ended.
#[derive(Debug)]
pub(crate) enum Outcome {
    Finished,
    /// The model ran into its output limit, so the document stops short of its end.
    CutOff,
    Failed {
        failure: Failure,
        /// What happened in full, the provider's own words included. It is for whoever runs
        /// the system, and never for a model or the person.
        raw: String,
    },
}

impl Outcome {
    fn failed(failure: Failure, raw: &str) -> Self {
        Self::Failed {
            failure,
            raw: raw.to_owned(),
        }
    }
}

/// The kinds of failure that the front model is told apart, each in a fixed phrase. What a
/// provider says about a failure can be long, stays in the conversation and may be read out,
/// so none of it goes into the phrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    Unreachable,
    Busy,
    /// The provider would not take the request: the key, the account or the request itself.
    Refused,
    /// The model took the request and would not write the document.
    Declined,
    BrokeOff,
    TooSlow,
    Empty,
    /// The model ran into its output limit before it had written anything, or where a document
    /// that stops short is of no use.
    CutOff,
    Other,
}

impl Failure {
    /// The failure as a reason that completes "it failed: ".
    pub(crate) fn phrase(self) -> &'static str {
        match self {
            Self::Unreachable => "the writer's model could not be reached",
            Self::Busy => "the writer's model is busy",
            Self::Refused => "the request to the writer's model was refused",
            Self::Declined => "the writer declined to write it",
            Self::BrokeOff => "the writing broke off before the end",
            Self::TooSlow => "the writer took too long",
            Self::Empty => "the writer wrote nothing",
            Self::CutOff => "the writer ran into the length limit before the document was finished",
            Self::Other => "something went wrong while writing",
        }
    }

    fn of(error: &ModelError) -> Self {
        match error {
            ModelError::Connect(_) => Self::Unreachable,
            ModelError::RateLimited { .. }
            | ModelError::Overloaded { .. }
            | ModelError::Http {
                retryable: true, ..
            }
            | ModelError::Provider {
                retryable: true, ..
            } => Self::Busy,
            ModelError::Config(_)
            | ModelError::Authentication { .. }
            | ModelError::SpendLimit { .. }
            | ModelError::Http {
                retryable: false, ..
            } => Self::Refused,
            ModelError::ConnectionLost(_) => Self::BrokeOff,
            ModelError::StaleOpaque { .. }
            | ModelError::Provider {
                retryable: false, ..
            }
            | ModelError::MalformedStream(_)
            | ModelError::ScriptExhausted => Self::Other,
        }
    }
}

enum Stop {
    Model(ModelError),
    Silent,
    /// The receiver of the pieces is gone.
    Unwanted,
}

/// One document on its way to the screen.
struct Page<'a> {
    surface: SurfaceId,
    serial: u64,
    chunks: &'a mpsc::Sender<Chunk>,
    unfence: Unfence,
    /// What belongs to the document and has not been sent yet.
    unsent: String,
    sent_any: bool,
}

impl Page<'_> {
    fn take(&mut self, text: &str) {
        let html = self.unfence.push(text);
        self.unsent.push_str(&html);
    }

    async fn send(&mut self) -> Result<(), Stop> {
        let chunk = Chunk {
            surface: self.surface.clone(),
            serial: self.serial,
            html: mem::take(&mut self.unsent),
        };
        self.sent_any = true;
        self.chunks.send(chunk).await.map_err(|_| Stop::Unwanted)
    }

    async fn close(&mut self, stop_reason: StopReason) -> Result<Outcome, Stop> {
        let outcome = match stop_reason {
            StopReason::EndTurn => Outcome::Finished,
            StopReason::MaxTokens => Outcome::CutOff,
            StopReason::Refusal => {
                return Ok(Outcome::failed(
                    Failure::Declined,
                    "the model refused the request",
                ));
            }
            StopReason::ToolUse => {
                return Ok(Outcome::failed(
                    Failure::BrokeOff,
                    "the model stopped to call a tool, and it has none",
                ));
            }
            StopReason::Other(reason) => {
                return Ok(Outcome::Failed {
                    failure: Failure::BrokeOff,
                    raw: format!("the model stopped for a reason of its provider's: {reason}"),
                });
            }
        };
        let rest = mem::take(&mut self.unfence).finish();
        self.unsent.push_str(&rest);
        if !self.unsent.is_empty() {
            self.send().await?;
        }
        if self.sent_any {
            return Ok(outcome);
        }
        // Thinking counts towards the limit, and can use all of it up.
        Ok(match outcome {
            Outcome::CutOff => Outcome::failed(
                Failure::CutOff,
                "the model ran into its output limit before it had written any of the document",
            ),
            _ => Outcome::failed(Failure::Empty, "the response held no document"),
        })
    }
}

#[cfg(test)]
mod tests {
    use tabula_scene::Region;

    use super::*;

    fn commission(placement: Placement, current: Option<&str>) -> Commission {
        Commission {
            title: "Tea guide".to_owned(),
            placement,
            stage: None,
            brief: "Five steps for a pot of tea.".to_owned(),
            current: current.map(str::to_owned),
        }
    }

    #[test]
    fn a_new_document_is_asked_for_by_its_title_place_and_brief() {
        assert_eq!(
            commission(Placement::Fullscreen, None).message(),
            "Surface title: Tea guide\n\
             Where it sits: the surface fills the whole screen, a television in landscape, \
             most often 16:9.\n\n\
             Brief:\nFive steps for a pot of tea."
        );
    }

    #[test]
    fn a_region_is_described_by_its_share_of_the_screen_and_its_shape() {
        let right_half = Placement::Region(Region::new(0.5, 0.0, 0.5, 1.0).unwrap());

        let message = commission(right_half, None).message();

        assert!(
            message.contains(
                "It covers 50% of the screen's width and 100% of its height, with its left edge \
                 50% of the way across and its top edge 0% of the way down, which makes its \
                 viewport about 1.1 times as tall as it is wide."
            ),
            "{message}"
        );
    }

    #[test]
    fn a_tall_shape_is_described_by_how_much_taller_than_wide_it_is() {
        // A stage ten times as tall as it is wide, and a tenth of its width from top to bottom.
        let stage = Some(StageSize {
            width: 400,
            height: 4000,
        });
        let column = Placement::Region(Region::new(0.0, 0.0, 0.1, 1.0).unwrap());
        let told = |placement| {
            Commission {
                stage,
                ..commission(placement, None)
            }
            .message()
        };

        let whole = told(Placement::Fullscreen);
        assert!(
            whole.contains("which makes its viewport about 10.0 times as tall as it is wide."),
            "{whole}"
        );
        let narrow = told(column);
        assert!(
            narrow.contains("which makes its viewport about 100.0 times as tall as it is wide."),
            "{narrow}"
        );
        assert!(!narrow.contains("times as wide as it is tall"), "{narrow}");
        // A square is as wide as it is tall, and is said the usual way round.
        assert_eq!(shape(1.0), "about 1.0 times as wide as it is tall");
        assert_eq!(shape(0.5), "about 2.0 times as tall as it is wide");
    }

    #[test]
    fn a_surface_is_described_by_the_shape_of_the_stage_a_page_reported() {
        // Text mode at 1280 by 720: the input's band leaves a stage that is wider than 16:9.
        let stage = Some(StageSize {
            width: 1280,
            height: 640,
        });
        let right_half = Placement::Region(Region::new(0.5, 0.0, 0.5, 1.0).unwrap());
        let told = |placement| {
            Commission {
                stage,
                ..commission(placement, None)
            }
            .message()
        };

        assert_eq!(
            told(Placement::Fullscreen),
            "Surface title: Tea guide\n\
             Where it sits: the surface fills the whole screen, which makes its viewport about \
             2.0 times as wide as it is tall.\n\n\
             Brief:\nFive steps for a pot of tea."
        );
        let message = told(right_half);
        assert!(
            message.contains(
                "Where it sits: the surface is a region of the screen. It covers 50% of the \
                 screen's width and 100% of its height, with its left edge 50% of the way \
                 across and its top edge 0% of the way down, which makes its viewport about \
                 1.0 times as wide as it is tall."
            ),
            "{message}"
        );
        assert!(!told(Placement::Fullscreen).contains("16:9"));
    }

    #[test]
    fn every_failure_of_a_model_is_told_in_one_of_a_few_fixed_phrases() {
        let told = |error: ModelError| Failure::of(&error).phrase();

        assert_eq!(
            told(ModelError::Connect("no route to host".into())),
            "the writer's model could not be reached"
        );
        assert_eq!(
            told(ModelError::RateLimited {
                message: "slow down".to_owned(),
                retry_after: None,
            }),
            "the writer's model is busy"
        );
        assert_eq!(
            told(ModelError::Http {
                status: 503,
                body: "upstream connect error".to_owned(),
                retryable: true,
                retry_after: None,
            }),
            "the writer's model is busy"
        );
        assert_eq!(
            told(ModelError::SpendLimit {
                message: "limit reached".to_owned(),
            }),
            "the request to the writer's model was refused"
        );
        assert_eq!(
            told(ModelError::Http {
                status: 400,
                body: "max_tokens: too large".to_owned(),
                retryable: false,
                retry_after: None,
            }),
            "the request to the writer's model was refused"
        );
        assert_eq!(
            told(ModelError::ConnectionLost(None)),
            "the writing broke off before the end"
        );
        assert_eq!(
            told(ModelError::MalformedStream("no event name".to_owned())),
            "something went wrong while writing"
        );
    }

    #[test]
    fn an_amendment_carries_the_current_document_and_the_change() {
        let message = commission(Placement::Fullscreen, Some("<h1>Tea</h1>")).message();

        assert!(
            message.ends_with(
                "The surface shows this document now:\n\n\
                 <current_document>\n<h1>Tea</h1>\n</current_document>\n\n\
                 Change to make:\nFive steps for a pot of tea."
            ),
            "{message}"
        );
    }
}
