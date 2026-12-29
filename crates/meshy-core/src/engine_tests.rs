use std::sync::Mutex;

use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::*;
use crate::config::tests::{network, secret};
use crate::status::Link;
use crate::transport::Peer;

/// The world around the engine: records what it does, and fails where a test asks it to
#[derive(Default)]
struct World {
    log: Vec<String>,
    /// Calls that fail, by name
    failing: Vec<&'static str>,
    /// Something outside changed the system
    disturbed: bool,
    replace_tunnel: bool,
    links: Links,
    tunnels: u32,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<World>>);

impl Fake {
    fn with<R>(&self, f: impl FnOnce(&mut World) -> R) -> R {
        f(&mut self.0.lock().unwrap())
    }

    fn call(&self, name: &'static str, detail: String) -> Result<(), Cause> {
        self.with(|w| {
            w.log.push(format!("{name}{detail}"));
            if w.failing.contains(&name) {
                return Err(format!("{name} failed").into());
            }
            Ok(())
        })
    }

    /// What happened since the last call
    fn log(&self) -> Vec<String> {
        self.with(|w| std::mem::take(&mut w.log))
    }

    fn fail(&self, calls: &[&'static str]) {
        self.with(|w| w.failing = calls.to_vec());
    }

    fn link(&self, n: u8, link: Link) {
        let endpoint = (link == Link::Direct).then(|| "192.0.2.9:1".parse().unwrap());
        let key = secret(n).public();
        self.with(|w| {
            w.links.peers.push(Peer {
                key,
                link,
                endpoint,
            })
        });
    }
}

impl Transport for Fake {
    type Tunnel = u32;
    async fn start(&mut self, _: &SecretKey, tunnel: u32) -> Result<(), Cause> {
        self.call("start", format!(" {tunnel}"))
    }
    async fn replace_tunnel(&mut self, tunnel: u32) -> Result<(), Cause> {
        self.call("replace", format!(" {tunnel}"))
    }
    async fn apply(&mut self, mesh: &Mesh) -> Result<(), Cause> {
        let peers: Vec<_> = mesh.peers.iter().map(|p| p.name.as_str()).collect();
        self.call("mesh", format!(" {}", peers.join(",")))
    }
    async fn links(&mut self) -> Result<Links, Cause> {
        if self.with(|w| w.failing.contains(&"links")) {
            return Err("links failed".into());
        }
        Ok(self.with(|w| w.links.clone()))
    }
    async fn network_changed(&mut self) -> Result<(), Cause> {
        self.call("reconnect", String::new())
    }
    async fn stop(&mut self) {
        self.call("stop", String::new()).unwrap();
    }
}

impl Os for Fake {
    type Tunnel = u32;
    async fn open(&mut self, _: &OsState) -> Result<u32, Cause> {
        self.with(|w| w.tunnels += 1);
        self.call("open", String::new())?;
        self.with(|w| w.disturbed = true);
        Ok(self.with(|w| w.tunnels))
    }
    async fn apply(&mut self, wanted: &OsState) -> Result<Applied<u32>, Cause> {
        if !self.with(|w| w.disturbed) {
            return Ok(Applied::Unchanged);
        }
        self.call("system", format!(" {}", wanted.address))?;
        Ok(self.with(|w| {
            w.disturbed = false;
            if std::mem::take(&mut w.replace_tunnel) {
                w.tunnels += 1;
                return Applied::NewTunnel(w.tunnels);
            }
            Applied::Changed
        }))
    }
    async fn close(&mut self) {
        self.call("close", String::new()).unwrap();
    }
    fn describe(&self) -> String {
        "fake".into()
    }
}

fn spawn() -> (Handle, Fake, JoinHandle<()>) {
    // Formats every log line, so a broken one fails here
    let _ = tracing::subscriber::set_global_default(Discard);
    let (handle, inbox) = queue();
    let fake = Fake::default();
    let task = tokio::spawn(run(inbox, fake.clone(), fake.clone()));
    (handle, fake, task)
}

/// Accepts all logging, so that its arguments are evaluated
struct Discard;
impl tracing::Subscriber for Discard {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        event.record(
            &mut |_: &tracing::field::Field, value: &dyn std::fmt::Debug| {
                let _ = format!("{value:?}");
            },
        );
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

async fn started(nodes: &[u8]) -> (Handle, Fake, JoinHandle<()>) {
    let (handle, fake, task) = spawn();
    let problems = handle.request(secret(1), &network(nodes)).await.unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    (handle, fake, task)
}

/// Lets the engine handle everything that is queued
async fn settle() {
    sleep(Duration::from_millis(1)).await;
}

/// Lets this many ticks pass, and the engine handle them
async fn ticks(n: u32) {
    sleep(TICK * n).await;
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn a_request_brings_everything_up_in_order() {
    let (_handle, fake, _task) = started(&[1, 2, 3]).await;
    assert_eq!(
        fake.log(),
        ["open", "start 1", "mesh n2,n3", "system 100.64.1.1"]
    );
}

#[tokio::test(start_paused = true)]
async fn nothing_happens_when_everything_matches() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    ticks(10).await;
    handle.wake(Trigger::OsChanged);
    handle.request(secret(1), &network(&[1, 2])).await.unwrap();
    assert!(fake.log().is_empty());
}

#[tokio::test(start_paused = true)]
async fn nothing_happens_before_a_request() {
    let (handle, fake, _task) = spawn();
    handle.wake(Trigger::NetworkChanged);
    settle().await;
    assert!(fake.log().is_empty());
    assert_eq!(handle.status().await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn a_changed_network_only_updates_the_mesh() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    handle.request(secret(1), &network(&[1, 3])).await.unwrap();
    assert_eq!(fake.log(), ["mesh n3"]);
}

#[tokio::test(start_paused = true)]
async fn a_network_without_this_node_is_refused_and_the_old_one_stays() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    let error = handle.request(secret(1), &network(&[2, 3])).await;
    assert!(matches!(error, Err(RequestError::NotListed(_))));
    assert!(fake.log().is_empty());
    assert_eq!(handle.status().await.unwrap().unwrap().peers[0].name, "n2");
}

#[tokio::test(start_paused = true)]
async fn a_new_key_starts_again() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    handle.request(secret(2), &network(&[1, 2])).await.unwrap();
    assert_eq!(
        fake.log(),
        [
            "stop",
            "close",
            "open",
            "start 2",
            "mesh n1",
            "system 100.64.1.2"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn outside_changes_are_fixed_at_once_when_reported() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    fake.with(|w| w.disturbed = true);
    handle.wake(Trigger::OsChanged);
    settle().await;
    assert_eq!(fake.log(), ["system 100.64.1.1"]);
}

#[tokio::test(start_paused = true)]
async fn outside_changes_are_fixed_on_the_next_tick_otherwise() {
    let (_handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    fake.with(|w| w.disturbed = true);
    ticks(1).await;
    assert_eq!(fake.log(), ["system 100.64.1.1"]);
}

#[tokio::test(start_paused = true)]
async fn repeated_changes_are_merged() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    for _ in 0..100 {
        handle.wake(Trigger::NetworkChanged);
    }
    settle().await;
    assert_eq!(fake.log(), ["reconnect"]);
    handle.wake(Trigger::NetworkChanged);
    settle().await;
    assert_eq!(fake.log(), ["reconnect"], "later ones still count");
}

#[tokio::test(start_paused = true)]
async fn failed_steps_are_retried_and_do_not_block_others() {
    let (handle, fake, _task) = spawn();
    fake.fail(&["mesh", "links"]);
    let problems = handle.request(secret(1), &network(&[1, 2])).await.unwrap();
    assert_eq!(
        problems,
        [
            "can't configure the mesh: mesh failed",
            "can't read the connections: links failed"
        ]
    );
    assert!(fake.log().contains(&"system 100.64.1.1".into()));
    assert_eq!(handle.status().await.unwrap().unwrap().problems, problems);

    ticks(1).await;
    assert_eq!(fake.log(), ["mesh n2"], "tried again");
    fake.fail(&[]);
    ticks(1).await;
    assert_eq!(fake.log(), ["mesh n2"], "worked this time");
    ticks(3).await;
    assert!(fake.log().is_empty(), "and isn't repeated");
    assert!(handle.status().await.unwrap().unwrap().problems.is_empty());
}

#[tokio::test(start_paused = true)]
async fn system_and_reconnect_failures_are_reported() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.fail(&["system", "reconnect"]);
    fake.with(|w| w.disturbed = true);
    handle.wake(Trigger::NetworkChanged);
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(
        status.problems,
        [
            "can't set up the system: system failed",
            "can't reconnect: reconnect failed"
        ]
    );
    fake.fail(&[]);
    fake.log();
    ticks(1).await;
    assert_eq!(fake.log(), ["system 100.64.1.1", "reconnect"], "retried");
    ticks(1).await;
    assert!(fake.log().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_failed_start_is_cleaned_up_and_retried() {
    let (handle, fake, _task) = spawn();
    fake.fail(&["start"]);
    let problems = handle.request(secret(1), &network(&[1, 2])).await.unwrap();
    assert_eq!(problems, ["can't start the tunnel: start failed"]);
    assert_eq!(fake.log(), ["open", "start 1", "stop", "close"]);
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(status.tunnel, None);
    assert_eq!(status.peers[0].link, Link::Offline);

    fake.fail(&["open"]);
    ticks(1).await;
    assert_eq!(fake.log(), ["open"], "there is nothing to clean up yet");
    fake.fail(&[]);
    ticks(1).await;
    assert_eq!(
        fake.log(),
        ["open", "start 3", "mesh n2", "system 100.64.1.1"]
    );
}

#[tokio::test(start_paused = true)]
async fn the_transport_follows_a_replaced_tunnel() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    fake.with(|w| (w.disturbed, w.replace_tunnel) = (true, true));
    handle.wake(Trigger::OsChanged);
    settle().await;
    assert_eq!(fake.log(), ["system 100.64.1.1", "replace 2"]);
}

#[tokio::test(start_paused = true)]
async fn everything_starts_again_when_the_tunnel_cannot_be_replaced() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    fake.fail(&["replace"]);
    fake.with(|w| (w.disturbed, w.replace_tunnel) = (true, true));
    handle.wake(Trigger::OsChanged);
    settle().await;
    assert_eq!(
        fake.log(),
        ["system 100.64.1.1", "replace 2", "stop", "close"]
    );
    ticks(1).await;
    assert_eq!(
        fake.log(),
        ["open", "start 3", "mesh n2", "system 100.64.1.1"]
    );
}

#[tokio::test(start_paused = true)]
async fn status_shows_the_current_connections() {
    let (handle, fake, _task) = started(&[1, 2, 3, 4]).await;
    fake.with(|w| w.links.relay_connected = true);
    fake.link(2, Link::Direct);
    fake.link(3, Link::Relay);
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!((status.name.as_str(), status.relay_connected), ("n1", true));
    assert_eq!(status.tunnel.as_deref(), Some("fake"));
    let links: Vec<_> = status
        .peers
        .iter()
        .map(|p| (p.name.as_str(), p.link, p.endpoint.is_some()))
        .collect();
    assert_eq!(
        links,
        [
            ("n2", Link::Direct, true),
            ("n3", Link::Relay, false),
            ("n4", Link::Offline, false)
        ]
    );

    fake.link(4, Link::Connecting);
    handle.wake(Trigger::LinksChanged);
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(status.peers[2].link, Link::Connecting);

    fake.with(|w| w.links = Links::default());
    handle.wake(Trigger::LinksChanged);
    let status = handle.status().await.unwrap().unwrap();
    assert!(status.peers.iter().all(|p| p.link == Link::Offline));
}

#[tokio::test(start_paused = true)]
async fn stopping_takes_everything_down() {
    let (handle, fake, task) = started(&[1, 2]).await;
    fake.log();
    handle.stop();
    task.await.unwrap();
    assert_eq!(fake.log(), ["stop", "close"]);

    handle.stop();
    handle.wake(Trigger::OsChanged);
    assert_eq!(handle.status().await, Err(Stopped));
    let error = handle.request(secret(1), &network(&[1, 2])).await;
    assert_eq!(error, Err(RequestError::Stopped(Stopped)));
}

#[tokio::test(start_paused = true)]
async fn stopping_before_a_request_does_nothing() {
    let (handle, fake, task) = spawn();
    handle.stop();
    task.await.unwrap();
    assert!(fake.log().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_engine_stops_when_nobody_can_reach_it() {
    let (handle, fake, task) = started(&[1, 2]).await;
    fake.log();
    drop(handle);
    task.await.unwrap();
    assert_eq!(fake.log(), ["stop", "close"]);
}
