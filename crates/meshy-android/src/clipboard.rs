//! The phone's clipboard, for the service "clipboard". See `doc/clipboard.md`.
//!
//! Android lets an app without a visible window set it, but not read it. So copies arrive by
//! themselves, but are only sent when somebody taps something.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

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
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Phone {
    pub fn new(platform: Arc<dyn Platform>) -> Self {
        Self(Arc::new(Inner {
            platform,
            desk: Mutex::default(),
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
            let receives = desk.receives();
            debug!(?copied, receives, "a copy from another device");
            if receives {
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
