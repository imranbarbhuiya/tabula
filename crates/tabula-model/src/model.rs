use std::pin::Pin;

use tokio::sync::mpsc;

use crate::{ModelError, Request, StreamItem};

/// The reply to one request, arriving as it is generated.
///
/// It yields `Ok` items until the response is complete, which the model
/// marks with [`StreamItem::Finish`] before the stream ends with `None`. A
/// failure arrives as a single `Err`, which is always the last item.
///
/// The stream is independent of the model that produced it, so it can be
/// moved to another task. Dropping it before `Finish` cancels the request.
#[derive(Debug)]
pub struct ResponseStream {
    pub items: mpsc::Receiver<Result<StreamItem, ModelError>>,
}

impl ResponseStream {
    pub async fn next_item(&mut self) -> Option<Result<StreamItem, ModelError>> {
        self.items.recv().await
    }
}

/// What [`Model::stream`] returns.
pub type ModelFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ResponseStream, ModelError>> + Send + 'a>>;

/// A model behind any provider. The trait is dyn-compatible, so models of
/// different types can be held as `Box<dyn Model>` or `Arc<dyn Model>` and
/// shared between tasks.
pub trait Model: Send + Sync {
    /// Starts one turn. An `Err` here means no response began. Once a
    /// stream is returned, later failures arrive through it.
    fn stream(&self, request: Request) -> ModelFuture<'_>;
}
