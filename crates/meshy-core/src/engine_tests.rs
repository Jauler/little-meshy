use std::sync::Mutex;

use serde_json::json;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::*;
use crate::config::tests::{net, network, route, secret};
use crate::os::{Gateway, NameServer, Networks};
use crate::traffic::Bytes;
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
    /// What the transport says until its next start
    failure: Option<String>,
    /// Then it says it again right after each start
    fails_again: bool,
    tunnels: u32,
    /// What the transport and the system were told about names last
    names: Option<Names>,
    name_server: Option<NameServer>,
}

#[derive(Clone, Default)]
pub struct Fake(Arc<Mutex<World>>);

impl Fake {
    /// What it always says about networks
    pub const NETWORKS: Networks = Networks {
        hidden: vec![],
        gateway: Some(Gateway {
            unknown: vec![],
            problem: None,
        }),
    };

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
    pub fn log(&self) -> Vec<String> {
        self.with(|w| std::mem::take(&mut w.log))
    }

    pub fn fail(&self, calls: &[&'static str]) {
        self.with(|w| w.failing = calls.to_vec());
    }

    /// The transport counts this much more for a peer
    pub fn carry(&self, n: u8, sent: u64, received: u64) {
        self.with(|w| {
            let counter = w.links.counters.entry(secret(n).public()).or_default();
            *counter = counter.plus(Bytes { sent, received });
        });
    }

    pub fn link(&self, n: u8, link: Link) {
        let endpoint = (link == Link::Direct).then(|| "192.0.2.9:1".parse().unwrap());
        let key = secret(n).public();
        self.with(|w| {
            w.links.counters.entry(key).or_default();
            w.links.peers.retain(|p| p.key != key);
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
    async fn start(&mut self, _: &SecretKey, features: &Value, tunnel: u32) -> Result<(), Cause> {
        let bad = features["bad"].as_bool().unwrap_or(false);
        let marked = features["mark"].as_str().unwrap_or_default();
        self.call("start", format!(" {tunnel}{marked}"))?;
        if bad {
            return Err("bad features".into());
        }
        self.with(|w| w.failure = w.fails_again.then(|| "broken".into()));
        Ok(())
    }
    async fn replace_tunnel(&mut self, tunnel: u32) -> Result<(), Cause> {
        self.call("replace", format!(" {tunnel}"))
    }
    async fn apply(&mut self, mesh: &Mesh, names: Option<&Names>) -> Result<(), Cause> {
        self.with(|w| w.names = names.cloned());
        let peers: Vec<_> = mesh.peers.iter().map(|p| p.node.name.as_str()).collect();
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
    async fn failure(&mut self) -> Option<String> {
        self.with(|w| w.failure.clone())
    }
    async fn stop(&mut self) {
        self.call("stop", String::new()).unwrap();
    }
}

impl Os for Fake {
    type Tunnel = u32;
    const ALL_LOOKUPS: bool = true;
    async fn open(&mut self, _: &OsState) -> Result<u32, Cause> {
        self.with(|w| w.tunnels += 1);
        self.call("open", String::new())?;
        self.with(|w| w.disturbed = true);
        Ok(self.with(|w| w.tunnels))
    }
    async fn apply(&mut self, wanted: &OsState) -> Result<Applied<u32>, Cause> {
        self.with(|w| w.name_server = wanted.name_server.clone());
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
    fn networks(&self) -> Networks {
        Self::NETWORKS.clone()
    }
}

pub fn spawn() -> (Handle, Fake, JoinHandle<()>) {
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

async fn request(handle: &Handle, own: u8, nodes: &[u8]) -> Result<Vec<String>, Stopped> {
    request_with(handle, own, nodes, json!({})).await
}

async fn request_with(
    handle: &Handle,
    own: u8,
    nodes: &[u8],
    features: Value,
) -> Result<Vec<String>, Stopped> {
    let mesh = network(nodes).mesh_for(&secret(own).public()).unwrap();
    let settings = Settings {
        extra: serde_json::from_value(features).unwrap(),
        ..Default::default()
    };
    handle.request(secret(own), mesh, &settings).await
}

async fn started(nodes: &[u8]) -> (Handle, Fake, JoinHandle<()>) {
    let (handle, fake, task) = spawn();
    let problems = request(&handle, 1, nodes).await.unwrap();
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
async fn the_status_has_the_networks_that_can_be_used() {
    let (handle, _fake, _task) = spawn();
    let mut network = network(&[1, 2]);
    network.routes = vec![
        route("192.168.1.0/24", 2, None),
        route("8.8.8.0/24", 2, None),
        route("10.0.0.0/8", 1, None),
    ];
    let mesh = network.mesh_for(&secret(1).public()).unwrap();
    let settings = Settings::default();
    handle.request(secret(1), mesh, &settings).await.unwrap();
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(status.peers[0].networks, [net("192.168.1.0/24")]);
    assert_eq!(status.gateway_to[0].network, net("10.0.0.0/8"));
    assert_eq!(status.gateway_to[0].from, [status.peers[0].ip]);
    assert_eq!(status.networks, Fake::NETWORKS);
}

#[tokio::test(start_paused = true)]
async fn nothing_happens_when_everything_matches() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    ticks(10).await;
    handle.wake(Trigger::OsChanged);
    request(&handle, 1, &[1, 2]).await.unwrap();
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
    request(&handle, 1, &[1, 3]).await.unwrap();
    assert_eq!(fake.log(), ["mesh n3"]);
}

#[tokio::test(start_paused = true)]
async fn a_new_key_starts_again() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    request(&handle, 2, &[1, 2]).await.unwrap();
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
async fn others_can_follow_the_connections() {
    let (handle, fake, task) = started(&[1, 2]).await;
    let mut seen = handle.seen();
    assert_eq!(*seen.borrow_and_update(), Seen::default());
    fake.with(|w| w.links.relay_connected = true);
    handle.wake(Trigger::LinksChanged);
    settle().await;
    assert!(seen.borrow_and_update().links.relay_connected);
    ticks(3).await;
    assert!(!seen.has_changed().unwrap(), "only changes are told");
    handle.wake(Trigger::NetworkChanged);
    settle().await;
    assert_eq!(seen.borrow_and_update().moves, 1);
    handle.stop();
    task.await.unwrap();
    assert!(seen.changed().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn failed_steps_are_retried_and_do_not_block_others() {
    let (handle, fake, _task) = spawn();
    fake.fail(&["mesh", "links"]);
    let problems = request(&handle, 1, &[1, 2]).await.unwrap();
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
    let problems = request(&handle, 1, &[1, 2]).await.unwrap();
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

const RESTART: [&str; 2] = ["stop", "close"];

/// The numbers of the tunnels it was started with
fn starts(fake: &Fake) -> Vec<String> {
    let log = fake.log().into_iter();
    log.filter_map(|l| l.strip_prefix("start ").map(String::from))
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_failed_transport_is_started_again_at_once() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    fake.with(|w| w.failure = Some("broken".into()));
    handle.wake(Trigger::LinksChanged);
    settle().await;
    let log = fake.log();
    assert_eq!(log[..2], RESTART);
    assert_eq!(
        log[2..],
        ["open", "start 2", "mesh n2", "system 100.64.1.1"]
    );
    let status = handle.status().await.unwrap().unwrap();
    assert!(status.problems.is_empty(), "{:?}", status.problems);
    ticks(300).await;
    assert!(fake.log().is_empty(), "once is enough");
}

#[tokio::test(start_paused = true)]
async fn a_lost_event_about_a_failure_only_costs_a_tick() {
    let (_handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    fake.with(|w| w.failure = Some("broken".into()));
    ticks(1).await;
    assert_eq!(starts(&fake), ["2"]);
}

#[tokio::test(start_paused = true)]
async fn a_transport_that_keeps_failing_is_started_less_and_less_often() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    fake.with(|w| (w.failure, w.fails_again) = (Some("broken".into()), true));
    fake.with(|w| w.links.relay_connected = true);
    let mut pauses = vec![];
    let mut last = Instant::now();
    while pauses.len() < 9 {
        assert!(
            last.elapsed() < LONGEST_PAUSE * 2,
            "no more after {pauses:?}"
        );
        ticks(1).await;
        if !starts(&fake).is_empty() {
            pauses.push(last.elapsed().as_secs());
            last = Instant::now();
        }
    }
    // They are noticed at a tick, and the pauses are counted from then
    assert_eq!(pauses, [5, 15, 25, 45, 85, 165, 305, 305, 305]);

    // Everything else goes on until then
    ticks(1).await;
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(status.problems, ["the transport failed: broken"]);
    assert!(status.relay_connected, "some of it may still work");
    fake.with(|w| w.disturbed = true);
    ticks(1).await;
    assert_eq!(fake.log(), ["system 100.64.1.1"]);
    fake.fail(&["links"]);
    ticks(1).await;
    let status = handle.status().await.unwrap().unwrap();
    assert!(!status.relay_connected, "no old news");

    // The same request changes nothing, another one may help
    fake.fail(&[]);
    request(&handle, 1, &[1, 2]).await.unwrap();
    assert!(fake.log().is_empty());
    fake.with(|w| w.fails_again = false);
    let problems = request(&handle, 1, &[1, 3]).await.unwrap();
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(starts(&fake).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn failures_far_apart_do_not_count_together() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    for (pause, restarts) in [(1, 1), (1, 0), (2, 1), (125, 1)] {
        ticks(pause).await;
        fake.log();
        fake.with(|w| w.failure = Some("broken".into()));
        handle.wake(Trigger::LinksChanged);
        settle().await;
        assert_eq!(starts(&fake).len(), restarts, "after {pause} ticks");
    }
}

#[tokio::test(start_paused = true)]
async fn a_restart_that_does_not_work_is_tried_less_and_less_often() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    fake.with(|w| w.failure = Some("broken".into()));
    fake.fail(&["start"]);
    handle.wake(Trigger::LinksChanged);
    settle().await;
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(status.problems, ["can't start the tunnel: start failed"]);
    assert_eq!(status.tunnel, None);
    assert_eq!(starts(&fake), ["2"]);
    ticks(1).await;
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(status.problems, ["can't start the tunnel: start failed"]);
    assert!(fake.log().is_empty(), "too early");
    ticks(1).await;
    assert_eq!(starts(&fake), ["3"]);
    ticks(3).await;
    assert!(fake.log().is_empty(), "twice as long");
    fake.fail(&[]);
    ticks(1).await;
    assert_eq!(starts(&fake), ["4"]);
    let status = handle.status().await.unwrap().unwrap();
    assert!(status.problems.is_empty());

    // Leaving and joining begins without a pause
    fake.with(|w| w.failure = Some("broken".into()));
    ticks(1).await;
    assert!(fake.log().is_empty());
    handle.forget().await.unwrap();
    request(&handle, 1, &[1, 2]).await.unwrap();
    assert_eq!(starts(&fake), ["5"]);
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

    fake.link(4, Link::Relay);
    handle.wake(Trigger::LinksChanged);
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(status.peers[2].link, Link::Relay);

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
    let error = request(&handle, 1, &[1, 2]).await;
    assert_eq!(error, Err(Stopped));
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

#[tokio::test(start_paused = true)]
async fn changed_features_need_a_new_tunnel() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    let features = json!({"mark": "a"});
    let problems = request_with(&handle, 1, &[1, 2], features.clone()).await;
    assert!(problems.unwrap().is_empty());
    let all = [
        "stop",
        "close",
        "open",
        "start 2a",
        "mesh n2",
        "system 100.64.1.1",
    ];
    assert_eq!(fake.log(), all);
    let again = request_with(&handle, 1, &[1, 3], features).await;
    assert!(again.unwrap().is_empty());
    assert_eq!(fake.log(), ["mesh n3"], "the same features change nothing");
}

#[tokio::test(start_paused = true)]
async fn features_that_do_not_work_are_replaced_by_the_last_ones() {
    let (handle, fake, _task) = spawn();
    let good = json!({"mark": "good"});
    request_with(&handle, 1, &[1, 2], good.clone())
        .await
        .unwrap();
    fake.log();
    let bad = json!({"bad": true, "mark": "bad"});
    let problems = request_with(&handle, 1, &[1, 2], bad.clone())
        .await
        .unwrap();
    assert_eq!(problems, ["can't use the new settings: bad features"]);
    let starts = |log: Vec<String>| {
        let starts = log.into_iter().filter(|l| l.starts_with("start"));
        starts.collect::<Vec<_>>()
    };
    assert_eq!(starts(fake.log()), ["start 2bad", "start 3good"]);
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(status.settings_problem.as_deref(), Some("bad features"));
    assert_eq!(status.tunnel.as_deref(), Some("fake"));

    ticks(3).await;
    assert!(fake.log().is_empty(), "the bad ones aren't tried again");
    request_with(&handle, 2, &[1, 2], bad.clone())
        .await
        .unwrap();
    assert_eq!(starts(fake.log()), ["start 4good"], "not even then");
    fake.fail(&["start"]);
    let problems = request_with(&handle, 1, &[1, 2], bad).await.unwrap();
    assert_eq!(problems, ["can't start the tunnel: start failed"]);
    fake.fail(&[]);
    fake.log();
    let problems = request_with(&handle, 1, &[1, 2], good).await.unwrap();
    assert!(problems.is_empty());
    assert_eq!(starts(fake.log()), ["start 6good"]);
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(status.settings_problem, None);
}

#[tokio::test(start_paused = true)]
async fn devices_are_found_by_name_unless_it_is_turned_off() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    let told = || fake.with(|w| (w.names.clone(), w.name_server.clone()));
    let domain = || async { handle.status().await.unwrap().unwrap().top_level_domain };
    let set = |settings: Settings| {
        let mesh = network(&[1, 2]).mesh_for(&secret(1).public()).unwrap();
        let handle = &handle;
        async move { handle.request(secret(1), mesh, &settings).await.unwrap() }
    };
    let wanted = |domain: &str, upstream: &[[u8; 4]]| {
        let names = Names {
            domain: domain.into(),
            upstream: upstream.iter().map(|ip| (*ip).into()).collect(),
        };
        let server = NameServer {
            ip: crate::config::DNS_IP,
            domain: domain.into(),
        };
        (Some(names), Some(server))
    };
    assert_eq!(told(), wanted("meshy", &[[1, 1, 1, 1], [1, 0, 0, 1]]));
    assert_eq!(domain().await.as_deref(), Some("meshy"));
    fake.log();

    let mut settings = Settings {
        dns_servers: vec![[9, 9, 9, 9].into()],
        ..Default::default()
    };
    assert!(set(settings.clone()).await.is_empty());
    assert_eq!(told(), wanted("meshy", &[[9, 9, 9, 9]]));
    assert_eq!(fake.log(), ["mesh n2"], "no new tunnel");

    settings.names = false;
    assert!(set(settings.clone()).await.is_empty());
    assert_eq!(told(), (None, None));
    assert_eq!(domain().await, None);
    assert_eq!(fake.log(), ["mesh n2"], "no new tunnel");

    settings.names = true;
    settings.top_level_domain = "home".into();
    assert!(set(settings.clone()).await.is_empty());
    assert_eq!(told(), wanted("home", &[[9, 9, 9, 9]]));
    assert!(fake.log().contains(&"start 2".into()));

    // The transport still has the last one, so the system has to have it too
    settings.top_level_domain = "bad".into();
    settings.extra = serde_json::from_value(json!({"bad": true})).unwrap();
    assert_eq!(set(settings).await.len(), 1);
    assert_eq!(told(), wanted("home", &[[9, 9, 9, 9]]));

    // libtelio starts with this one, but then it would refuse the mesh
    let settings = Settings {
        top_level_domain: "xn--a".into(),
        ..Default::default()
    };
    assert!(set(settings).await.is_empty());
    assert_eq!(told(), (None, None));
    assert_eq!(domain().await, None);

    // Not even the features say what the names end with
    request_with(&handle, 1, &[1, 2], json!({"dns": null}))
        .await
        .unwrap();
    assert_eq!(told(), (None, None));
}

#[tokio::test(start_paused = true)]
async fn without_any_working_features_the_defaults_are_used() {
    let (handle, fake, _task) = spawn();
    let bad = json!({"bad": true, "mark": "bad"});
    let problems = request_with(&handle, 1, &[1, 2], bad.clone())
        .await
        .unwrap();
    assert_eq!(problems, ["can't use the new settings: bad features"]);
    assert!(fake.log().contains(&"start 2".into()));

    // When nothing starts, the features aren't to blame
    let (handle, fake, _task) = spawn();
    fake.fail(&["start"]);
    let problems = request_with(&handle, 1, &[1, 2], bad).await.unwrap();
    assert_eq!(problems, ["can't start the tunnel: start failed"]);
    let status = handle.status().await.unwrap().unwrap();
    assert_eq!(status.settings_problem, None);
}

#[tokio::test(start_paused = true)]
async fn a_forgotten_network_is_taken_down() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    fake.log();
    handle.forget().await.unwrap();
    assert_eq!(fake.log(), ["stop", "close"]);
    ticks(2).await;
    assert!(fake.log().is_empty());
    assert_eq!(handle.status().await.unwrap(), None);
    request(&handle, 1, &[1, 2]).await.unwrap();
    assert!(fake.log().contains(&"start 2".into()));
}

#[tokio::test(start_paused = true)]
async fn quiet_peers_are_not_called_offline() {
    let (handle, fake, _task) = started(&[1, 2, 3]).await;
    fake.link(2, Link::Offline);
    fake.link(3, Link::Direct);
    let links = || async {
        let status = handle.status().await.unwrap().unwrap();
        [status.peers[0].link, status.peers[1].link]
    };
    assert_eq!(links().await, [Link::Offline, Link::Direct], "no relay");
    fake.with(|w| w.links.relay_connected = true);
    assert_eq!(links().await, [Link::Idle, Link::Direct]);

    // With keepalives through the relay, one that is on would be connected
    let keepalive = json!({"wireguard": {"persistent_keepalive": {"proxying": 25}}});
    request_with(&handle, 1, &[1, 2, 3], keepalive)
        .await
        .unwrap();
    assert_eq!(links().await, [Link::Offline, Link::Direct]);
}

#[tokio::test(start_paused = true)]
async fn a_permanent_path_to_one_peer_needs_no_new_tunnel() {
    let (handle, fake, _task) = started(&[1, 2, 3]).await;
    fake.link(2, Link::Offline);
    fake.link(3, Link::Offline);
    fake.with(|w| w.links.relay_connected = true);
    fake.log();

    let mut mesh = network(&[1, 2, 3]).mesh_for(&secret(1).public()).unwrap();
    mesh.peers[0].direct = Direct::Always;
    let settings = Settings::default();
    let problems = handle.request(secret(1), mesh, &settings).await.unwrap();
    assert!(problems.is_empty());
    assert_eq!(fake.log(), ["mesh n2,n3"]);

    // It has keepalives, so if it was on, it would be connected
    let status = handle.status().await.unwrap().unwrap();
    let links = [status.peers[0].link, status.peers[1].link];
    assert_eq!(links, [Link::Offline, Link::Idle]);
}

#[tokio::test(start_paused = true)]
async fn traffic_is_counted_for_the_path_in_use() {
    let (handle, fake, _task) = started(&[1, 2]).await;
    let traffic = || async { handle.traffic().await.unwrap().unwrap() };
    let bytes = |sent, received| Bytes { sent, received };
    fake.link(2, Link::Relay);
    fake.carry(2, 10, 20);
    ticks(1).await;
    fake.carry(2, 1, 2);
    fake.link(2, Link::Direct);
    handle.wake(Trigger::LinksChanged);
    settle().await;
    fake.carry(2, 5_000, 0);
    let first = traffic().await;
    assert_eq!(first.peers.len(), 1);
    assert_eq!(first.peers[0].link, Link::Direct);
    assert_eq!(first.peers[0].relayed, bytes(11, 22));
    assert_eq!(first.peers[0].direct, bytes(5_000, 0));
    ticks(3).await;
    assert!(traffic().await.peers[0].peak.sent > 300);

    // The counters start over with the transport, the totals don't
    fake.with(|w| w.links.counters.clear());
    fake.carry(2, 6_000, 0);
    let features = json!({"mark": " b"});
    request_with(&handle, 1, &[1, 2], features).await.unwrap();
    let second = traffic().await;
    assert_eq!(second.run, first.run);
    assert_eq!(second.peers[0].relayed, bytes(6_011, 22));

    fake.fail(&["links"]);
    assert_eq!(traffic().await.peers[0].relayed, bytes(6_011, 22));
    handle.forget().await.unwrap();
    assert_eq!(handle.traffic().await.unwrap(), None);
}

#[test]
fn speed_is_measured_over_many_readings() {
    let features = |wireguard_poll_ms| {
        let settings = Settings {
            wireguard_poll_ms,
            ..Default::default()
        };
        settings.features()
    };
    assert_eq!(speed_window(&features(100)), Duration::from_secs(10));
    assert_eq!(speed_window(&features(5000)), Duration::from_secs(50));
    assert_eq!(speed_window(&Value::Null), Duration::from_secs(10));
}
