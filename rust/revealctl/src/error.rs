use std::fmt;

/// All errors of the library. The kind tells the CLI which exit code to use.
#[derive(Debug, Clone)]
pub enum Error {
    /// cable / USB problems
    Jtag(String),
    /// the tool's JTAG traffic differs from the recorded Diamond session
    ReplayMismatch(String),
    /// the core answered something unexpected
    Protocol(String),
    /// bad user input (values, options, files)
    Value(String),
    /// trigger expression syntax
    Expr(String),
    Io(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Jtag(s) | Error::ReplayMismatch(s) | Error::Protocol(s) | Error::Value(s) | Error::Expr(s)
            | Error::Io(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn value_err<T>(s: impl Into<String>) -> Result<T> {
    Err(Error::Value(s.into()))
}
