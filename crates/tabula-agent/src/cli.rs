use std::ffi::OsString;
use std::net::{AddrParseError, Ipv4Addr, SocketAddr};

pub const USAGE: &str =
    "usage: tabula [--listen <address:port>] [--front-model <id>] [--writer-model <id>]";

/// The fastest current Claude model that handles tool calls well. The front model's replies
/// are a sentence or two and a tool call, and what matters is how soon they start.
pub const DEFAULT_FRONT_MODEL: &str = "claude-haiku-5-5";

/// Writes good HTML and starts writing soon, which is what a document that appears on screen
/// as it is written needs.
pub const DEFAULT_WRITER_MODEL: &str = "claude-sonnet-5-6";

/// How the binary was asked to start.
#[derive(Debug, PartialEq, Eq)]
pub struct Options {
    /// Where the shell listens. Port 0 takes a free one.
    pub listen: SocketAddr,
    pub front_model: String,
    pub writer_model: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Invocation {
    Run(Options),
    Help,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum UsageError {
    #[error("unexpected argument `{}`", .0.display())]
    UnexpectedArgument(OsString),
    #[error("`{0}` needs a value")]
    MissingValue(&'static str),
    #[error("`{0}` was given more than once")]
    Repeated(&'static str),
    #[error("the value of `{0}` is not valid Unicode")]
    NotUnicode(&'static str),
    #[error("`--listen` takes an address and a port, such as 127.0.0.1:0, not `{value}`")]
    Address {
        value: String,
        #[source]
        source: AddrParseError,
    },
}

/// Parses the arguments after the program name. A request for help anywhere among them wins
/// over everything else, mistakes included.
pub fn parse(args: impl Iterator<Item = OsString>) -> Result<Invocation, UsageError> {
    let args: Vec<OsString> = args.collect();
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        return Ok(Invocation::Help);
    }
    let mut args = args.into_iter();
    let mut listen = None;
    let mut front_model = None;
    let mut writer_model = None;

    while let Some(arg) = args.next() {
        let (flag, slot) = if arg == "--listen" {
            ("--listen", &mut listen)
        } else if arg == "--front-model" {
            ("--front-model", &mut front_model)
        } else if arg == "--writer-model" {
            ("--writer-model", &mut writer_model)
        } else {
            return Err(UsageError::UnexpectedArgument(arg));
        };

        if slot.is_some() {
            return Err(UsageError::Repeated(flag));
        }
        let value = args
            .next()
            .filter(|value| !value.is_empty())
            .ok_or(UsageError::MissingValue(flag))?;
        *slot = Some(
            value
                .into_string()
                .map_err(|_| UsageError::NotUnicode(flag))?,
        );
    }

    let listen = match listen {
        Some(value) => value
            .parse()
            .map_err(|source| UsageError::Address { value, source })?,
        None => SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
    };
    Ok(Invocation::Run(Options {
        listen,
        front_model: front_model.unwrap_or_else(|| DEFAULT_FRONT_MODEL.to_owned()),
        writer_model: writer_model.unwrap_or_else(|| DEFAULT_WRITER_MODEL.to_owned()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<Invocation, UsageError> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn no_arguments_means_a_free_loopback_port_and_the_default_models() {
        assert_eq!(
            parse_strs(&[]),
            Ok(Invocation::Run(Options {
                listen: "127.0.0.1:0".parse().unwrap(),
                front_model: "claude-haiku-5-5".to_owned(),
                writer_model: "claude-sonnet-5-6".to_owned(),
            }))
        );
    }

    #[test]
    fn every_option_can_be_set_in_any_order() {
        assert_eq!(
            parse_strs(&[
                "--writer-model",
                "claude-opus-5-6",
                "--listen",
                "[::1]:4010",
                "--front-model",
                "claude-sonnet-5-6",
            ]),
            Ok(Invocation::Run(Options {
                listen: "[::1]:4010".parse().unwrap(),
                front_model: "claude-sonnet-5-6".to_owned(),
                writer_model: "claude-opus-5-6".to_owned(),
            }))
        );
    }

    #[test]
    fn help_wins_over_whatever_else_was_given() {
        assert_eq!(parse_strs(&["--help"]), Ok(Invocation::Help));
        assert_eq!(
            parse_strs(&["--listen", "127.0.0.1:0", "-h"]),
            Ok(Invocation::Help)
        );
        assert_eq!(parse_strs(&["--bogus", "--help"]), Ok(Invocation::Help));
        assert_eq!(parse_strs(&["--listen", "--help"]), Ok(Invocation::Help));
        assert_eq!(
            parse_strs(&["--front-model", "a", "--front-model", "b", "-h"]),
            Ok(Invocation::Help)
        );
    }

    #[test]
    fn malformed_options_are_rejected() {
        assert_eq!(
            parse_strs(&["4010"]),
            Err(UsageError::UnexpectedArgument("4010".into()))
        );
        assert_eq!(
            parse_strs(&["--listen"]),
            Err(UsageError::MissingValue("--listen"))
        );
        assert_eq!(
            parse_strs(&["--front-model", ""]),
            Err(UsageError::MissingValue("--front-model"))
        );
        assert_eq!(
            parse_strs(&["--writer-model", "a", "--writer-model", "b"]),
            Err(UsageError::Repeated("--writer-model"))
        );
        assert!(matches!(
            parse_strs(&["--listen", "localhost"]),
            Err(UsageError::Address { value, .. }) if value == "localhost"
        ));
    }
}
