//! Starts Tabula in text mode: the shell page, and the agent runtime behind it with Claude in
//! both roles.
//!
//! ```sh
//! ANTHROPIC_API_KEY=... cargo run -p tabula-agent
//! ANTHROPIC_API_KEY=... cargo run -p tabula-agent -- --listen 127.0.0.1:4010
//! ```
//!
//! Open the printed URL in a browser and type a request.

mod cli;

use std::error::Error;
use std::process::ExitCode;

use tabula_agent::{Runtime, TextProvider, Writer, session_config};
use tabula_live::Provider;
use tabula_model::claude::{Effort, PromptCache};
use tabula_model::{ClaudeModel, ModelError};
use tabula_shell::{Shell, ShellConfig};

use crate::cli::{Invocation, Options};

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let options = match cli::parse(std::env::args_os().skip(1)) {
        Ok(Invocation::Run(options)) => options,
        Ok(Invocation::Help) => {
            println!("{}", cli::USAGE);
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("tabula: {error}");
            eprintln!("{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };

    match run(options).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("tabula: {error}");
            let mut source = error.source();
            while let Some(cause) = source {
                eprintln!("  caused by: {cause}");
                source = cause.source();
            }
            ExitCode::FAILURE
        }
    }
}

async fn run(options: Options) -> Result<(), Box<dyn Error>> {
    let claude = ClaudeModel::from_env().map_err(|error| match error {
        ModelError::Config(reason) => format!(
            "{reason}. Tabula talks to Claude with the API key in ANTHROPIC_API_KEY, and reads \
             it from nowhere else."
        )
        .into(),
        other => Box::<dyn Error>::from(other),
    })?;
    // Both roles want their first words soon more than they want depth, which is what low
    // effort is for. The front model's history grows by appending, so all of it is cached. A
    // writer's request is sent once, so only the instructions it shares with the next are.
    let front = claude
        .clone()
        .with_model(options.front_model)
        .with_effort(Effort::Low)
        .with_prompt_cache(PromptCache::Conversation);
    let writer = claude
        .with_model(options.writer_model)
        .with_effort(Effort::Low)
        .with_prompt_cache(PromptCache::Prefix);

    let mut shell = Shell::bind(options.listen, ShellConfig { text_mode: true }).await?;
    let lines = shell.lines.take().ok_or("the shell is in text mode")?;
    let session = TextProvider::new(front).connect(session_config()).await?;
    let runtime = Runtime::new(session, shell.handle.clone(), lines, Writer::new(writer));
    println!(
        "Tabula is listening. Open {} in a browser and type to talk. Ctrl-C stops it.",
        shell.url()
    );

    let ended = tokio::select! {
        ended = runtime.run() => ended.map_err(Box::<dyn Error>::from),
        interrupted = tokio::signal::ctrl_c() => interrupted.map_err(Box::<dyn Error>::from),
    };
    shell.shutdown().await;
    ended
}
