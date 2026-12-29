//! Keeps the network as it was requested.
//!
//! One task owns all state. Everything that happens reaches it as an event, and the
//! events that matter start a consolidation run: compare what is requested with what
//! is, and fix the differences. A run that fails is repeated on the next event or tick.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::time::{interval_at, Instant, MissedTickBehavior};
use tracing::{debug, debug_span, info, trace, warn, Instrument};

use crate::config::{Mesh, Network, NotListed};
use crate::keys::SecretKey;
use crate::os::{Applied, Os, OsState};
use crate::status::{PeerStatus, Status};
use crate::transport::{Links, Transport};
use crate::Cause;

/// The safety net for changes that no event told us about
pub const TICK: Duration = Duration::from_secs(5);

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

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    #[error(transparent)]
    NotListed(#[from] NotListed),
    #[error(transparent)]
    Stopped(#[from] Stopped),
}

enum Event {
    /// Answered with the problems of the run it caused
    Request(Box<Wanted>, oneshot::Sender<Vec<String>>),
    Wake(Trigger),
    Status(oneshot::Sender<Option<Status>>),
    Stop,
}

/// Sends events to the engine. Cheap to clone.
#[derive(Clone)]
pub struct Handle {
    events: mpsc::UnboundedSender<Event>,
    /// Triggers that are queued already, one bit each
    queued: Arc<AtomicU8>,
}

/// The engine's end of the queue
pub struct Inbox {
    events: mpsc::UnboundedReceiver<Event>,
    queued: Arc<AtomicU8>,
}

/// The queue exists before the engine, because the layers around core need a [`Handle`]
/// to report changes.
pub fn queue() -> (Handle, Inbox) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let queued = Arc::new(AtomicU8::new(0));
    let handle = Handle {
        events: sender,
        queued: queued.clone(),
    };
    let inbox = Inbox {
        events: receiver,
        queued,
    };
    (handle, inbox)
}

fn bit(trigger: Trigger) -> u8 {
    1 << trigger as u8
}

impl Handle {
    /// Requests this network. Returns what couldn't be applied yet; the engine keeps
    /// trying. If the key isn't in the network, the previous request stays.
    pub async fn request(
        &self,
        key: SecretKey,
        network: &Network,
    ) -> Result<Vec<String>, RequestError> {
        let mesh = network.mesh_for(&key.public())?;
        let (reply, answer) = oneshot::channel();
        self.send(Event::Request(Box::new(Wanted { key, mesh }), reply))?;
        answer.await.map_err(|_| Stopped.into())
    }

