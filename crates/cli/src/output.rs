//! Everything the process prints. Results go to stdout, the rest to stderr.

use frameport_core::{Error, ExitCode, Result};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;
use std::io::{self, ErrorKind, Write};

/// A finished command: the same result for programs and for people.
#[derive(Debug)]
pub struct Reply {
    pub value: Value,
    pub text: String,
    pub exit: ExitCode,
}

impl Reply {
    pub fn new(value: &impl Serialize, text: impl Into<String>) -> Result<Self> {
        let value = serde_json::to_value(value)
            .map_err(|e| Error::internal(format!("The result could not be encoded: {e}")))?;
        Ok(Self { value, text: text.into(), exit: ExitCode::Success })
    }

    pub fn exit(mut self, exit: ExitCode) -> Self {
        self.exit = exit;
        self
    }
}

/// What `--json` prints on stdout when a command fails.
#[derive(Debug, Serialize, JsonSchema)]
pub struct Failure {
    pub error: Error,
}

/// Removes control characters, which could come from another device's names or
/// logs and change what the terminal shows.
fn printable(text: &str) -> String {
    text.chars().filter(|c| !c.is_control() || matches!(c, '\n' | '\t')).collect()
}

/// Writes one line and flushes it.
pub fn line(text: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{}", text.trim_end())?;
    out.flush()
}

pub fn text_line(text: &str) -> io::Result<()> {
    line(&printable(text))
}

pub fn json_line(value: &impl Serialize) -> io::Result<()> {
    line(&serde_json::to_string(value)?)
}

/// Unlike `eprintln!`, survives a closed stderr.
pub fn note(text: &str) {
    let _ = writeln!(io::stderr(), "{}", printable(text));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text,
    /// One value on stdout, also for errors.
    Json,
    /// A stream on stdout. An error is one JSON line on stderr, so stdout
    /// carries nothing but events.
    JsonLines,
}

/// The command itself is done, so a reader that went away changes nothing.
pub fn finish(reply: &Reply, format: Format) -> ExitCode {
    let printed = match format {
        Format::Text => text_line(&reply.text),
        Format::Json | Format::JsonLines => json_line(&reply.value),
    };
    match printed {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => {
            note(&format!("error: the result could not be printed: {}", e.kind()));
            ExitCode::Internal
        }
        _ => reply.exit,
    }
}

pub fn fail(error: Error, format: Format) -> ExitCode {
    let exit = error.exit_code();
    let text = format!("error: {}", describe(&error));
    let failure = Failure { error };
    // Nothing is left to try if the output is gone too.
    match format {
        Format::Text => note(&text),
        Format::Json => {
            note(&text);
            let _ = json_line(&failure);
        }
        Format::JsonLines => note(&serde_json::to_string(&failure).unwrap_or(text)),
    }
    exit
}

pub fn describe(error: &Error) -> String {
    let code = serde_json::to_value(error.code).unwrap_or_default();
    let mut text = format!("{} ({})", error.message.trim_end(), code.as_str().unwrap_or_default());
    if let (Some(required), Some(available)) = (&error.required, &error.available) {
        text.push_str(&format!("\n  required: {required}, available: {available}"));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_escapes_are_removed() {
        assert_eq!(printable("a\u{1b}[2Jb\r\n\tc\u{9b}"), "a[2Jb\n\tc");
    }
}
