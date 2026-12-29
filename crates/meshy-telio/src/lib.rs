//! Connects meshy-core to libtelio.
//!
//! libtelio's API blocks on a runtime of its own, which isn't allowed inside async code.
//! So the device lives on a thread of its own and gets its work through a channel. This
//! crate only translates; decisions belong in meshy-core, where they can be tested.

mod convert;

use std::os::fd::OwnedFd;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use telio_core::device::{AdapterType, Device, DeviceConfig};
use telio_core::telio_model::event::Event;
use telio_core::telio_model::features::Features;
pub use telio_core::telio_sockets::{native::NativeSocket, Protector};
use tokio::sync::oneshot;
use tracing::{debug, trace, warn};

use convert::ConnectedRelays;
use meshy_core::config::Mesh;
use meshy_core::keys::SecretKey;
use meshy_core::transport::{Links, Transport};
use meshy_core::Cause;

/// Marks libtelio's own packets on Linux, so that rules can keep them out of the tunnel
#[cfg(target_os = "linux")]
pub const FWMARK: u32 = telio_core::telio_utils::LIBTELIO_FWMARK;

/// How long unfinished work inside libtelio may delay stopping
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

/// The tunnel libtelio should use
#[derive(Debug)]
pub enum Tunnel {
    /// libtelio creates a kernel WireGuard interface with this name
    Kernel(String),
    /// libtelio creates a tun interface with this name and runs WireGuard itself
    Neptun(String),
    /// Like `Neptun`, with a tun interface that is open already
    Tun(OwnedFd),
}

type Job = Box<dyn FnOnce(&mut Worker) + Send>;

/// libtelio, as meshy-core sees it
pub struct Telio {
    jobs: mpsc::Sender<Job>,
}

impl Telio {
    /// `on_change` is called from one of libtelio's threads when a connection changes.
    /// `protector` keeps libtelio's sockets out of the tunnel where marks can't.
    pub fn new(
        on_change: impl Fn() + Send + Sync + 'static,
        protector: Option<Arc<dyn Protector>>,
    ) -> std::io::Result<Self> {
        let (jobs, queue) = mpsc::channel::<Job>();
        let mut worker = Worker {
            on_change: Arc::new(on_change),
            protector,
            relays: Arc::default(),
            device: None,
        };
        std::thread::Builder::new()
            .name("meshy-telio".into())
            .spawn(move || {
                for job in queue {
                    job(&mut worker);
                }
                worker.stop();
            })?;
        Ok(Self { jobs })
    }

    async fn call<R: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Worker) -> R + Send + 'static,
    ) -> Result<R, Cause> {
        let (reply, answer) = oneshot::channel();
        let job: Job = Box::new(move |worker| {
            // The caller may have gone
            let _ = reply.send(job(worker));
        });
        self.jobs.send(job).map_err(|_| "libtelio's thread died")?;
        Ok(answer.await.map_err(|_| "libtelio's thread died")?)
    }
}

impl Transport for Telio {
    type Tunnel = Tunnel;

    async fn start(
        &mut self,
        key: &SecretKey,
        features: &Value,
        tunnel: Tunnel,
    ) -> Result<(), Cause> {
        let key = key.clone();
        let features = convert::features(features)?;
        self.call(move |w| w.start(&key, features, tunnel)).await?
    }

    async fn replace_tunnel(&mut self, tunnel: Tunnel) -> Result<(), Cause> {
        self.call(move |w| match tunnel {
            Tunnel::Tun(tun) => Ok(w.device()?.set_tun(tun)?),
            // libtelio can't rename its interface
            other => Err(format!("can't move to {other:?} while running").into()),
        })
        .await?
    }

    async fn apply(&mut self, mesh: &Mesh) -> Result<(), Cause> {
        let config = convert::config(mesh);
        self.call(move |w| Ok(w.device()?.set_config(&Some(config))?))
            .await?
    }

    async fn links(&mut self) -> Result<Links, Cause> {
        self.call(|w| {
            let device = w.device()?;
            let nodes = device.external_nodes()?;
            trace!(?nodes, "libtelio's peers");
            Ok(Links {
                relay_connected: w.relays.lock().is_ok_and(|r| r.any()),
                peers: nodes.iter().map(convert::peer).collect(),
                counters: convert::counters(device.peer_traffic()?),
            })
        })
        .await?
    }

    async fn network_changed(&mut self) -> Result<(), Cause> {
        self.call(|w| Ok(w.device()?.notify_network_change()?))
            .await?
    }

    async fn stop(&mut self) {
        if let Err(error) = self.call(Worker::stop).await {
            warn!(%error, "can't stop libtelio");
        }
    }
}

/// Lives on the thread
struct Worker {
    on_change: Arc<dyn Fn() + Send + Sync>,
    protector: Option<Arc<dyn Protector>>,
    relays: Arc<Mutex<ConnectedRelays>>,
    device: Option<Device>,
}

impl Worker {
    fn device(&self) -> Result<&Device, Cause> {
        Ok(self.device.as_ref().ok_or("libtelio isn't running")?)
    }

    fn start(&mut self, key: &SecretKey, features: Features, tunnel: Tunnel) -> Result<(), Cause> {
        self.stop();
        // A new one, so late events of the last device can't affect it
        self.relays = Arc::default();
        let relays = self.relays.clone();
        let on_change = self.on_change.clone();
        let on_event = move |event: Box<Event>| {
            debug!(?event, "libtelio reported an event");
            if let (Event::Relay { body }, Ok(mut relays)) = (&*event, relays.lock()) {
                relays.update(body);
            }
            on_change();
        };
        let device = Device::new(features, on_event, self.protector.clone())?;
        // Kept even if starting fails, so that stop() cleans it up
        let device = self.device.insert(device);

        let (adapter, name, tun) = match tunnel {
            Tunnel::Kernel(name) => (AdapterType::LinuxNativeWg, Some(name), None),
            Tunnel::Neptun(name) => (AdapterType::NepTUN, Some(name), None),
            Tunnel::Tun(tun) => (AdapterType::NepTUN, None, Some(tun)),
        };
        device.start(DeviceConfig {
            private_key: telio_core::crypto::SecretKey::new(*key.as_bytes()),
            adapter,
            name,
            tun,
            ..Default::default()
        })?;
        #[cfg(target_os = "linux")]
        device.set_fwmark(FWMARK)?;
        Ok(())
    }

    fn stop(&mut self) {
        let Some(mut device) = self.device.take() else {
            return;
        };
        debug!("stopping libtelio");
        device.stop();
        if let Err(error) = device.try_shutdown_art(STOP_TIMEOUT) {
            warn!(%error, "libtelio's runtime didn't stop");
        }
    }
}
