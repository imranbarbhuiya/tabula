//! The agent runtime: what turns a typed request into an answer and a screen.
//!
//! Two models work together. A fast front model talks to the person and decides what the
//! screen should show. A writer model writes each surface's document, which is put on screen
//! while it is written, so the front model can keep talking meanwhile.
//!
//! - [`TextProvider`] is a [`tabula_live::Provider`] played by any [`tabula_model::Model`]:
//!   text mode, where typed lines stand in for speech.
//! - [`Runtime`] owns the [`Scene`](tabula_scene::Scene). It feeds the shell's typed lines
//!   to a live session, shows what is said as captions, carries out the session's tool calls
//!   and reports every change of the scene to the shell.
//! - [`tools`] are what the front model changes the screen with, and [`session_config`] is
//!   the session that offers them.
//! - [`Writer`] writes one document from a brief.
//!
//! ```no_run
//! # async fn start(
//! #     front: impl tabula_model::Model + 'static,
//! #     writer: impl tabula_model::Model + 'static,
//! # ) -> Result<(), Box<dyn std::error::Error>> {
//! use tabula_agent::{Runtime, TextProvider, Writer, session_config};
//! use tabula_live::Provider;
//! use tabula_shell::{Shell, ShellConfig};
//!
//! let mut shell = Shell::bind("127.0.0.1:0".parse()?, ShellConfig { text_mode: true }).await?;
//! let lines = shell.lines.take().ok_or("text mode is on")?;
//! let session = TextProvider::new(front).connect(session_config()).await?;
//! println!("open {}", shell.url());
//! Runtime::new(session, shell.handle.clone(), lines, Writer::new(writer)).run().await?;
//! # Ok(())
//! # }
//! ```

mod captions;
mod fence;
mod prompts;
mod retry;
mod runtime;
mod text;
mod tools;
mod writer;

use std::time::Duration;

use tabula_model::ResponseStream;

pub use prompts::{FRONT_INSTRUCTIONS, WRITER_INSTRUCTIONS};
pub use retry::RetryPolicy;
pub use runtime::{Runtime, RuntimeError};
pub use text::TextProvider;
pub use tools::{session_config, tools};
pub use writer::Writer;

/// How long a response may take to end once it has said how it finished.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);

/// Reads a response that has already finished through to its end, without making anyone
/// wait for it. A model's connection is free for the next request only once its stream has
/// ended, and dropping the stream instead would close the connection.
pub(crate) fn release(mut stream: ResponseStream) {
    tokio::spawn(async move {
        let rest = async { while stream.next_item().await.is_some() {} };
        let _ = tokio::time::timeout(RELEASE_TIMEOUT, rest).await;
    });
}
