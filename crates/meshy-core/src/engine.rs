//! Keeps the network as it was requested.
//!
//! One task owns all state. Everything that happens reaches it as an event, and the
//! events that matter start a consolidation run: compare what is requested with what
//! is, and fix the differences. A run that fails is repeated on the next event or tick.

use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{interval_at, Instant, MissedTickBehavior};
use tracing::{debug, debug_span, info, trace, warn, Instrument};

use crate::config::{Direct, Mesh};
use crate::keys::SecretKey;
use crate::os::{Applied, Os, OsState};
use crate::settings::{problem_of_domain, Settings};
use crate::status::{Link, PeerStatus, Status};
use crate::traffic::{Meter, Traffic};
use crate::transport::{Links, Names, Transport};
use crate::Cause;

/// The safety net for changes that no event told us about
pub const TICK: Duration = Duration::from_secs(5);

/// The pause before a second restart of a transport that failed. Each further one is twice as
/// long. What made it fail may still be there, and a restart interrupts all connections.
const PAUSE: Duration = Duration::from_secs(10);
const LONGEST_PAUSE: Duration = Duration::from_secs(300);
/// After this time without a failure, the next one is taken as the first
const STEADY: Duration = Duration::from_secs(600);

/// What started a consolidation run
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Requested,
    /// Routes, addresses or similar changed
    OsChanged,
    /// The transport reported a change in its connections
    LinksChanged,
    /// The device moved to another network
    NetworkChanged,
    Tick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the engine has stopped")]
pub struct Stopped;

enum Event {
    /// Answered with the problems of the run it caused
    Request(Box<Wanted>, oneshot::Sender<Vec<String>>),
    Forget(oneshot::Sender<()>),
    Wake(Trigger),
    Status(oneshot::Sender<Option<Status>>),
    Traffic(oneshot::Sender<Option<Traffic>>),
    Stop,
}

/// What the engine tells about connections whenever they change
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen {
    pub links: Links,
    /// How often the device has moved to another network
    pub moves: u64,
}

/// Sends events to the engine. Cheap to clone.
#[derive(Clone)]
pub struct Handle {
    events: mpsc::UnboundedSender<Event>,
    /// Triggers that are queued already, one bit each
    queued: Arc<AtomicU8>,
    seen: watch::Receiver<Seen>,
}

/// The engine's end of the queue
pub struct Inbox {
    events: mpsc::UnboundedReceiver<Event>,
    queued: Arc<AtomicU8>,
    seen: watch::Sender<Seen>,
}

/// The queue exists before the engine, because the layers around core need a [`Handle`]
/// to report changes.
pub fn queue() -> (Handle, Inbox) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicU8::new(0));
    let (seen_sender, seen) = watch::channel(Seen::default());
    let handle = Handle {
        events: sender,
        queued: queued.clone(),
        seen,
    };
    let inbox = Inbox {
        events: receiver,
        queued,
        seen: seen_sender,
    };
    (handle, inbox)
}

fn bit(trigger: Trigger) -> u8 {
    1 << trigger as u8
}

impl Handle {
    /// Requests this network with these settings. Returns what couldn't be applied yet; the
    /// engine keeps trying.
    pub async fn request(
        &self,
        key: SecretKey,
        mesh: Mesh,
        settings: &Settings,
    ) -> Result<Vec<String>, Stopped> {
        let (reply, answer) = oneshot::channel();
        let wanted = Wanted {
            key,
            mesh,
            features: settings.features(),
            dns_servers: settings.names.then(|| settings.dns_servers.clone()),
        };
        self.send(Event::Request(Box::new(wanted), reply))?;
        answer.await.map_err(|_| Stopped)
    }

    /// Takes everything down and waits for another request
    pub async fn forget(&self) -> Result<(), Stopped> {
        let (reply, answer) = oneshot::channel();
        self.send(Event::Forget(reply))?;
        answer.await.map_err(|_| Stopped)
    }

