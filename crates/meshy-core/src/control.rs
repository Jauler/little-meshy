//! What the command line tool and the daemon say to each other: one JSON value per
//! line, a request and then its response.

use serde::{Deserialize, Serialize};

use crate::status::Status;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Request {
    Status,
    /// Read the files again and apply them
    Reload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Response {
    Status(Status),
    /// The files were accepted. Lists what couldn't be applied yet.
    Reloaded(Vec<String>),
    /// The request was refused and nothing changed
    Error(String),
}
