use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

/// What went wrong, worded for the person using the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// GitHub has answered enough questions for now. With a key, it answers many more.
    RateLimited {
        minutes: Option<u64>,
    },
    /// The connection itself failed, so trying more requests is pointless.
    Offline(String),
    DiskFull,
    Cancelled,
    Other(String),
}

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Error::Other(message.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::RateLimited { minutes } => {
                f.write_str("GitHub's limit for requests is used up for now. ")?;
                match minutes {
                    Some(1) => f.write_str("Try again in 1 minute."),
                    Some(n) => write!(f, "Try again in {n} minutes."),
                    None => f.write_str("Try again later."),
                }
            }
            Error::Offline(why) => write!(f, "Can't reach GitHub ({why}). Check your internet connection."),
            Error::DiskFull => f.write_str("The disk is full."),
            Error::Cancelled => f.write_str("Cancelled."),
            Error::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}