    /// Nothing while no network was requested
    pub async fn status(&self) -> Result<Option<Status>, Stopped> {
        let (reply, answer) = oneshot::channel();
        self.send(Event::Status(reply))?;
        answer.await.map_err(|_| Stopped)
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
#[derive(Clone)]
struct Wanted {
    key: SecretKey,
    mesh: Mesh,
}

/// A started transport
struct Running {
    key: SecretKey,
    /// What the transport accepted last. It has no way to ask for it.
    applied: Option<Mesh>,
    /// The device moved, and the transport hasn't been told successfully yet
    reconnect: bool,
    links: Links,
}

struct Engine<T, O> {
    transport: T,
    os: O,
    wanted: Option<Wanted>,
    running: Option<Running>,
    problems: Vec<String>,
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
        problems: vec![],
    };
    let mut tick = interval_at(Instant::now() + TICK, TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        let event = tokio::select! {
            event = inbox.events.recv() => event.unwrap_or(Event::Stop),
            _ = tick.tick() => Event::Wake(Trigger::Tick),
        };
        match event {
            Event::Request(wanted, reply) => {
                debug!(mesh = ?wanted.mesh, "new network requested");
                engine.wanted = Some(*wanted);
                engine.consolidate(Trigger::Requested).await;
                // Whoever asked may have gone
                let _ = reply.send(engine.problems.clone());
            }
            Event::Wake(trigger) => {
                // Cleared first, so a change during the run causes another one
                inbox.queued.fetch_and(!bit(trigger), Ordering::AcqRel);
                engine.consolidate(trigger).await;
            }
            Event::Status(reply) => {
                let _ = reply.send(engine.status().await);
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
        let os_state = OsState::for_mesh(&wanted.mesh);
        let mut running = match self.running.take() {
            Some(running) => running,
            None => match self.launch(wanted, &os_state).await {
                Ok(running) => running,
                Err(e) => return problems.push(format!("can't start the tunnel: {e}")),
            },
        };
        running.reconnect |= trigger == Trigger::NetworkChanged;

        if let Err(e) = self.apply_mesh(&mut running, wanted).await {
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
        if let Err(e) = refresh_links(&mut self.transport, &mut running).await {
            problems.push(format!("can't read the connections: {e}"));
        }
        self.running = Some(running);
    }

    async fn launch(&mut self, wanted: &Wanted, os_state: &OsState) -> Result<Running, Cause> {
        debug!("not running, starting");
        let tunnel = self.os.open(os_state).await?;
        debug!(tunnel = %self.os.describe(), "tunnel prepared, starting the transport");
        if let Err(e) = self.transport.start(&wanted.key, tunnel).await {
            debug!(error = %e, "the transport didn't start, removing the tunnel");
            self.take_down().await;
            return Err(e);
        }
        let node = &wanted.mesh.node;
        info!(node = %node.name, ip = %node.ip, tunnel = %self.os.describe(), "started");
        Ok(Running {
            key: wanted.key.clone(),
            applied: None,
            reconnect: false,
            links: Links::default(),
        })
    }

    async fn apply_mesh(&mut self, running: &mut Running, wanted: &Wanted) -> Result<(), Cause> {
        if running.applied.as_ref() == Some(&wanted.mesh) {
            trace!("the transport has the wanted mesh");
            return Ok(());
        }
        debug!(before = ?running.applied, wanted = ?wanted.mesh, "the mesh differs, applying it");
        // Unknown until it succeeds, so a failure is retried
        running.applied = None;
        self.transport.apply(&wanted.mesh).await?;
        running.applied = Some(wanted.mesh.clone());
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

    async fn status(&mut self) -> Option<Status> {
        if let Some(running) = &mut self.running {
            if let Err(e) = refresh_links(&mut self.transport, running).await {
                debug!(error = %e, "can't read the connections, showing the last known ones");
            }
        }
        let mesh = &self.wanted.as_ref()?.mesh;
        let links = self.running.as_ref().map(|r| &r.links);
        let peers = mesh.peers.iter().map(|peer| {
            let seen = links.and_then(|l| l.peers.iter().find(|p| p.key == peer.key));
            PeerStatus {
                name: peer.name.clone(),
                ip: peer.ip,
                key: peer.key,
                link: seen.map(|p| p.link).unwrap_or_default(),
                endpoint: seen.and_then(|p| p.endpoint),
            }
        });
        Some(Status {
            name: mesh.node.name.clone(),
            ip: mesh.node.ip,
            key: mesh.node.key,
            tunnel: self.running.as_ref().map(|_| self.os.describe()),
            relay_connected: links.is_some_and(|l| l.relay_connected),
            peers: peers.collect(),
            problems: self.problems.clone(),
        })
    }
}

async fn refresh_links<T: Transport>(
    transport: &mut T,
    running: &mut Running,
) -> Result<(), Cause> {
    let links = transport.links().await?;
    if links == running.links {
        trace!("connections unchanged");
        return Ok(());
    }
    if links.relay_connected != running.links.relay_connected {
        info!(
            connected = links.relay_connected,
            "relay connection changed"
        );
    }
    let peers = running.applied.iter().flat_map(|mesh| &mesh.peers);
    for peer in peers {
        let of = |links: &Links| links.peers.iter().find(|p| p.key == peer.key).cloned();
        let (before, now) = (of(&running.links), of(&links));
        if before != now {
            let link = now.as_ref().map(|p| p.link).unwrap_or_default();
            let endpoint = now.and_then(|p| p.endpoint);
            info!(peer = %peer.name, %link, ?endpoint, "connection changed");
        }
    }
    running.links = links;
    Ok(())
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod tests;
