//! Sending and receiving files. Android only lets the app itself store what arrives, so
//! [`Downloads`] is in Kotlin.

use std::fs::File;
use std::io;
use std::net::SocketAddr;
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use meshy_client::Session;
use meshy_core::services::{Config, ServiceOption};
use meshy_core::Cause;
use meshy_services::files::{address, Folder, Progress, Sender, Storage, NAME};
use tokio::runtime::Handle;
use tokio::sync::{watch, Mutex};
use tokio::time::{sleep, timeout};
use tracing::debug;

use crate::MeshError;

/// How often the app hears about the progress, and can stop
const UPDATE: Duration = Duration::from_millis(500);
/// How long to tell the other device that we stop
const GOODBYE: Duration = Duration::from_secs(5);

/// The phone's folder for downloads. An unfinished file is known by its id.
#[uniffi::export(with_foreign)]
pub trait Downloads: Send + Sync {
    /// Removes unfinished files from before the start
    fn clean(&self) -> Result<(), MeshError>;
    /// In bytes
    fn free(&self) -> Result<u64, MeshError>;
    /// Hands over a file descriptor for reading and writing
    fn create(&self, id: String, name: String) -> Result<i32, MeshError>;
    /// Makes it visible, and returns its name, which can be a bit different
    fn keep(&self, id: String) -> Result<String, MeshError>;
    fn remove(&self, id: String) -> Result<(), MeshError>;
    /// These have arrived
    fn tell(&self, from: String, names: Vec<String>) -> Result<(), MeshError>;
    /// The phone must not sleep in the middle of a file
    fn stay_awake(&self, on: bool) -> Result<(), MeshError>;
}

/// There is nothing to choose
pub struct PhoneStorage(pub Arc<dyn Downloads>);

impl Storage for PhoneStorage {
    fn options(&self) -> Vec<ServiceOption> {
        vec![]
    }

    fn open(&self, _: &Config) -> Result<Arc<dyn Folder>, Cause> {
        Ok(Arc::new(PhoneFolder(self.0.clone())))
    }
}

struct PhoneFolder(Arc<dyn Downloads>);

impl Folder for PhoneFolder {
    fn clean(&self) -> io::Result<()> {
        self.0.clean().map_err(io::Error::other)
    }

    fn free(&self) -> io::Result<u64> {
        self.0.free().map_err(io::Error::other)
    }

    fn create(&self, id: &str, name: &str) -> io::Result<File> {
        let file = self.0.create(id.into(), name.into());
        Ok(take(file.map_err(io::Error::other)?))
    }

    fn keep(&self, id: &str, _: &str) -> io::Result<String> {
        self.0.keep(id.into()).map_err(io::Error::other)
    }

    fn remove(&self, id: &str) -> io::Result<()> {
        self.0.remove(id.into()).map_err(io::Error::other)
    }

    fn tell(&self, from: &str, names: &[String]) {
        if let Err(error) = self.0.tell(from.into(), names.to_vec()) {
            debug!(%error, "can't show a notification");
        }
    }

    fn stay_awake(&self, on: bool) {
        if let Err(error) = self.0.stay_awake(on) {
            debug!(%error, on, "can't change whether the phone may sleep");
        }
    }
}

fn take(descriptor: i32) -> File {
    // SAFETY: the app detached the descriptor, so nothing else uses or closes it
    unsafe { OwnedFd::from_raw_fd(descriptor) }.into()
}

/// A device that takes files
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Receiving {
    pub name: String,
    /// As far as this phone knows
    pub offline: bool,
}

/// Follows one file on its way
#[uniffi::export(with_foreign)]
pub trait Sending: Send + Sync {
    /// Called twice a second. `problem` is why it waits. Sending stops if this returns false.
    fn update(&self, sent: u64, problem: Option<String>) -> Result<bool, MeshError>;
}

type Find = Box<dyn FnMut() -> Result<SocketAddr, Cause> + Send>;

/// Sends files to one device, one after the other. Close it at the end, which is when the
/// other device tells about them.
#[derive(uniffi::Object)]
pub struct FileSender {
    runtime: Handle,
    sender: Arc<Mutex<Sender<Find>>>,
}

impl FileSender {
    pub fn new(runtime: Handle, session: Arc<Session>, device: String) -> Self {
        let mut is_first = true;
        let find = move || {
            // It may have moved, which only the hub knows. The answer helps the try after this.
            if !std::mem::take(&mut is_first) {
                session.refresh();
            }
            let providers = session.services().find(&NAME);
            let provider = providers.iter().find(|p| p.member.name == device);
            address(provider.ok_or_else(|| format!("{device} doesn't take files any more"))?)
        };
        Self {
            runtime,
            sender: Arc::new(Mutex::new(Sender::new(Box::new(find)))),
        }
    }
}

#[uniffi::export]
impl FileSender {
    /// Blocks until the file is safe on the other device. It takes over the descriptor.
    pub fn send(&self, name: String, file: i32, view: Arc<dyn Sending>) -> Result<(), MeshError> {
        let file = take(file);
        let sender = self.sender.clone();
        let (tell, told) = mpsc::channel();
        self.runtime.spawn(async move {
            let mut sender = sender.lock().await;
            let file = tokio::fs::File::from_std(file);
            let progress = sender.progress();
            let result = tokio::select! {
                result = sender.send(&name, &file) => result,
                () = follow(view, progress) => Err("stopped".into()),
            };
            if result.is_err() {
                // Does nothing if the other device doesn't know about the file
                let _ = timeout(GOODBYE, sender.cancel()).await;
            }
            // The app may have stopped waiting
            let _ = tell.send(result);
        });
        match told.recv() {
            Ok(result) => result.map_err(MeshError::new),
            Err(_) => Err(MeshError::new("little-meshy was turned off")),
        }
    }
}

/// Ends when the person wants to stop
async fn follow(view: Arc<dyn Sending>, progress: watch::Receiver<Progress>) {
    loop {
        let Progress { sent, problem } = progress.borrow().clone();
        match view.update(sent, problem) {
            Ok(true) => sleep(UPDATE).await,
            stopped => return debug!(?stopped, "the app wants to stop"),
        }
    }
}
