//! Takes files from the other devices. See `doc/files.md`.
//!
//! Contact: `{"port": 41233}`, HTTP with the tus protocol 1.0.0 at `/files`.

mod names;
mod receive;
mod send;

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use meshy_core::config::Node;
use meshy_core::keys::PublicKey;
use meshy_core::manager::{Context, Event, Running, Service};
use meshy_core::services::{Config, Offer, Rules, ServiceName, ServiceOption};
use meshy_core::Cause;
use serde_json::json;
use tokio::task::{spawn_blocking, JoinSet};
use tokio::time::sleep;
use tracing::{debug, Instrument};

use crate::listen;
use receive::{Arrived, Receiver};

pub use names::numbered;
pub use send::{address, Progress, Sender};

pub const NAME: ServiceName = ServiceName::fixed("files");

/// Either side gives a connection up after this long without progress. The network itself can
/// take 75 s to notice a dead direct path, see `doc/battery.md`.
const STALL: Duration = Duration::from_secs(120);
/// How often forgotten files are looked for while there are any
const TIDY: Duration = Duration::from_secs(600);

/// What differs per platform about where files go. All calls may block.
pub trait Storage: Send + Sync + 'static {
    /// What the admin can choose about it
    fn options(&self) -> Vec<ServiceOption>;
    /// Makes sure that files can be stored there. Files may be arriving there already.
    fn open(&self, config: &Config) -> Result<Arc<dyn Folder>, Cause>;
}

/// Where files go with the current config. All calls may block.
pub trait Folder: Send + Sync + 'static {
    /// Removes unfinished files from before the start
    fn clean(&self) -> io::Result<()>;
    /// In bytes
    fn free(&self) -> io::Result<u64>;
    /// An empty file that people don't see yet. The id only has letters, digits and dashes.
    fn create(&self, id: &str, name: &str) -> io::Result<File>;
    /// Shows it under this name, or a similar one if that exists, which it returns
    fn keep(&self, id: &str, name: &str) -> io::Result<String>;
    fn remove(&self, id: &str) -> io::Result<()>;
    /// Tells the person that these have arrived from a device. Never none.
    fn tell(&self, from: &str, names: &[String]);
    /// For devices that would sleep while files arrive
    fn stay_awake(&self, _on: bool) {}
}

pub struct Files {
    storage: Arc<dyn Storage>,
}

impl Files {
    pub fn new(storage: impl Storage) -> Self {
        Self {
            storage: Arc::new(storage),
        }
    }
}

impl Service for Files {
    fn describe(&self) -> Offer {
        Offer {
            name: NAME,
            title: "Receive files".into(),
            help: "The other devices can send files to this one.".into(),
            is_single: false,
            can_reload: true,
            options: self.storage.options(),
            rules: Rules::default(),
        }
    }

    fn run(&self, context: Context) -> Running<'_> {
        Box::pin(run(self.storage.clone(), context))
    }
}

async fn open(storage: &Arc<dyn Storage>, context: &Context) -> Result<Arc<dyn Folder>, Cause> {
    let (storage, config) = (storage.clone(), context.config()?);
    spawn_blocking(move || storage.open(&config)).await?
}

async fn run(storage: Arc<dyn Storage>, mut context: Context) -> Result<(), Cause> {
    let mut folder = open(&storage, &context).await?;
    let place = folder.clone();
    spawn_blocking(move || place.clean()).await??;
    let listener = listen(&context).await?;
    let contact = json!({"port": listener.local_addr()?.port()});
    let (receiver, mut arrived) = Receiver::new(folder.clone());
    context.ready(contact.clone());

    let mut connections = JoinSet::new();
    let mut telling = JoinSet::new();
    let mut batches = Batches::default();
    let mut awake = None;
    let mut count = 0;
    loop {
        tokio::select! {
            event = context.next() => match event {
                Event::Reload => match open(&storage, &context).await {
                    Ok(new) => {
                        folder = new;
                        receiver.use_folder(folder.clone());
                        context.ready(contact.clone());
                    }
                    Err(problem) => context.refuse(problem),
                },
                Event::Stop => {
                    connections.shutdown().await;
                    receiver.remove_unfinished(Duration::ZERO).await;
                    return Ok(());
                }
            },
            accepted = listener.accept() => {
                let (stream, from) = accepted?;
                let Some(member) = context.manager().member(from.ip()) else {
                    debug!(%from, "not from a member, closing the connection");
                    continue;
                };
                debug!(%from, member = member.name, "connected");
                batches.connected(&member);
                awake.get_or_insert_with(|| Awake::new(&folder));
                let receiver = receiver.clone();
                let connection = async move {
                    receiver.serve(stream, member.clone()).await;
                    member
                };
                connections.spawn(connection.in_current_span());
            }
            Some(ended) = connections.join_next() => {
                // They were sent before the connection ended
                while let Ok(file) = arrived.try_recv() {
                    count += 1;
                    batches.arrived(file);
                }
                context.status(format!("{count} received"));
                let member = ended?;
                if connections.is_empty() {
                    awake = None;
                }
                if let Some(names) = batches.disconnected(&member) {
                    let folder = folder.clone();
                    telling.spawn_blocking(move || folder.tell(&member.name, &names));
                }
            }
            Some(file) = arrived.recv() => {
                count += 1;
                batches.arrived(file);
                context.status(format!("{count} received"));
            }
            Some(told) = telling.join_next() => told?,
            // Not a timer that always runs, which would wake phones
            () = sleep(TIDY), if receiver.has_uploads() => {
                receiver.remove_unfinished(receive::EXPIRY).await;
            }
        }
    }
}

/// The device doesn't sleep while this exists
struct Awake(Arc<dyn Folder>);

impl Awake {
    fn new(folder: &Arc<dyn Folder>) -> Self {
        folder.stay_awake(true);
        Self(folder.clone())
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.0.stay_awake(false);
    }
}

/// What each device has sent, until it closes its last connection. So the person hears once of
/// many files, and not of each.
#[derive(Default)]
struct Batches(HashMap<PublicKey, Batch>);

#[derive(Default)]
struct Batch {
    connections: usize,
    names: Vec<String>,
}

impl Batches {
    fn connected(&mut self, member: &Node) {
        self.0.entry(member.key).or_default().connections += 1;
    }

    fn arrived(&mut self, file: Arrived) {
        self.0.entry(file.from).or_default().names.push(file.name);
    }

    /// Returns what the person should hear about
    fn disconnected(&mut self, member: &Node) -> Option<Vec<String>> {
        let batch = self.0.get_mut(&member.key)?;
        batch.connections = batch.connections.saturating_sub(1);
        if batch.connections > 0 {
            return None;
        }
        let names = self.0.remove(&member.key)?.names;
        (!names.is_empty()).then_some(names)
    }
}

#[cfg(test)]
mod tests;
