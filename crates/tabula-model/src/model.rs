use tokio::sync::mpsc;

use crate::{ModelError, Request, StreamItem};

/// The reply to one request, arriving as it is generated.
///
/// It yields `Ok` items until the response is complete, which the model
/// marks with [`StreamItem::Finish`] before the stream ends with `None`. A
/// failure arrives as a single `Err`, which is always the last item.
///
/// The stream is independent of the model that produced it, so it can be
/// moved to another task. Dropping it cancels the request.
#[derive(Debug)]
pub struct ResponseStream {
    pub items: mpsc::Receiver<Result<StreamItem, ModelError>>,
}

impl ResponseStream {
    pub async fn next_item(&mut self) -> Option<Result<StreamItem, ModelError>> {
        self.items.recv().await
    }
}

pub trait Model {
    /// Starts one turn. An `Err` here means no response began. Once a
    /// stream is returned, later failures arrive through it.
    fn stream(
        &self,
        request: Request,
    ) -> impl Future<Output = Result<ResponseStream, ModelError>> + Send;
}
