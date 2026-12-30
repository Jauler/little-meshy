//! Platform-independent logic of little-meshy.
//!
//! [`member`] gets the network from the hub. [`engine`] keeps it as it was requested. It talks
//! to libtelio through [`transport::Transport`] and to the operating system through [`os::Os`].
//! [`manager`] runs the services that the hub wants on this device.
//! See `doc/architecture.md`.

pub mod config;
pub mod control;
pub mod engine;
pub mod hub;
pub mod keys;
pub mod manager;
pub mod member;
pub mod os;
pub mod reports;
pub mod services;
pub mod settings;
pub mod status;
pub mod traffic;
pub mod transport;

/// Any error from the layers around core. Core only reports them, so it doesn't need
/// to tell them apart.
pub type Cause = Box<dyn std::error::Error + Send + Sync>;
