use std::fmt;
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use tabula_model::{Message, Model, ModelError, Request, StopReason, StreamItem};
use tabula_scene::{Placement, SurfaceId};
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};

use crate::fence::Unfence;
use crate::prompts::WRITER_INSTRUCTIONS;
use crate::release;
use crate::retry::RetryPolicy;

/// A document can be long, and thinking counts towards the limit as well.
const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 64_000;

/// Twenty patches a second reads as continuous writing, and costs every page far less than a
/// patch for each token would.
const DEFAULT_FLUSH_INTERVAL: Duration = Duration::from_millis(50);

/// Longer than a model that is still working stays silent for.
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

/// The shape of the screen that a placement is described against.
const SCREEN_ASPECT: f64 = 16.0 / 9.0;

/// Writes the document of one surface at a time with a text model. Cloning is cheap, and
/// clones share the model.
///
/// Each document is one request: [`WRITER_INSTRUCTIONS`] as the system prompt and a single
/// message that holds the brief, where the surface sits and, for an amendment, the document
/// it shows now. The model's text is the document. It is passed on in pieces no more often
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

    /// The least time between two pieces of one document reaching the screen.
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
                    return Outcome::Failed("no one is waiting for it".to_owned());
                }
                Err(Stop::Silent) => {
                    let waited = self.idle_timeout.as_secs_f64();
                    return Outcome::Failed(format!("the writer went silent for {waited} seconds"));
                }
                Err(Stop::Model(error)) => error,
            };
            if page.sent_any || !error.is_retryable() || retries == self.retry.retries {
                return Outcome::Failed(error.to_string());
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
        let mut flush = interval(self.flush_interval);
        flush.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let item = tokio::select! {
                biased;
                _ = flush.tick(), if !page.unsent.is_empty() => {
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
            brief,
            current,
        } = self;
        let place = describe(placement);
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

/// A placement in words a model lays a document out by.
fn describe(placement: &Placement) -> String {
    match placement {
        Placement::Fullscreen => {
            "the surface fills the whole screen, a television in landscape, most often 16:9."
                .to_owned()
        }
        Placement::Region(region) => {
            let percent = |fraction: f64| (fraction * 100.0).round();
            let shape = region.w() * SCREEN_ASPECT / region.h();
            format!(
                "the surface is a region of the screen, a television in landscape, most often \
                 16:9. It covers {}% of the screen's width and {}% of its height, with its left \
                 edge {}% of the way across and its top edge {}% of the way down, which makes \
                 its viewport about {shape:.1} times as wide as it is tall.",
                percent(region.w()),
                percent(region.h()),
                percent(region.x()),
                percent(region.y()),
            )
        }
    }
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
    /// Why there is no document, in words fit for the model that asked for it.
    Failed(String),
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
                return Ok(Outcome::Failed(
                    "the writer declined to write it".to_owned(),
                ));
            }
            StopReason::ToolUse => {
                return Ok(Outcome::Failed(
                    "the writer stopped before the end".to_owned(),
                ));
            }
            StopReason::Other(reason) => {
                return Ok(Outcome::Failed(format!(
                    "the writer stopped before the end ({reason})"
                )));
            }
        };
        let rest = mem::take(&mut self.unfence).finish();
        self.unsent.push_str(&rest);
        if !self.unsent.is_empty() {
            self.send().await?;
        }
        if self.sent_any {
            Ok(outcome)
        } else {
            Ok(Outcome::Failed("the writer wrote nothing".to_owned()))
        }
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
                 viewport about 0.9 times as wide as it is tall."
            ),
            "{message}"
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
