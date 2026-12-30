//! The phone's clipboard, for the service "clipboard". See `doc/clipboard.md`.
//!
//! Android lets an app without a visible window set it, but not read it. So copies arrive by
//! themselves, but are only sent when somebody taps something.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use futures::future::{BoxFuture, FutureExt};
use meshy_core::services::{Config, ServiceOption};
use meshy_core::Cause;
use meshy_services::clipboard::{Copied, Delivery, Desk, Place};
use tracing::debug;

use crate::Platform;

const OFF: &str = "the clipboard isn't shared on this device. Turn that on on the hub's page.";

/// Cheap to clone
#[derive(Clone)]
pub struct Phone(Arc<Inner>);

struct Inner {
    platform: Arc<dyn Platform>,
    /// While the service runs
    desk: Mutex<Option<Desk>>,
    /// When the phone was put away, or connected
    left: Mutex<SystemTime>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether it should replace what is on the clipboard. The app can't see when something is copied
/// on the phone itself. But that only happens while it's in use, so anything that was copied
/// elsewhere since then is newer.
fn is_news(copied: SystemTime, left: SystemTime) -> bool {
    copied > left
}

impl Phone {
    pub fn new(platform: Arc<dyn Platform>) -> Self {
        Self(Arc::new(Inner {
            platform,
            desk: Mutex::default(),
            left: Mutex::new(SystemTime::now()),
        }))
    }

    fn desk(&self) -> Result<Desk, Cause> {
        Ok(lock(&self.0.desk).clone().ok_or(OFF)?)
    }

    pub async fn share(&self, text: String) -> Result<Vec<Delivery>, Cause> {
        self.desk()?.share(text).await
    }

    pub async fn newest(&self) -> Result<Option<Copied>, Cause> {
        self.desk()?.ask().await
    }

    pub fn put_away(&self) {
        *lock(&self.0.left) = SystemTime::now();
    }

    /// Gets what the phone missed while it slept, as Android blocks its network then
    pub async fn catch_up(&self) {
        let desk = lock(&self.0.desk).clone();
        let Some(desk) = desk.filter(Desk::receives) else {
            return debug!("not asking for copies, as this device doesn't want them by itself");
        };
        if let Err(error) = desk.ask().await {
            debug!(%error, "can't ask for copies");
        }
    }

    /// Runs until it's dropped with the service
    async fn show(self, desk: Desk) -> Cause {
        /// Without the service nothing can be shared
        struct Clear(Phone);
        impl Drop for Clear {
            fn drop(&mut self) {
                *lock(&self.0 .0.desk) = None;
            }
        }
        let _clear = Clear(self.clone());
        let mut newest = desk.newest();
        loop {
            if newest.changed().await.is_err() {
                return "the service has ended".into();
            }
            let copied = newest.borrow_and_update().clone();
            let Some(copied) = copied.filter(|c| c.from.key != desk.own().key) else {
                continue;
            };
            let is_news = is_news(copied.at, *lock(&self.0.left));
            let receives = desk.receives();
            debug!(?copied, is_news, receives, "a copy from another device");
            if is_news && receives {
                self.0.platform.show_copied(copied.text.to_string());
            }
        }
    }
}

impl Place for Phone {
    fn is_phone(&self) -> bool {
        true
    }

    fn options(&self) -> Vec<ServiceOption> {
        vec![]
    }

    fn open(&self, _: &Config, desk: Desk) -> Result<BoxFuture<'static, Cause>, Cause> {
        *lock(&self.0.desk) = Some(desk.clone());
        Ok(self.clone().show(desk).boxed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn only_what_was_copied_since_the_phone_was_put_away_replaces_its_clipboard() {
        let left = SystemTime::now();
        assert!(is_news(left + Duration::from_secs(5), left));
        assert!(!is_news(left - Duration::from_secs(5), left));
    }
}
