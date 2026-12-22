use std::{ffi::OsString, path::PathBuf};

pub const USAGE: &str = "usage: tabula-compositor [--layout <file>] [--control-socket <path>] [-- <command> [<args>...]]";

/// How the compositor was asked to start.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// A JSON file holding the layout to arrange windows by until a controller sends another.
    pub layout: Option<PathBuf>,
    /// Where to listen for the controller instead of next to the Wayland socket.
    pub control_socket: Option<PathBuf>,
    /// The client to start once the compositor's socket is listening.
    pub command: Option<ClientCommand>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ClientCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum UsageError {
    #[error("unexpected argument `{}`", .0.display())]
    UnexpectedArgument(OsString),
    #[error("`{0}` needs a value")]
    MissingValue(&'static str),
    #[error("`{0}` was given more than once")]
    Repeated(&'static str),
}

/// Parses the arguments after the program name: options, then optionally `--` and a command.
pub fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Options, UsageError> {
    let mut options = Options::default();

    while let Some(arg) = args.next() {
        let (flag, slot) = if arg == "--layout" {
            ("--layout", &mut options.layout)
        } else if arg == "--control-socket" {
            ("--control-socket", &mut options.control_socket)
        } else if arg == "--" {
            options.command = args.next().map(|program| ClientCommand {
                program,
                args: args.collect(),
            });
            break;
        } else {
            return Err(UsageError::UnexpectedArgument(arg));
        };

        if slot.is_some() {
            return Err(UsageError::Repeated(flag));
        }
        let value = args.next().ok_or(UsageError::MissingValue(flag))?;
        *slot = Some(PathBuf::from(value));
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<Options, UsageError> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn no_arguments_means_no_layout_and_no_client() {
        assert_eq!(parse_strs(&[]), Ok(Options::default()));
        assert_eq!(parse_strs(&["--"]), Ok(Options::default()));
    }

    #[test]
    fn everything_after_the_separator_is_the_command() {
        assert_eq!(
            parse_strs(&["--", "foot", "--layout", "--"]),
            Ok(Options {
                command: Some(ClientCommand {
                    program: "foot".into(),
                    args: vec!["--layout".into(), "--".into()],
                }),
                ..Options::default()
            })
        );
    }

    #[test]
    fn options_come_before_the_separator_in_any_order() {
        let expected = || Options {
            layout: Some("layout.json".into()),
            control_socket: Some("/run/control.sock".into()),
            command: Some(ClientCommand {
                program: "foot".into(),
                args: Vec::new(),
            }),
        };

        assert_eq!(
            parse_strs(&[
                "--layout",
                "layout.json",
                "--control-socket",
                "/run/control.sock",
                "--",
                "foot"
            ]),
            Ok(expected())
        );
        assert_eq!(
            parse_strs(&[
                "--control-socket",
                "/run/control.sock",
                "--layout",
                "layout.json",
                "--",
                "foot"
            ]),
            Ok(expected())
        );
    }

    #[test]
    fn malformed_options_are_rejected() {
        assert_eq!(
            parse_strs(&["foot"]),
            Err(UsageError::UnexpectedArgument("foot".into()))
        );
        assert_eq!(
            parse_strs(&["--layout"]),
            Err(UsageError::MissingValue("--layout"))
        );
        assert_eq!(
            parse_strs(&["--control-socket"]),
            Err(UsageError::MissingValue("--control-socket"))
        );
        assert_eq!(
            parse_strs(&["--layout", "a.json", "--layout", "b.json"]),
            Err(UsageError::Repeated("--layout"))
        );
    }
}
