//! The agent runtime: what turns a typed request into an answer and a screen.
//!
//! Two models work together. A fast front model talks to the person and decides what the
//! screen should show. A writer model writes each surface's document, which is put on screen
//! while it is written, so the front model can keep talking meanwhile.
//!
//! - [`TextProvider`] is a [`tabula_live::Provider`] played by any [`tabula_model::Model`]:
//!   text mode, where typed lines stand in for speech.
//! - [`Runtime`] owns the [`Scene`](tabula_scene::Scene). It feeds the shell's typed lines
//!   to a live session along with what the person pointed at before them, shows what is said as
//!   captions, carries out the session's tool calls and reports every change of the scene to
//!   the shell.
//! - [`tools`] are what the front model changes the screen with, and [`session_config`] is
//!   the session that offers them.
//! - [`Writer`] writes one document from a brief.
//! - [`serve`] runs a runtime behind its shell until it is told to stop.
//!
//! Nothing here writes to standard output or standard error. What went wrong is returned, and
//! what whoever runs the system should hear meanwhile is a [`Trouble`], given to the function
//! that [`Runtime::on_trouble`] was told.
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
//! let input = shell.input.take().ok_or("text mode is on")?;
//! let session = TextProvider::new(front).connect(session_config()).await?;
//! println!("open {}", shell.url());
//! let runtime = Runtime::new(session, shell.handle.clone(), input, Writer::new(writer))
//!     .on_trouble(|trouble| eprintln!("{trouble}"));
//! tabula_agent::serve(runtime, shell, async {
//!     let _ = tokio::signal::ctrl_c().await;
//! })
//! .await?;
//! # Ok(())
//! # }
//! ```

mod captions;
mod fence;
mod pointing;
mod prompts;
mod retry;
mod runtime;
mod text;
mod tools;
mod writer;

use std::error::Error;
use std::time::Duration;

use tabula_model::ResponseStream;
use tabula_shell::Shell;

pub use prompts::{FRONT_INSTRUCTIONS, WRITER_INSTRUCTIONS};
pub use retry::RetryPolicy;
pub use runtime::{Runtime, RuntimeError, Trouble};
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

/// Runs `runtime` behind `shell`, the shell it was made for, until `stop` resolves or the
/// session ends, and then stops the shell.
///
/// When `stop` resolves, documents that are still being written are settled first, so that no
/// page is left holding an unfinished one. Every page is sent the last of the screen and of
/// the captions before its connection closes.
///
/// A session that fails, or reaches the longest it may last, does not take the screen down with
/// it. The runtime reports it as [`Trouble::SessionEnded`], and the shell keeps serving the last
/// screen, without the input and under the standing message that tells the person, until `stop`
/// resolves. Why it ended is then returned.
pub async fn serve(
    runtime: Runtime,
    shell: Shell,
    stop: impl Future<Output = ()>,
) -> Result<(), RuntimeError> {
    tokio::pin!(stop);
    let ended = runtime.run_until(&mut stop).await;
    if ended.is_err() {
        stop.await;
    }
    shell.shutdown().await;
    ended
}

/// An error with everything that led to it, on one line.
pub(crate) fn with_causes(error: &dyn Error) -> String {
    let mut line = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        line.push_str(": ");
        line.push_str(&cause.to_string());
        source = cause.source();
    }
    line
}
