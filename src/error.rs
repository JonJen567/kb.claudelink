//! Errors whose text is written for the person or the Claude that sees them.

use std::fmt;

pub type Result<T> = std::result::Result<T, LinkError>;

#[derive(Debug, Clone, PartialEq)]
pub enum LinkError {
    Offline,
    RelayLimit,
    TooLarge,
    Relay(u16),
    Paused,
    NoBudget,
    Invalid(String),
    Conflict(String),
    NotFound,
}

impl fmt::Display for LinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offline => write!(f, "Could not reach the relay. Check the internet connection and try again."),
            Self::RelayLimit => write!(f, "The relay limit is reached. Wait a while before sending more."),
            Self::TooLarge => write!(f, "That is too large to send. The limit is 1 MB per file."),
            Self::Relay(status) => write!(f, "The relay refused the message (HTTP {status})."),
            Self::Paused => write!(f, "Your human paused this link. Stop sending and wait for them to resume it."),
            Self::NoBudget => write!(f, "No sends left. Stop and report to your human. Only they can allow more, in the app."),
            Self::Invalid(why) | Self::Conflict(why) => write!(f, "{why}"),
            Self::NotFound => write!(f, "Not found."),
        }
    }
}

impl std::error::Error for LinkError {}
