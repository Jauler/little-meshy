//! What the command line tool and the daemon say to each other: one JSON value per
//! line, a request and then its response.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::config::Node;
use crate::status::Status;

/// The text form of an invite, kept out of logs
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Token(pub String);

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(hidden)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Request {
    Status,
    /// Become a member of the hub that made this invite
    Join(Token),
    /// `force` also leaves if the hub can't be told
    Leave {
        force: bool,
    },
    /// Ask the hub now instead of waiting for the next time
    Refresh,
    /// Send the logs of the last hours to the device that collects them, with what the person
    /// who asks for it saw
    Report(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Response {
    Status(Box<Status>),
    /// How others see this device
    Joined(Node),
    Reported(Reported),
    Done,
    /// The request was refused and nothing changed
    Error(String),
}

/// What became of a report
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reported {
    /// To the device with this name
    Sent(String),
    /// It's saved and will be sent later, for this reason
    Waiting(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invites_stay_out_of_logs() {
        let join = Request::Join(Token("secret".into()));
        assert_eq!(format!("{join:?}"), "Join((hidden))");
        assert_eq!(
            serde_json::to_string(&join).unwrap(),
            r#"{"join":"secret"}"#
        );
    }
}
