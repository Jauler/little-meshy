//! Connects meshy-core to libtelio.
//!
//! libtelio's API blocks on a runtime of its own, which isn't allowed inside async code.
//! So the device lives on a thread of its own and gets its work through a channel. This
//! crate only translates; decisions belong in meshy-core, where they can be tested.

mod convert;

use std::net::IpAddr;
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
use meshy_core::transport::{Links, Names, Transport};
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

    async fn apply(&mut self, mesh: &Mesh, names: Option<&Names>) -> Result<(), Cause> {
        let config = convert::config(mesh, names);
        let upstream = names.map(convert::upstream);
        self.call(move |w| w.apply(config, upstream)).await?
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
    ///
    /// Without `upstream`, its DNS server is off.
    fn apply(&self, config: Config, upstream: Option<Vec<IpAddr>>) -> Result<(), Cause> {
        let device = self.device()?;
        if upstream.is_none() {
            // First, as it would refuse the names
            device.disable_magic_dns()?;
        }
        if let Some(first) = convert::without_moved(&config, &device.external_nodes()?) {
            debug!("networks move to other peers, taking them away first");
            device.set_config(&Some(first))?;
        }
        device.set_config(&Some(config))?;
        if let Some(upstream) = upstream {
            device.enable_magic_dns(&upstream)?;
        }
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
            telio.apply(&keys.mesh(networks), None).await.unwrap();
            let peers = telio.links().await.unwrap().peers;
            assert_eq!(peers.len(), networks.len());
        }
        telio.stop().await;
    }

    fn ip(arguments: &str) {
        let mut ip = std::process::Command::new("ip");
        let done = ip.args(arguments.split(' ')).status().unwrap();
        assert!(done.success(), "ip {arguments}");
    }

    const A: u16 = 1;

    /// Only one interface at a time can have the route to the DNS server
    static ROUTE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Asks libtelio's DNS server for an IPv4 address. Returns the answer's code and address.
    async fn look_up(name: &str) -> Option<(u8, Option<[u8; 4]>)> {
        let (code, data) = ask(name, A).await?;
        Some((code, data.map(|d| d.try_into().unwrap())))
    }

    /// Returns the answer's code and the data of its last record
    async fn ask(name: &str, kind: u16) -> Option<(u8, Option<Vec<u8>>)> {
        let socket = tokio::net::UdpSocket::bind("100.64.1.1:0").await.unwrap();
        let server = (meshy_core::config::DNS_IP, 53);
        socket.connect(server).await.unwrap();
        let mut query = vec![0, 7, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for label in name.split('.') {
            query.push(label.len() as u8);
            query.extend(label.as_bytes());
        }
        query.push(0);
        query.extend(kind.to_be_bytes());
        query.extend([0, 1]);
        socket.send(&query).await.unwrap();
        let mut answer = [0; 512];
        let received = socket.recv(&mut answer);
        let length = tokio::time::timeout(Duration::from_secs(9), received).await;
        let answer = &answer[..length.ok()?.unwrap()];
        assert_eq!(answer[..2], query[..2]);
        // Name, type, class and time to live of the record come before its data
        let record = &answer[query.len()..];
        let name = match record.first() {
            Some(0xC0..) => 2,
            _ => query.len() - 16,
        };
        let data = (answer[7] > 0).then(|| record[name + 10..].to_vec());
        Some((answer[3] & 15, data))
    }

    /// Answers everything with one record that has this data
    async fn upstream(ip: [u8; 4], data: Vec<u8>) -> Arc<Mutex<u32>> {
        let socket = tokio::net::UdpSocket::bind((IpAddr::from(ip), 53));
        let socket = socket.await.unwrap();
        let asked = Arc::new(Mutex::new(0));
        let count = asked.clone();
        tokio::spawn(async move {
            let mut query = [0; 512];
            loop {
                let (_, from) = socket.recv_from(&mut query).await.unwrap();
                *count.lock().unwrap() += 1;
                let name = query[12..].iter().position(|b| *b == 0).unwrap();
                let mut answer = query[..12 + name + 5].to_vec();
                let kind = answer[12 + name + 1..][..2].to_vec();
                answer[2..12].copy_from_slice(&[0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0]);
                answer.extend([0xC0, 12]);
                answer.extend(kind);
                answer.extend([0, 1, 0, 0, 0, 1]);
                answer.extend((data.len() as u16).to_be_bytes());
                answer.extend(&data);
                socket.send_to(&answer, from).await.unwrap();
            }
        });
        asked
    }

    #[tokio::test]
    async fn other_names_are_asked_elsewhere() {
        let _route = ROUTE.lock().await;
        let keys = Keys::new();
        let mut telio = Telio::new(|| {}, None).unwrap();
        keys.start(&mut telio, "names1").await;
        ip("addr add 100.64.1.1/32 dev names1");
        ip("link set names1 up");
        ip("route add 100.64.0.0/10 dev names1");
        let names = |upstream: &[[u8; 4]]| Names {
            domain: "meshy".into(),
            upstream: upstream.iter().map(|ip| (*ip).into()).collect(),
        };
        let mesh = keys.mesh(&[&[]]);
        let silent = tokio::net::UdpSocket::bind("127.0.2.1:53").await.unwrap();
        // One set of bytes that is right for a type, for each that apps use
        let txt = [&[5][..], b"hello"].concat();
        let srv = [0, 1, 0, 2, 0, 80, 1, b'a', 0].to_vec();
        let https = [0, 1, 0, 0, 1, 0, 3, 2, b'h', b'2'].to_vec();
        let kinds = [
            ([127, 0, 2, 2], A, vec![192, 0, 2, 7]),
            ([127, 0, 2, 3], 28, vec![7; 16]),
            ([127, 0, 2, 4], 16, txt),
            ([127, 0, 2, 5], 33, srv),
            ([127, 0, 2, 6], 65, https),
        ];
        for (server, kind, data) in kinds {
            let asked = upstream(server, data.clone()).await;
            telio.apply(&mesh, Some(&names(&[server]))).await.unwrap();
            let answer = ask("www.example", kind).await;
            assert_eq!(answer, Some((0, Some(data))), "{kind}");
            assert_eq!(ask("n2.meshy", A).await.unwrap().0, 0);
            assert_eq!(*asked.lock().unwrap(), 1, "only for others");
        }

        let two = names(&[[127, 0, 2, 1], [127, 0, 2, 2]]);
        telio.apply(&mesh, Some(&two)).await.unwrap();
        // It may try the silent one first or later, which takes 5 s, and then avoids it
        let mut slow = 0;
        for name in [
            "www1.example",
            "www2.example",
            "www3.example",
            "www4.example",
        ] {
            let start = std::time::Instant::now();
            assert_eq!(
                look_up(name).await,
                Some((0, Some([192, 0, 2, 7]))),
                "{name}"
            );
            slow += u32::from(start.elapsed() > Duration::from_secs(1));
        }
        assert!(slow <= 1, "{slow}");
        drop(silent);
        telio.stop().await;
    }

    #[tokio::test]
    async fn devices_are_found_by_their_names() {
        const OK: u8 = 0;
        const UNKNOWN: u8 = 3;
        const REFUSED: u8 = 5;
        let _route = ROUTE.lock().await;
        let keys = Keys::new();
        let mut telio = Telio::new(|| {}, None).unwrap();
        let settings = Settings {
            top_level_domain: "home".into(),
            ..Default::default()
        };
        let tunnel = Tunnel::Neptun("names0".into());
        let features = settings.features();
        telio.start(&keys.0[0], &features, tunnel).await.unwrap();
        ip("addr add 100.64.1.1/32 dev names0");
        ip("link set names0 up");
        ip("route add 100.64.0.0/10 dev names0");
        let names = Names {
            domain: "home".into(),
            upstream: vec![],
        };
        let mut mesh = keys.mesh(&[&[], &[]]);
        telio.apply(&mesh, Some(&names)).await.unwrap();

        for (name, ip) in [
            ("n1.home", [100, 64, 1, 1]),
            ("n2.home", [100, 64, 1, 2]),
            ("N3.Home", [100, 64, 1, 3]),
            ("photos.n2.home", [100, 64, 1, 2]),
        ] {
            assert_eq!(look_up(name).await, Some((OK, Some(ip))), "{name}");
        }
        for name in ["n4.home", "a.photos.n2.home", "home"] {
            let answer = look_up(name).await.unwrap();
            assert_eq!(answer.1, None, "{name}");
        }
        assert_eq!(look_up("n4.home").await.unwrap().0, UNKNOWN);
        // Nobody to ask, so it has to say so at once
        for name in ["example.com", "n2.nord", "n2"] {
            assert_eq!(look_up(name).await, Some((REFUSED, None)), "{name}");
        }

        // All that the hub allows, as libtelio refuses the whole mesh because of one bad name
        for name in ["ab--c", "7", "nord", &"x".repeat(63)] {
            mesh.peers[1].node.name = name.into();
            telio.apply(&mesh, Some(&names)).await.unwrap();
            let found = look_up(&format!("{name}.home")).await;
            assert_eq!(found, Some((OK, Some([100, 64, 1, 3]))), "{name}");
        }
        // What older hubs allowed
        for name in ["-a", "a-", "-", "xn--a"] {
            mesh.peers[1].node.name = name.into();
            telio.apply(&mesh, Some(&names)).await.unwrap();
        }

        mesh.peers.remove(1);
        telio.apply(&mesh, Some(&names)).await.unwrap();
        assert_eq!(look_up("n3.home").await, Some((UNKNOWN, None)));
        telio.apply(&mesh, None).await.unwrap();
        assert_eq!(look_up("n2.home").await, None, "off");
        telio.apply(&mesh, Some(&names)).await.unwrap();
        assert_eq!(look_up("n2.home").await, Some((OK, Some([100, 64, 1, 2]))));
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
        telio
            .apply(&keys.mesh(&[&[ONE], &[TWO]]), None)
            .await
            .unwrap();
        assert_eq!(telio.failure().await, None);

        // Not by `apply`, which prevents it
        let exchanged = convert::config(&keys.mesh(&[&[TWO], &[ONE]]), None);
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
        telio
            .apply(&keys.mesh(&[&[TWO], &[ONE]]), None)
            .await
            .unwrap();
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
            telio.apply(&mesh, None).await.unwrap();
            let off = telio.call(|w| w.device().unwrap().set_config(&None));
            off.await.unwrap().unwrap();
        }
        telio.apply(&mesh, None).await.unwrap();
        // Failures count after a second
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(telio.failure().await, None);
        assert_eq!(telio.links().await.unwrap().peers.len(), 2);
        telio.stop().await;
    }
}
