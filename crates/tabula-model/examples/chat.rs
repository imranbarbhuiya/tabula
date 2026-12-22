//! Sends one prompt to Claude and prints the reply as it streams.
//!
//! ```sh
//! ANTHROPIC_API_KEY=... cargo run -p tabula-model --example chat -- "Say hello"
//! ```

use std::error::Error;
use std::io::{Write, stdout};
use std::process::ExitCode;

use tabula_model::claude::PromptCache;
use tabula_model::{ClaudeModel, Message, Model, Request, StreamItem};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match chat().await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error}");
            let mut source = error.source();
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

async fn chat() -> Result<ExitCode, Box<dyn Error>> {
    let prompt = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if prompt.is_empty() {
        eprintln!("usage: chat <prompt>");
        return Ok(ExitCode::from(2));
    }

    let model = ClaudeModel::from_env()?.with_prompt_cache(PromptCache::Prefix);
    let request = Request {
        system: String::new(),
        messages: vec![Message::user(prompt)],
        tools: Vec::new(),
        max_output_tokens: 16_000,
    };

    let mut stream = model.stream(request).await?;
    while let Some(item) = stream.next_item().await {
        match item? {
            StreamItem::TextDelta(text) => {
                print!("{text}");
                stdout().flush()?;
            }
            StreamItem::Finish { stop_reason, usage } => {
                println!();
                eprintln!(
                    "{stop_reason:?}: {} tokens in ({} read from cache), {} tokens out",
                    usage.input_tokens, usage.cache_read_tokens, usage.output_tokens
                );
            }
            StreamItem::ToolCall(_) | StreamItem::Opaque(_) => {}
        }
    }
    Ok(ExitCode::SUCCESS)
}
