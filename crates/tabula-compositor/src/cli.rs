use std::ffi::OsString;

/// The client to start once the compositor's socket is listening.
#[derive(Debug, PartialEq, Eq)]
pub struct ClientCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("unexpected argument `{}`", .0.display())]
pub struct UnexpectedArgument(OsString);

/// Parses the arguments after the program name: nothing, or `--` followed by a command.
pub fn parse(
    mut args: impl Iterator<Item = OsString>,
) -> Result<Option<ClientCommand>, UnexpectedArgument> {
    match args.next() {
        None => Ok(None),
        Some(separator) if separator == "--" => Ok(args.next().map(|program| ClientCommand {
            program,
            args: args.collect(),
        })),
        Some(other) => Err(UnexpectedArgument(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Result<Option<ClientCommand>, UnexpectedArgument> {
        parse(args.iter().map(OsString::from))
    }

    #[test]
    fn no_arguments_means_no_client() {
        assert_eq!(parse_strs(&[]), Ok(None));
        assert_eq!(parse_strs(&["--"]), Ok(None));
    }

    #[test]
    fn everything_after_the_separator_is_the_command() {
        assert_eq!(
            parse_strs(&["--", "foot", "--title", "--"]),
            Ok(Some(ClientCommand {
                program: "foot".into(),
                args: vec!["--title".into(), "--".into()],
            }))
        );
    }

    #[test]
    fn arguments_before_the_separator_are_rejected() {
        assert_eq!(
            parse_strs(&["foot"]),
            Err(UnexpectedArgument("foot".into()))
        );
    }
}
