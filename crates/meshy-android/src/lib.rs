//! What the Android app sees of little-meshy.
//!
//! The app stays thin: it owns the screen, the files and the `VpnService`. Everything
//! that needs a decision is in here or in meshy-core.

mod log;
mod os;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use meshy_core::config::{self, Network};
use meshy_core::engine::{self, Handle, Trigger};
use meshy_core::keys::SecretKey;
use meshy_core::status;
use meshy_telio::{NativeSocket, Protector, Telio};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use os::Android;

uniffi::setup_scaffolding!();

/// How long the app may be blocked while everything is taken down
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum MeshError {
    /// The reason is meant for the user
    #[error("{reason}")]
    Failed { reason: String },
}

impl MeshError {
    fn new(e: impl std::fmt::Display) -> Self {
        let reason = e.to_string();
        Self::Failed { reason }
    }
}

/// Needed for errors that Kotlin doesn't declare, such as a missing permission
impl From<uniffi::UnexpectedUniFFICallbackError> for MeshError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::new(e.reason)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Route {
    pub address: String,
    pub prefix: u8,
}

/// Everything about the tunnel that `VpnService.Builder` has to know
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TunnelSettings {
    pub address: String,
    pub routes: Vec<Route>,
    pub mtu: u32,
}

/// What the app does for us
#[uniffi::export(with_foreign)]
pub trait Platform: Send + Sync {
    /// Creates a tunnel, replacing the current one, and hands over its file descriptor
    fn open_tunnel(&self, settings: TunnelSettings) -> Result<i32, MeshError>;
    /// Keeps a socket out of the tunnel
    fn protect(&self, socket: i32) -> bool;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Link {
    Offline,
    Relay,
    Direct,
}

impl From<status::Link> for Link {
    fn from(link: status::Link) -> Self {
        match link {
            status::Link::Offline => Self::Offline,
            status::Link::Relay => Self::Relay,
            status::Link::Direct => Self::Direct,
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Peer {
    pub name: String,
    pub ip: String,
    pub link: Link,
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct Status {
    pub name: String,
    pub ip: String,
    pub relay_connected: bool,
    pub peers: Vec<Peer>,
    pub problems: Vec<String>,
}

impl From<status::Status> for Status {
    fn from(status: status::Status) -> Self {
        let peers = status.peers.into_iter().map(|p| Peer {
            name: p.name,
            ip: p.ip.to_string(),
            link: p.link.into(),
            endpoint: p.endpoint.map(|e| e.to_string()),
        });
        Self {
            name: status.name,
            ip: status.ip.to_string(),
            relay_connected: status.relay_connected,
            peers: peers.collect(),
            problems: status.problems,
        }
    }
}

/// How a network file lists this device
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Member {
    pub name: String,
    pub ip: String,
}

fn parse(network: &str, key: &str) -> Result<(Network, SecretKey), MeshError> {
    let key: SecretKey = key.parse().map_err(MeshError::new)?;
    let network = Network::parse(network).map_err(MeshError::new)?;
    network.mesh_for(&key.public()).map_err(MeshError::new)?;
    Ok((network, key))
}

/// Writes our log to the system's. Only the first call counts.
#[uniffi::export]
pub fn start_logging(filter: String) {
    log::start(&filter);
}

#[uniffi::export]
pub fn generate_key() -> Result<String, MeshError> {
    let key = SecretKey::generate().map_err(MeshError::new)?;
    Ok(key.reveal().to_string())
}

/// This device's entry for the network file
#[uniffi::export]
pub fn node_block(name: String, ip: String, key: String) -> Result<String, MeshError> {
    let key: SecretKey = key.parse().map_err(MeshError::new)?;
    Ok(config::node_block(&name, &ip, &key.public()))
}

/// Checks a network file before the app keeps it
#[uniffi::export]
pub fn check_network(network: String, key: String) -> Result<Member, MeshError> {
    let (network, key) = parse(&network, &key)?;
    let mesh = network.mesh_for(&key.public()).map_err(MeshError::new)?;
    Ok(Member {
        name: mesh.node.name,
        ip: mesh.node.ip.to_string(),
    })
}

struct ProtectWith(Arc<dyn Platform>);

impl Protector for ProtectWith {
    fn make_external(&self, socket: NativeSocket) -> std::io::Result<()> {
        if self.0.protect(socket) {
            return Ok(());
        }
        warn!(socket, "VpnService didn't protect a socket");
        Err(std::io::Error::other("VpnService.protect failed"))
    }
    fn make_internal(&self, _: NativeSocket) -> std::io::Result<()> {
        Ok(())
    }
    fn clean(&self, _: NativeSocket) {}
    fn set_fwmark(&self, _: u32) {}
    fn set_tunnel_interface(&self, _: u64) {}
    fn set_ext_if_filter(&self, _: &[String]) {}
}

/// The running node. Its methods block, so call them off the main thread.
#[derive(uniffi::Object)]
pub struct MeshNode {
    engine: Handle,
    /// Taken when stopping
    running: Mutex<Option<(Runtime, JoinHandle<()>)>>,
}

#[uniffi::export]
impl MeshNode {
    #[uniffi::constructor]
    pub fn start(
        network: String,
        key: String,
        platform: Arc<dyn Platform>,
    ) -> Result<Arc<Self>, MeshError> {
        let (network, key) = parse(&network, &key)?;
        // The engine is a single task, and libtelio brings its own threads
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .thread_name("meshy-core")
            .build()
            .map_err(MeshError::new)?;
        let (engine, inbox) = engine::queue();
        let handle = engine.clone();
        let protector = Arc::new(ProtectWith(platform.clone()));
        let telio = Telio::new(
            move || handle.wake(Trigger::LinksChanged),
            Some(protector as Arc<dyn Protector>),
        )
        .map_err(MeshError::new)?;
        let task = runtime.spawn(engine::run(inbox, telio, Android::new(platform)));
        let request = engine.request(key, &network);
        if let Err(e) = runtime.block_on(request) {
            return Err(MeshError::new(e));
        }
        Ok(Arc::new(Self {
            engine,
            running: Mutex::new(Some((runtime, task))),
        }))
    }

    /// Changes to another network file. If it's refused, the current one stays.
    pub fn apply(&self, network: String, key: String) -> Result<(), MeshError> {
        let (network, key) = parse(&network, &key)?;
        self.block_on(self.engine.request(key, &network))?
            .map_err(MeshError::new)?;
        Ok(())
    }

    /// Call this when the device moved to another network, because libtelio can't see it
    pub fn network_changed(&self) {
        self.engine.wake(Trigger::NetworkChanged);
    }

    pub fn status(&self) -> Option<Status> {
        let status = self.block_on(self.engine.status()).ok()?.ok()?;
        status.map(Status::from)
    }

    /// Returns when the tunnel is closed
    pub fn stop(&self) {
        let Some((runtime, task)) = self.running.lock().ok().and_then(|mut r| r.take()) else {
            debug!("already stopped");
            return;
        };
        self.engine.stop();
        let stopped = runtime.block_on(async { tokio::time::timeout(STOP_TIMEOUT, task).await });
        if stopped.is_err() {
            warn!("the engine didn't stop in time");
        }
        runtime.shutdown_background();
    }
}

impl MeshNode {
    fn block_on<R>(&self, future: impl std::future::Future<Output = R>) -> Result<R, MeshError> {
        let running = self.running.lock().map_err(MeshError::new)?;
        let (runtime, _) = running.as_ref().ok_or(MeshError::new("already stopped"))?;
        Ok(runtime.block_on(future))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(key: &str) -> String {
        let block = node_block("phone".into(), "100.64.1.3".into(), key.into()).unwrap();
        block + "[[relay]]\nhost = \"r\"\nip = \"192.0.2.1\"\nport = 443\n"
    }

    #[test]
    fn a_network_file_is_only_accepted_if_it_lists_this_device() {
        let key = generate_key().unwrap();
        let member = check_network(network(&key), key).unwrap();
        assert_eq!((&*member.name, &*member.ip), ("phone", "100.64.1.3"));

        let other = generate_key().unwrap();
        let error = check_network(network(&other), generate_key().unwrap()).unwrap_err();
        assert!(error.to_string().contains("public key"), "{error}");
        assert!(check_network("nonsense".into(), other).is_err());
    }
}