    /// Nothing while no network was requested
    pub async fn status(&self) -> Result<Option<Status>, Stopped> {
        let (reply, answer) = oneshot::channel();
        self.send(Event::Status(reply))?;
        answer.await.map_err(|_| Stopped)
    }

    /// What was exchanged with the peers. Speeds are the highest since the last call.
    /// Nothing while no network was requested.
    pub async fn traffic(&self) -> Result<Option<Traffic>, Stopped> {
        let (reply, answer) = oneshot::channel();
        self.send(Event::Traffic(reply))?;
        answer.await.map_err(|_| Stopped)
    }

    /// Follows the connections. It ends with the engine.
    pub fn seen(&self) -> watch::Receiver<Seen> {
        self.seen.clone()
    }

    /// Reports a change. Never blocks, so it can be called from any thread. Changes of
    /// the same kind are merged until the engine gets to them.
    pub fn wake(&self, trigger: Trigger) {
        let before = self.queued.fetch_or(bit(trigger), Ordering::AcqRel);
        if before & bit(trigger) == 0 && self.send(Event::Wake(trigger)).is_err() {
            debug!(?trigger, "ignoring a change, the engine has stopped");
        }
    }

    /// Takes everything down. The engine's task ends when that's done.
    pub fn stop(&self) {
        if self.send(Event::Stop).is_err() {
            debug!("the engine has already stopped");
        }
    }

    fn send(&self, event: Event) -> Result<(), Stopped> {
        self.events.send(event).map_err(|_| Stopped)
    }
}

/// What was requested
#[derive(Clone, PartialEq)]
struct Wanted {
    key: SecretKey,
    mesh: Mesh,
    /// For the transport, see [`Settings::features`]
    features: Value,
    /// Who is asked for names that aren't ours. Nothing if devices have none.
    dns_servers: Option<Vec<Ipv4Addr>>,
}

/// Features the transport didn't start with
struct Refused {
    features: Value,
    reason: String,
    /// What it did start with
    instead: Value,
}

enum StartError {
    Tunnel(Cause),
    Transport(Cause),
}

/// A started transport
struct Running {
    key: SecretKey,
    features: Value,
    /// What the transport accepted last. It has no way to ask for it.
    applied: Option<Mesh>,
    /// Applied together with it
    names: Option<Names>,
    /// The device moved, and the transport hasn't been told successfully yet
    reconnect: bool,
    /// The transport said that it can't work any more
    failed: bool,
    links: Links,
}

/// When a transport that failed may start again
#[derive(Default)]
struct Restarts {
    in_a_row: u32,
    not_before: Option<Instant>,
    /// Why it's necessary
    problem: String,
}

impl Restarts {
    fn is_recent(&self, now: Instant) -> bool {
        let since = self.not_before.map(|t| now.saturating_duration_since(t));
        since.is_some_and(|since| since < STEADY)
    }

    /// The transport failed, or couldn't be started again
    fn failed(&mut self, problem: String, now: Instant) {
        if !self.is_recent(now) {
            self.in_a_row = 0;
        }
        let pause = match self.in_a_row {
            0 => Duration::ZERO,
            n => (PAUSE * 2u32.pow((n - 1).min(10))).min(LONGEST_PAUSE),
        };
        debug!(%problem, before = self.in_a_row, ?pause, "a restart is necessary");
        self.in_a_row += 1;
        self.not_before = Some(now + pause);
        self.problem = problem;
    }

    /// The problem, while it's too early
    fn waiting(&self, now: Instant) -> Option<String> {
        let is_early = self.not_before.is_some_and(|t| now < t);
        is_early.then(|| self.problem.clone())
    }
}

struct Engine<T, O> {
    transport: T,
    os: O,
    wanted: Option<Wanted>,
    running: Option<Running>,
    /// The last wanted features that worked
    good: Option<Value>,
    refused: Option<Refused>,
    problems: Vec<String>,
    restarts: Restarts,
    /// Outlives the transport, whose counters start over with it
    meter: Meter,
    seen: watch::Sender<Seen>,
}

