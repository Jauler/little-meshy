//! What devices can do for each other. How to write one is in `doc/services.md`.

pub mod clipboard;
mod echo;
pub mod files;
pub mod logs;

use std::net::SocketAddr;

use meshy_core::manager::Context;
use tokio::net::TcpListener;
use tracing::debug;

pub use clipboard::Clipboard;
pub use echo::Echo;
pub use files::Files;
pub use logs::Logs;

/// On the same port as before if possible
async fn listen(context: &Context) -> std::io::Result<TcpListener> {
    let at = |port| TcpListener::bind(SocketAddr::from((context.address(), port)));
    let last = context.last_contact().and_then(|c| c["port"].as_u64());
    if let Some(port) = last.and_then(|p| u16::try_from(p).ok()) {
        match at(port).await {
            Ok(listener) => return Ok(listener),
            Err(error) => debug!(port, %error, "can't use the port from before, taking another"),
        }
    }
    at(0).await
}

#[cfg(test)]
mod tests {
    use meshy_core::manager::Service;
    use meshy_core::services::{Config, Offers};
    use serde::de::DeserializeOwned;
    use serde_json::Value;

    /// Nobody else notices a mistake in these before someone turns the service on
    pub fn defaults_work<C: DeserializeOwned>(service: &impl Service) -> C {
        let offer = service.describe();
        Offers::new(vec![offer.clone()]).check().unwrap();
        let config = offer.complete(&Config::new());
        serde_json::from_value(Value::Object(config)).unwrap()
    }
}
