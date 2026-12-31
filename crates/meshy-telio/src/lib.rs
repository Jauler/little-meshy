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
use telio_core::telio_model::config::Config;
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

    /// Returns what ends libtelio's relay task, as an error inside of it would, to test what
    /// follows. Without a new start, the device would never be on the relay again.
    #[cfg(debug_assertions)]
    pub fn breaker(&self) -> impl Fn() + Send + Sync + 'static {
        let jobs = self.jobs.clone();
        move || {
            let _ = jobs.send(Box::new(|w| {
                let broken = w.device().map(|d| d.fail_relay());
                debug!(?broken, "broke libtelio on purpose");
            }));
        }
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
        self.call(move |w| w.apply(config)).await?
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

    async fn failure(&mut self) -> Option<String> {
        let failure = self.call(|w| w.device.as_ref()?.failure()).await;
        failure.unwrap_or_else(|e| Some(e.to_string()))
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

    /// libtelio changes its peers one by one, in any order. If two of them had the same network
    /// in between, its WireGuard would end for good. So networks are taken away first.
    fn apply(&self, config: Config) -> Result<(), Cause> {
        let device = self.device()?;
        if let Some(first) = convert::without_moved(&config, &device.external_nodes()?) {
            debug!("networks move to other peers, taking them away first");
            device.set_config(&Some(first))?;
        }
        Ok(device.set_config(&Some(config))?)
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

#[cfg(test)]
mod tests {
    use meshy_core::config::{Direct, MeshPeer, Node};
    use meshy_core::settings::Settings;

    use super::*;

    fn node(n: u8, key: &SecretKey) -> Node {
        Node {
            name: format!("n{n}"),
            ip: [100, 64, 1, n].into(),
            key: key.public(),
        }
    }

    const ONE: &str = "192.168.50.0/24";
    const TWO: &str = "192.168.60.0/24";

    /// A mesh with up to two peers, by the networks of each
    struct Keys([SecretKey; 3]);

    impl Keys {
        fn new() -> Self {
            Self([(); 3].map(|()| SecretKey::generate().unwrap()))
        }

        fn mesh(&self, networks: &[&[&str]]) -> Mesh {
            let [us, a, b] = &self.0;
            Mesh {
                node: node(1, us),
                peers: [(2, a), (3, b)]
                    .into_iter()
                    .zip(networks)
                    .map(|((n, key), networks)| MeshPeer {
                        node: node(n, key),
                        direct: Direct::Busy,
                        networks: networks.iter().map(|n| n.parse().unwrap()).collect(),
                    })
                    .collect(),
                relays: vec![],
                gateway_to: vec![],
            }
        }

        async fn start(&self, telio: &mut Telio, interface: &str) {
            let features = Settings::default().features();
            let tunnel = Tunnel::Neptun(interface.into());
            telio.start(&self.0[0], &features, tunnel).await.unwrap();
        }
    }

    /// See doc/past_bugs/moved-networks.md
    #[tokio::test]
    async fn networks_can_move_to_other_peers() {
        let keys = Keys::new();
        let mut telio = Telio::new(|| {}, None).unwrap();
        keys.start(&mut telio, "swap0").await;
        let steps: [&[&[&str]]; 5] = [
            &[&[ONE, TWO]],
            // libtelio adds new peers before it changes others
            &[&[ONE], &[TWO]],
            // Exchanging them fails in every order
            &[&[TWO], &[ONE]],
            &[&[], &[ONE, TWO]],
            &[&[ONE, TWO]],
        ];
        for networks in steps {
            telio.apply(&keys.mesh(networks)).await.unwrap();
            let peers = telio.links().await.unwrap().peers;
            assert_eq!(peers.len(), networks.len());
        }
        telio.stop().await;
    }

    /// With an error that really happened, see doc/past_bugs/moved-networks.md
    #[tokio::test]
    async fn the_end_of_a_task_is_noticed_and_a_new_start_helps() {
        let keys = Keys::new();
        let (tell, told) = mpsc::channel();
        let on_change = move || {
            let _ = tell.send(());
        };
        let mut telio = Telio::new(on_change, None).unwrap();
        keys.start(&mut telio, "end0").await;
        telio.apply(&keys.mesh(&[&[ONE], &[TWO]])).await.unwrap();
        assert_eq!(telio.failure().await, None);

        // Not by `apply`, which prevents it
        let exchanged = convert::config(&keys.mesh(&[&[TWO], &[ONE]]));
        let result = telio.call(move |w| w.device().unwrap().set_config(&Some(exchanged)));
        assert!(result.await.unwrap().is_err());
        let failure = loop {
            // Each change of a connection tells as well
            told.recv_timeout(Duration::from_secs(5)).unwrap();
            if let Some(failure) = telio.failure().await {
                break failure;
            }
        };
        assert!(failure.starts_with("Task Wg ended"), "{failure}");
        assert!(failure.contains("DuplicateAllowedIPs"), "{failure}");
        assert!(telio.links().await.is_err());

        telio.stop().await;
        assert_eq!(telio.failure().await, None);
        keys.start(&mut telio, "end0").await;
        telio.apply(&keys.mesh(&[&[TWO], &[ONE]])).await.unwrap();
        assert_eq!(telio.links().await.unwrap().peers.len(), 2);
        assert_eq!(telio.failure().await, None);

        telio.breaker()();
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let failure = telio.failure().await.unwrap();
        assert!(failure.starts_with("Task DerpRelay ended"), "{failure}");
        telio.stop().await;
    }

    /// We never turn the mesh off while libtelio runs, but it stops most of its tasks then,
    /// one after the other
    #[tokio::test]
    async fn turning_the_mesh_off_and_on_is_no_failure() {
        let keys = Keys::new();
        let mut telio = Telio::new(|| {}, None).unwrap();
        keys.start(&mut telio, "off0").await;
        let mesh = keys.mesh(&[&[ONE], &[TWO]]);
        for _ in 0..20 {
            telio.apply(&mesh).await.unwrap();
            let off = telio.call(|w| w.device().unwrap().set_config(&None));
            off.await.unwrap().unwrap();
        }
        telio.apply(&mesh).await.unwrap();
        // Failures count after a second
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(telio.failure().await, None);
        assert_eq!(telio.links().await.unwrap().peers.len(), 2);
        telio.stop().await;
    }
}