/// Runs until [`Handle::stop`]
pub async fn run<T, O>(mut inbox: Inbox, transport: T, os: O)
where
    T: Transport<Tunnel = O::Tunnel>,
    O: Os,
{
    let mut engine = Engine {
        transport,
        os,
        wanted: None,
        running: None,
        good: None,
        refused: None,
        problems: vec![],
        restarts: Restarts::default(),
        meter: Meter::default(),
        seen: inbox.seen,
    };
    let mut tick = interval_at(Instant::now() + TICK, TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        let event = tokio::select! {
            event = inbox.events.recv() => event.unwrap_or(Event::Stop),
            _ = tick.tick() => Event::Wake(Trigger::Tick),
        };
        match event {
            Event::Request(mut wanted, reply) => {
                let bad = wanted.mesh.drop_bad_networks();
                if !bad.is_empty() {
                    warn!(?bad, "ignoring networks that aren't private");
                }
                debug!(mesh = ?wanted.mesh, "new network requested");
                let wanted = Some(*wanted);
                if engine.wanted != wanted {
                    // This may be what helps
                    engine.restarts = Restarts::default();
                }
                engine.wanted = wanted;
                engine.consolidate(Trigger::Requested).await;
                // Whoever asked may have gone
                let _ = reply.send(engine.problems.clone());
            }
            Event::Forget(reply) => {
                info!("leaving the network");
                engine.wanted = None;
                engine.halt().await;
                engine.problems.clear();
                engine.restarts = Restarts::default();
                engine.meter = Meter::default();
                let _ = reply.send(());
            }
            Event::Wake(trigger) => {
                // Cleared first, so a change during the run causes another one
                inbox.queued.fetch_and(!bit(trigger), Ordering::AcqRel);
                if trigger == Trigger::NetworkChanged {
                    engine.seen.send_modify(|seen| seen.moves += 1);
                }
                engine.consolidate(trigger).await;
            }
            Event::Status(reply) => {
                let _ = reply.send(engine.status().await);
            }
            Event::Traffic(reply) => {
                let _ = reply.send(engine.traffic().await);
            }
            Event::Stop => break,
        }
    }
    info!("stopping");
    engine.halt().await;
}

