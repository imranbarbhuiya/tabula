use std::process::ExitCode;

#[cfg(target_os = "linux")]
mod cli;
#[cfg(target_os = "linux")]
mod compositor;

#[cfg(target_os = "linux")]
fn main() -> ExitCode {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("warn,tabula_compositor=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let command = match cli::parse(std::env::args_os().skip(1)) {
        Ok(command) => command,
        Err(err) => {
            eprintln!("tabula-compositor: {err}");
            eprintln!("usage: tabula-compositor [-- <command> [<args>...]]");
            return ExitCode::from(2);
        }
    };

    match compositor::run(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!("{}", with_causes(&err));
            ExitCode::FAILURE
        }
    }
}

#[cfg(target_os = "linux")]
fn with_causes(err: &dyn std::error::Error) -> String {
    let mut message = err.to_string();
    let mut cause = err.source();
    while let Some(err) = cause {
        message.push_str(": ");
        message.push_str(&err.to_string());
        cause = err.source();
    }
    message
}

#[cfg(not(target_os = "linux"))]
fn main() -> ExitCode {
    eprintln!("tabula-compositor only runs on Linux");
    ExitCode::FAILURE
}
