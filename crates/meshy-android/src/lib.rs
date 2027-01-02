//! What the Android app sees of little-meshy.
//!
//! The app stays thin: it owns the screen, the files and the `VpnService`. Everything
//! that needs a decision is in here or in meshy-core.

mod clipboard;
mod files;
mod log;
mod os;

use std::future::Future;
use std::net::IpAddr;
use std::os::fd::{AsRawFd, BorrowedFd};
use std::path::Path;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use meshy_client::{log_panics, Outside, Reports, Session, State, NOT_JOINED};
use meshy_core::control;
use meshy_core::engine::{self, Handle, Trigger};
use meshy_core::hub::Invite;
use meshy_core::manager::Service;
use meshy_core::status;
use meshy_services::files::NAME as FILES;
use meshy_services::{clipboard as shared, Clipboard, Echo, Files};
use meshy_telio::{NativeSocket, Protector, Telio};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::clipboard::Phone;
use crate::files::PhoneStorage;
use os::{Android, LeftOut};

pub use crate::files::{Downloads, FileSender, Receiving, Sending};

uniffi::setup_scaffolding!();

/// How long the app may be blocked while everything is taken down
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
const TURNED_OFF: &str = "little-meshy was turned off";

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

/// An app that doesn't use the tunnel
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, uniffi::Record)]
pub struct App {
    /// Of its package
    pub name: String,
    /// What Android remembers instead of the name. Installing the app again changes it.
    pub uid: i32,
}

/// Everything about the tunnel that `VpnService.Builder` has to know
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TunnelSettings {
    pub address: String,
    pub routes: Vec<Route>,
    pub mtu: u32,
    pub left_out: Vec<App>,
    /// For all lookups of apps in the tunnel. Without it they use those of the network.
    pub dns_server: Option<String>,
}