impl<T, O> Engine<T, O>
where
    T: Transport<Tunnel = O::Tunnel>,
    O: Os,
{
    async fn consolidate(&mut self, trigger: Trigger) {
        let Some(wanted) = self.wanted.clone() else {
            trace!(?trigger, "no network requested yet, nothing to do");
            return;
        };
        let mut problems = vec![];
        let span = debug_span!("consolidate", ?trigger);
        self.steps(trigger, &wanted, &mut problems)
            .instrument(span)
            .await;
        self.report(problems);
    }

    /// The steps don't depend on each other's success, except that everything needs a
    /// running transport.
    async fn steps(&mut self, trigger: Trigger, wanted: &Wanted, problems: &mut Vec<String>) {
        if self.running.as_ref().is_some_and(|r| r.key != wanted.key) {
            info!("the key changed, starting again");
            self.halt().await;
        }
        let refused = self.refused_of(wanted);
        let features = refused.map_or(&wanted.features, |r| &r.instead).clone();
        if self
            .running
            .as_ref()
            .is_some_and(|r| r.features != features)
        {
            info!("the features changed, starting a new tunnel");
            debug!(%features);
            self.halt().await;
        }
        self.check_transport().await;
        let now = Instant::now();
        if let Some(problem) = self.restarts.waiting(now) {
            trace!("too early for another restart");
            problems.push(problem);
            if self.running.is_none() {
                return;
            }
            // Some of it may still work, so it stays until then
        }
        let mut running = match self.running.take() {
            Some(running) => running,
            None => match self.launch(wanted).await {
                Ok(running) => running,
                Err(e) => {
                    let problem = format!("can't start the tunnel: {e}");
                    if self.restarts.is_recent(now) {
                        self.restarts.failed(problem.clone(), Instant::now());
                    }
                    return problems.push(problem);
                }
            },
        };
        if let Some(Refused { reason, .. }) = self.refused_of(wanted) {
            problems.push(format!("can't use the new settings: {reason}"));
        }
        running.reconnect |= trigger == Trigger::NetworkChanged;

        // With the features that are in use, which aren't always the wanted ones
        let names = Self::names(wanted, &running.features);
        let os_state = OsState::for_mesh(&wanted.mesh, names.as_ref());
        if let Err(e) = self.apply_mesh(&mut running, wanted, names).await {
            problems.push(format!("can't configure the mesh: {e}"));
        }
        match self.os.apply(&os_state).await {
            Ok(Applied::Unchanged) => trace!("the system is as wanted"),
            Ok(Applied::Changed) => debug!("the system differed and was changed"),
            Ok(Applied::NewTunnel(tunnel)) => {
                debug!("the system replaced the tunnel, moving the transport to it");
                if let Err(e) = self.transport.replace_tunnel(tunnel).await {
                    // The old tunnel is gone, so there's nothing to go back to
                    debug!(error = %e, "can't move to the new tunnel, stopping to start again");
                    self.take_down().await;
                    return problems.push(format!("can't replace the tunnel: {e}"));
                }
            }
            Err(e) => problems.push(format!("can't set up the system: {e}")),
        }
        if running.reconnect {
            info!("the network changed, connecting again");
            match self.transport.network_changed().await {
                Ok(()) => running.reconnect = false,
                Err(e) => problems.push(format!("can't reconnect: {e}")),
            }
        }
        if let Err(e) = self.refresh_links(&mut running).await {
            problems.push(format!("can't read the connections: {e}"));
            if running.failed {
                trace!("the transport failed, so there are none");
                self.changed_links(&mut running, Links::default());
            }
        }
        self.running = Some(running);
    }

    /// Stops a transport that can't work any more, unless that has to wait
    async fn check_transport(&mut self) {
        let Some(running) = &mut self.running else {
            return;
        };
        let Some(failure) = self.transport.failure().await else {
            return;
        };
        let now = Instant::now();
        if !running.failed {
            running.failed = true;
            let problem = format!("the transport failed: {failure}");
            self.restarts.failed(problem, now);
        }
        if self.restarts.waiting(now).is_none() {
            warn!(%failure, "the transport failed, starting it again");
            self.halt().await;
        }
    }

    fn refused_of(&self, wanted: &Wanted) -> Option<&Refused> {
        let refused = self.refused.as_ref();
        refused.filter(|r| r.features == wanted.features)
    }

    /// Without working features the device couldn't be reached, not even to correct them.
    /// So if it doesn't start with the wanted ones, others are tried.
    async fn launch(&mut self, wanted: &Wanted) -> Result<Running, Cause> {
        if let Some(refused) = self.refused_of(wanted) {
            let instead = refused.instead.clone();
            debug!("starting without the features that didn't work");
            return match self.start(wanted, &instead).await {
                Err(StartError::Tunnel(e) | StartError::Transport(e)) => Err(e),
                Ok(running) => Ok(running),
            };
        }
        let error = match self.start(wanted, &wanted.features).await {
            Ok(running) => {
                self.good = Some(wanted.features.clone());
                self.refused = None;
                return Ok(running);
            }
            Err(StartError::Tunnel(e)) => return Err(e),
            Err(StartError::Transport(e)) => e,
        };
        let others = [self.good.clone(), Some(Settings::default().features())];
        for other in others.into_iter().flatten() {
            if other == wanted.features {
                continue;
            }
            debug!(features = %other, "trying features that should work");
            if let Ok(running) = self.start(wanted, &other).await {
                self.refused = Some(Refused {
                    features: wanted.features.clone(),
                    reason: error.to_string(),
                    instead: other,
                });
                return Ok(running);
            }
        }
        // Then it's probably not because of the features
        Err(error)
    }

    async fn start(&mut self, wanted: &Wanted, features: &Value) -> Result<Running, StartError> {
        debug!("not running, starting");
        let names = Self::names(wanted, features);
        let os_state = OsState::for_mesh(&wanted.mesh, names.as_ref());
        let tunnel = self.os.open(&os_state).await;
        let tunnel = tunnel.map_err(StartError::Tunnel)?;
        debug!(tunnel = %self.os.describe(), "tunnel prepared, starting the transport");
        if let Err(e) = self.transport.start(&wanted.key, features, tunnel).await {
            debug!(error = %e, "the transport didn't start, removing the tunnel");
            self.take_down().await;
            return Err(StartError::Transport(e));
        }
        self.meter.restarted();
        let node = &wanted.mesh.node;
        info!(node = %node.name, ip = %node.ip, tunnel = %self.os.describe(), "started");
        Ok(Running {
            key: wanted.key.clone(),
            features: features.clone(),
            applied: None,
            names: None,
            reconnect: false,
            failed: false,
            links: Links::default(),
        })
    }

    fn names(wanted: &Wanted, features: &Value) -> Option<Names> {
        let servers = wanted.dns_servers.as_ref()?;
        let domain = features["dns"]["tld"].as_str()?;
        // The hub refuses them, but without that, the mesh would be lost together with the names
        if problem_of_domain(domain).is_some() {
            return None;
        }
        let upstream = if O::ALL_LOOKUPS { &servers[..] } else { &[] };
        Some(Names {
            domain: domain.to_owned(),
            upstream: upstream.to_vec(),
        })
    }

    async fn apply_mesh(
        &mut self,
        running: &mut Running,
        wanted: &Wanted,
        names: Option<Names>,
    ) -> Result<(), Cause> {
        if running.applied.as_ref() == Some(&wanted.mesh) && running.names == names {
            trace!("the transport has the wanted mesh");
            return Ok(());
        }
        debug!(before = ?running.applied, wanted = ?wanted.mesh, ?names, "the mesh differs, applying it");
        // Unknown until it succeeds, so a failure is retried
        running.applied = None;
        self.transport.apply(&wanted.mesh, names.as_ref()).await?;
        running.applied = Some(wanted.mesh.clone());
        running.names = names;
        Ok(())
    }

    async fn halt(&mut self) {
        if self.running.take().is_some() {
            self.take_down().await;
        }
    }

    async fn take_down(&mut self) {
        self.transport.stop().await;
        self.os.close().await;
        debug!("transport stopped, tunnel removed");
    }

    /// Logs only what is new, because failing steps are repeated on every tick
    fn report(&mut self, problems: Vec<String>) {
        for problem in problems.iter().filter(|p| !self.problems.contains(p)) {
            warn!("{problem}, will try again");
        }
        for problem in self.problems.iter().filter(|p| !problems.contains(p)) {
            info!("resolved: {problem}");
        }
        self.problems = problems;
    }

    /// For questions, which are answered with the last known connections if this fails
    async fn look(&mut self) {
        if let Some(mut running) = self.running.take() {
            if let Err(e) = self.refresh_links(&mut running).await {
                debug!(error = %e, "can't read the connections, using the last known ones");
            }
            self.running = Some(running);
        }
    }

    async fn traffic(&mut self) -> Option<Traffic> {
        self.look().await;
        let peers = &self.wanted.as_ref()?.mesh.peers;
        let links = self.running.as_ref().map(|r| r.links.peers.as_slice());
        Some(self.meter.read(peers, links.unwrap_or_default()))
    }

    async fn status(&mut self) -> Option<Status> {
        self.look().await;
        let wanted = self.wanted.as_ref()?;
        let mesh = &wanted.mesh;
        let links = self.running.as_ref().map(|r| &r.links);
        let peers = mesh.peers.iter().map(|peer| {
            let seen = links.and_then(|l| l.peers.iter().find(|p| p.key == peer.node.key));
            PeerStatus {
                name: peer.node.name.clone(),
                ip: peer.node.ip,
                key: peer.node.key,
                link: seen.map(|p| p.link).unwrap_or_default(),
                endpoint: seen.and_then(|p| p.endpoint),
                networks: peer.networks.clone(),
            }
        });
        Some(Status {
            name: mesh.node.name.clone(),
            ip: mesh.node.ip,
            key: mesh.node.key,
            tunnel: self.running.as_ref().map(|_| self.os.describe()),
            relay_connected: links.is_some_and(|l| l.relay_connected),
            peers: peers.collect(),
            top_level_domain: self
                .running
                .as_ref()
                .and_then(|r| r.names.as_ref())
                .map(|n| n.domain.clone()),
            settings_problem: self.refused_of(wanted).map(|r| r.reason.clone()),
            // Not known here
            services: vec![],
            providers: vec![],
            gateway_to: mesh.gateway_to.clone(),
            networks: self.os.networks(),
            problems: self.problems.clone(),
        })
    }

    async fn refresh_links(&mut self, running: &mut Running) -> Result<(), Cause> {
        let mut links = self.transport.links().await?;
        // Taken out, as they change all the time
        let counters = std::mem::take(&mut links.counters);
        let window = speed_window(&running.features);
        self.meter
            .count(&counters, &links.peers, window, Instant::now());
        if links.relay_connected && !keeps_relayed_alive(&running.features) {
            // Those with a permanent path have keepalives nevertheless
            let peers = running.applied.iter().flat_map(|mesh| &mesh.peers);
            let always = peers.filter(|p| p.direct == Direct::Always);
            let always: Vec<_> = always.map(|p| p.node.key).collect();
            let quiet = links.peers.iter_mut().filter(|p| p.link == Link::Offline);
            let quiet = quiet.filter(|p| !always.contains(&p.key));
            quiet.for_each(|p| p.link = Link::Idle);
        }
        self.changed_links(running, links);
        Ok(())
    }

    fn changed_links(&self, running: &mut Running, links: Links) {
        if links == running.links {
            return trace!("connections unchanged");
        }
        if links.relay_connected != running.links.relay_connected {
            info!(
                connected = links.relay_connected,
                "relay connection changed"
            );
        }
        let peers = running.applied.iter().flat_map(|mesh| &mesh.peers);
        for peer in peers {
            let peer = &peer.node;
            let of = |links: &Links| links.peers.iter().find(|p| p.key == peer.key).cloned();
            let (before, now) = (of(&running.links), of(&links));
            if before != now {
                let link = now.as_ref().map(|p| p.link).unwrap_or_default();
                let endpoint = now.and_then(|p| p.endpoint);
                info!(peer = %peer.name, %link, ?endpoint, "connection changed");
            }
        }
        self.seen.send_modify(|seen| seen.links = links.clone());
        running.links = links;
    }
}

/// Whether a peer that is on but quiet still counts as connected. Otherwise WireGuard
/// forgets it after 3 minutes, just as if it was off.
fn keeps_relayed_alive(features: &Value) -> bool {
    !features["wireguard"]["persistent_keepalive"]["proxying"].is_null()
}

/// Speeds are averaged over this time. The transport reads its counters only so often, and
/// what came in between seems to come all at once.
fn speed_window(features: &Value) -> Duration {
    let period = &features["wireguard"]["polling"]["wireguard_polling_period"];
    Duration::from_millis(period.as_u64().unwrap_or(0).clamp(1000, 60_000)) * 10
}

#[cfg(test)]
#[path = "engine_tests.rs"]
pub(crate) mod tests;