/// What the app does for us
#[uniffi::export(with_foreign)]
pub trait Platform: Send + Sync {
    /// Creates a tunnel, replacing the current one, and hands over its file descriptor
    fn open_tunnel(&self, settings: TunnelSettings) -> Result<i32, MeshError>;
    /// Keeps a socket out of the tunnel
    fn protect(&self, socket: i32) -> bool;
    /// The addresses of a host, asked outside of the tunnel. Blocks.
    fn look_up(&self, host: String) -> Result<Vec<String>, MeshError>;
    /// Puts a text on the clipboard that was copied on another device
    fn show_copied(&self, text: String);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Link {
    Offline,
    Idle,
    Relay,
    Direct,
}

impl From<status::Link> for Link {
    fn from(link: status::Link) -> Self {
        match link {
            status::Link::Offline => Self::Offline,
            status::Link::Idle => Self::Idle,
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

/// What the screen shows while the node runs
#[derive(Debug, Clone, uniffi::Record)]
pub struct Overview {
    /// Otherwise it's still connecting
    pub connected: bool,
    /// Meant for the user
    pub problems: Vec<String>,
    /// The hub is being asked for changes
    pub asking: bool,
    /// When the hub last answered, in milliseconds since 1970
    pub updated: Option<i64>,
    /// The others can send files to this phone
    pub receives_files: bool,
}

/// The network this device is in
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Membership {
    /// The hub's address
    pub url: String,
    /// This device's address. Unknown until the hub answered for the first time.
    pub ip: Option<String>,
}

/// How the others see this device
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Member {
    pub name: String,
    pub ip: String,
}

static REPORTS: OnceLock<Reports> = OnceLock::new();

/// Writes our log to the system's, and keeps the last hours for reports. Only the first call
/// counts, and it has to be before anything else. `crash` is how the app ended the last time,
/// if that was a crash. `device` is for people who read a report.
#[uniffi::export]
pub fn start_logging(filter: String, folder: String, device: String, crash: Option<String>) {
    let mut is_first = false;
    let reports = REPORTS.get_or_init(|| {
        is_first = true;
        let device = move || serde_json::json!({"device": device});
        Reports::new(Path::new(&folder).join("logs"), device)
    });
    if !is_first {
        return;
    }
    log::start(&filter, reports);
    log_panics();
    if let Some(how) = crash {
        // Takes a moment, and this is the main thread
        std::thread::spawn(move || reports.crashed(how));
    }
}

fn reports() -> Result<Reports, MeshError> {
    let reports = REPORTS.get().cloned();
    reports.ok_or_else(|| MeshError::new("the log wasn't started"))
}

/// What became of a report
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum Reported {
    /// To the device with this name
    Sent { to: String },
    /// It's saved and will be sent later
    Waiting { why: String },
}

impl From<control::Reported> for Reported {
    fn from(reported: control::Reported) -> Self {
        match reported {
            control::Reported::Sent(to) => Self::Sent { to },
            control::Reported::Waiting(why) => Self::Waiting { why },
        }
    }
}

/// Who got a copy
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Shared {
    /// Names of devices
    pub to: Vec<String>,
    /// Those that don't have it, at least not yet
    pub not_to: Vec<String>,
}

impl From<Vec<shared::Delivery>> for Shared {
    fn from(all: Vec<shared::Delivery>) -> Self {
        let (to, not_to): (Vec<_>, _) = all.into_iter().partition(|d| d.problem.is_none());
        let names = |all: Vec<shared::Delivery>| all.into_iter().map(|d| d.to).collect();
        Self {
            to: names(to),
            not_to: names(not_to),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Copied {
    pub text: String,
    /// The device where that was
    pub from: String,
}

/// Reports a problem while no node is running. The next one sends it.
#[uniffi::export]
pub fn keep_report(text: String) -> Result<Reported, MeshError> {
    reports()?.keep(text).map_err(MeshError::new)?;
    Ok(Reported::Waiting {
        why: "this phone isn't connected".into(),
    })
}

/// Where an invite leads, to ask the user before joining. Any website can link to one.
#[uniffi::export]
pub fn invite_url(invite: String) -> Result<String, MeshError> {
    let invite: Invite = invite.parse().map_err(MeshError::new)?;
    Ok(invite.url)
}

/// Nothing if this device isn't in a network.
/// `folder` is the app's private storage, here and below.
#[uniffi::export]
pub fn membership(folder: String) -> Result<Option<Membership>, MeshError> {
    let state = State::new(folder);
    let membership = state.membership().map_err(MeshError::new)?;
    Ok(membership.map(|m| Membership {
        url: m.url,
        ip: state.network().map(|n| n.mesh.node.ip.to_string()),
    }))
}

/// Blocks until the hub answered
#[uniffi::export]
pub fn join(folder: String, invite: String) -> Result<Member, MeshError> {
    let state = State::new(folder);
    let node = runtime()?.block_on(meshy_client::join(&state, &invite));
    let node = node.map_err(MeshError::new)?;
    Ok(Member {
        name: node.name,
        ip: node.ip.to_string(),
    })
}

/// Blocks until the hub answered. Stop the node first. With `force` it works without the
/// hub, which then keeps listing this device.
#[uniffi::export]
pub fn leave(folder: String, force: bool) -> Result<(), MeshError> {
    let state = State::new(folder);
    let left = runtime()?.block_on(meshy_client::leave(&state, force));
    left.map_err(MeshError::new)
}

/// The engine is a single task, and libtelio brings its own threads
fn runtime() -> Result<Runtime, MeshError> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .thread_name("meshy-core")
        .build()
        .map_err(MeshError::new)
}

fn milliseconds(time: SystemTime) -> Option<i64> {
    let since = time.duration_since(UNIX_EPOCH).ok()?;
    since.as_millis().try_into().ok()
}

/// What this device can do for the others
fn services(clipboard: Phone, downloads: Option<Arc<dyn Downloads>>) -> Vec<Arc<dyn Service>> {
    let mut services: Vec<Arc<dyn Service>> = vec![Arc::new(Clipboard::new(clipboard))];
    if let Some(downloads) = downloads {
        services.push(Arc::new(Files::new(PhoneStorage(downloads))));
    }
    if cfg!(debug_assertions) {
        // For the tests
        services.push(Arc::new(Echo));
    }
    services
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

impl Outside for ProtectWith {
    fn keep_out(&self, socket: BorrowedFd<'_>) {
        // It says so itself when it fails, and mostly the connection works anyway
        let _ = self.make_external(socket.as_raw_fd());
    }
    /// Android would ask our own DNS server, which only works together with the mesh
    fn look_up(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
        let found = self.0.look_up(host.into()).map_err(std::io::Error::other)?;
        Ok(found.iter().filter_map(|ip| ip.parse().ok()).collect())
    }
}

/// The running node. Its methods block, so call them off the main thread.
#[derive(uniffi::Object)]
pub struct MeshNode {
    engine: Handle,
    session: Arc<Session>,
    clipboard: Phone,
    left_out: LeftOut,
    /// Taken when stopping
    running: Mutex<Option<(Runtime, JoinHandle<()>)>>,
}

#[uniffi::export]
impl MeshNode {
    /// Without `downloads` it can't receive files. `left_out` is as in [`Self::leave_out`].
    #[uniffi::constructor]
    pub fn start(
        folder: String,
        platform: Arc<dyn Platform>,
        downloads: Option<Arc<dyn Downloads>>,
        left_out: Vec<App>,
    ) -> Result<Arc<Self>, MeshError> {
        let state = State::new(folder);
        if state.membership().map_err(MeshError::new)?.is_none() {
            return Err(MeshError::new(NOT_JOINED));
        }
        let runtime = runtime()?;
        let (engine, inbox) = engine::queue();
        let handle = engine.clone();
        let protector = Arc::new(ProtectWith(platform.clone()));
        let outside = protector.clone();
        let telio = Telio::new(
            move || handle.wake(Trigger::LinksChanged),
            Some(protector as Arc<dyn Protector>),
        )
        .map_err(MeshError::new)?;
        #[cfg(debug_assertions)]
        testing::prepare(&telio);
        let apps = LeftOut::default();
        apps.set(left_out);
        let android = Android::new(platform.clone(), apps.clone());
        let task = runtime.spawn(engine::run(inbox, telio, android));
        let clipboard = Phone::new(platform);
        let services = services(clipboard.clone(), downloads);
        let session = Session::new(engine.clone(), state, services, reports()?, outside);
        let session = runtime.block_on(session);
        Ok(Arc::new(Self {
            engine,
            session: Arc::new(session.map_err(MeshError::new)?),
            clipboard,
            left_out: apps,
            running: Mutex::new(Some((runtime, task))),
        }))
    }

    /// Asks the hub for changes now
    pub fn refresh(&self) {
        self.session.refresh();
    }

    /// Keeps these apps out of the tunnel, and all others in it. Doesn't block, and works without
    /// the hub. A change briefly interrupts connections.
    pub fn leave_out(&self, apps: Vec<App>) {
        debug!(?apps, "apps to leave out");
        self.left_out.set(apps);
        self.engine.wake(Trigger::OsChanged);
    }

    /// Reports a problem that the user noticed. Blocks until it's sent, or for half a minute.
    pub fn report(&self, text: String) -> Result<Reported, MeshError> {
        let session = self.session.clone();
        match self.wait(async move { session.report(text).await })? {
            Some(reported) => reported.map(Reported::from).map_err(MeshError::new),
            None => Ok(Reported::Waiting {
                why: "it was turned off".into(),
            }),
        }
    }

    /// Sends a text to the clipboard of all devices that want it. Blocks until the first ones
    /// have it, or for half a minute.
    pub fn share(&self, text: String) -> Result<Shared, MeshError> {
        let clipboard = self.clipboard.clone();
        let shared = self.wait(async move { clipboard.share(text).await })?;
        let shared = shared.ok_or(MeshError::new(TURNED_OFF))?;
        shared.map(Shared::from).map_err(MeshError::new)
    }

    /// Asks the others for the newest text that was copied anywhere. Blocks just as long.
    pub fn newest_copy(&self) -> Result<Option<Copied>, MeshError> {
        let clipboard = self.clipboard.clone();
        let newest = self.wait(async move { clipboard.newest().await })?;
        let newest = newest.ok_or(MeshError::new(TURNED_OFF))?;
        let newest = newest.map_err(MeshError::new)?;
        Ok(newest.map(|c| Copied {
            text: c.text.to_string(),
            from: c.from.name,
        }))
    }

    /// Call this when the device moved to another network, because libtelio can't see it
    pub fn network_changed(&self) {
        self.engine.wake(Trigger::NetworkChanged);
        // It may have been out of reach, and the modem is awake anyway
        self.session.refresh();
    }

    pub fn overview(&self) -> Option<Overview> {
        let status = self.block_on(self.session.status()).ok()?.ok()?;
        let contacted = self.session.contacted();
        let updated = contacted.updated.and_then(milliseconds);
        Some(match status {
            Some(status) => Overview {
                connected: status.is_connected(),
                receives_files: status.services.iter().any(|s| s.name == FILES),
                problems: status.problems,
                asking: contacted.asking,
                updated,
            },
            None => Overview {
                connected: false,
                receives_files: false,
                problems: contacted.problem.into_iter().collect(),
                asking: contacted.asking,
                updated,
            },
        })
    }

    /// Nothing until the hub answered for the first time
    pub fn status(&self) -> Option<Status> {
        let status = self.block_on(self.session.status()).ok()?.ok()?;
        status.map(Status::from)
    }

    /// The devices that files can be sent to
    pub fn receivers(&self) -> Vec<Receiving> {
        let status = self.block_on(self.session.status());
        let Some(status) = status.ok().and_then(|s| s.ok()?) else {
            return vec![];
        };
        let providers = status.providers.iter().filter(|p| p.name == FILES);
        let others = providers.filter_map(|provider| {
            let peer = status.peers.iter().find(|p| p.key == provider.member.key)?;
            Some(Receiving {
                name: peer.name.clone(),
                offline: peer.link == status::Link::Offline,
            })
        });
        others.collect()
    }

    pub fn send_to(&self, device: String) -> Result<Arc<FileSender>, MeshError> {
        let running = self.running.lock().map_err(MeshError::new)?;
        let (runtime, _) = running.as_ref().ok_or(MeshError::new("already stopped"))?;
        let (handle, session) = (runtime.handle().clone(), self.session.clone());
        Ok(Arc::new(FileSender::new(handle, session, device)))
    }

    /// Returns when the tunnel is closed
    pub fn stop(&self) {
        let Some((runtime, task)) = self.running.lock().ok().and_then(|mut r| r.take()) else {
            debug!("already stopped");
            return;
        };
        let stop = async {
            self.session.stop().await;
            self.engine.stop();
            task.await
        };
        let stopped = runtime.block_on(async { tokio::time::timeout(STOP_TIMEOUT, stop).await });
        if stopped.is_err() {
            warn!("the services and the engine didn't stop in time");
        }
        runtime.shutdown_background();
    }
}

/// What only the debug app can do
#[cfg(debug_assertions)]
mod testing {
    use super::*;

    static BREAKER: Mutex<Option<Box<dyn Fn() + Send>>> = Mutex::new(None);

    pub fn prepare(telio: &Telio) {
        if let Ok(mut breaker) = BREAKER.lock() {
            *breaker = Some(Box::new(telio.breaker()));
        }
    }

    /// See `Telio::breaker`
    #[uniffi::export]
    pub fn break_transport() {
        if let Some(break_it) = BREAKER.lock().ok().as_deref().and_then(Option::as_ref) {
            break_it();
        }
    }
}

impl MeshNode {
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) -> Result<(), MeshError> {
        let running = self.running.lock().map_err(MeshError::new)?;
        let (runtime, _) = running.as_ref().ok_or(MeshError::new(TURNED_OFF))?;
        runtime.spawn(task);
        Ok(())
    }

    /// For what takes long, as the node can be stopped in the meantime. Returns nothing then.
    fn wait<R: Send + 'static>(
        &self,
        work: impl Future<Output = R> + Send + 'static,
    ) -> Result<Option<R>, MeshError> {
        let (tell, told) = mpsc::channel();
        self.spawn(async move { drop(tell.send(work.await)) })?;
        Ok(told.recv().ok())
    }

    fn block_on<R>(&self, future: impl Future<Output = R>) -> Result<R, MeshError> {
        let running = self.running.lock().map_err(MeshError::new)?;
        let (runtime, _) = running.as_ref().ok_or(MeshError::new("already stopped"))?;
        Ok(runtime.block_on(future))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_works_without_an_invite() {
        let folder = std::env::temp_dir().join(format!("meshy-android-{}", std::process::id()));
        let folder = folder.to_str().unwrap().to_owned();
        assert_eq!(membership(folder.clone()).unwrap(), None);
        for error in [
            invite_url("nonsense".into()).unwrap_err(),
            join(folder.clone(), "nonsense".into()).unwrap_err(),
        ] {
            assert!(error.to_string().contains("copy it again"), "{error}");
        }
        assert!(leave(folder, true).is_err());
    }

    #[test]
    fn the_app_is_told_who_got_a_copy() {
        let delivery = |to: &str, problem: Option<&str>| shared::Delivery {
            to: to.into(),
            problem: problem.map(Into::into),
        };
        let all = vec![delivery("a", None), delivery("b", Some("it's off"))];
        let expected = Shared {
            to: vec!["a".into()],
            not_to: vec!["b".into()],
        };
        assert_eq!(Shared::from(all), expected);
    }
}
