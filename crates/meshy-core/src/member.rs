//! Keeps a device up to date with the hub: asks for the network, hands it to the engine,
//! and tells the hub which settings are in use and what was exchanged with others.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use tokio::sync::Notify;
use tokio::time::sleep;
use tracing::{debug, info, trace, warn};

use crate::engine::{Handle, Stopped};
use crate::hub::{Current, Report};
use crate::keys::{PublicKey, SecretKey};
use crate::traffic::{Bytes, Traffic};

/// The first pause after the hub couldn't be reached. Each further one is twice as long,
/// up to the normal interval.
const RETRY: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HubError {
    #[error("the hub says that this device isn't a member any more")]
    NotMember,
    #[error("{0}")]
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Unchanged,
    Changed {
        current: Box<Current>,
        /// Sent back with the next request, to only get an answer if there's something new
        etag: Option<String>,
    },
}

/// The boundary to the hub, which is reached over HTTP outside of tests
pub trait Hub: Send {
    fn network(
        &mut self,
        etag: Option<&str>,
    ) -> impl Future<Output = Result<Answer, HubError>> + Send;

    fn traffic(&mut self, traffic: &Traffic) -> impl Future<Output = Result<(), HubError>> + Send;

    /// Always the last request for some time
    fn report(&mut self, report: &Report) -> impl Future<Output = Result<(), HubError>> + Send;
}

/// How the last requests to the hub went
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contacted {
    /// A request is on its way
    pub asking: bool,
    /// When everything was up to date. Not an `Instant`, as those stand still while a phone
    /// sleeps.
    pub updated: Option<SystemTime>,
    /// Why the hub's last answer is missing
    pub problem: Option<String>,
}

/// For the rest of the program, while [`run`] is busy. Cheap to clone.
#[derive(Clone, Default)]
pub struct Contact {
    refresh: Arc<Notify>,
    state: Arc<Mutex<Contacted>>,
}

impl Contact {
    /// Asks the hub now instead of at the next interval
    pub fn refresh(&self) {
        self.refresh.notify_one();
    }

    pub fn state(&self) -> Contacted {
        self.lock().clone()
    }

    fn lock(&self) -> MutexGuard<'_, Contacted> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn asking(&self) {
        self.lock().asking = true;
    }

    /// Logs only what is new, as requests are repeated
    fn asked(&self, problem: Option<String>) {
        let mut state = self.lock();
        state.asking = false;
        if problem.is_none() {
            state.updated = Some(SystemTime::now());
        }
        if state.problem != problem {
            match &problem {
                Some(problem) => warn!("{problem}, will try again"),
                None => info!("the hub can be reached again"),
            }
            state.problem = problem;
        }
    }
}

struct Member<H, S> {
    hub: H,
    key: SecretKey,
    engine: Handle,
    save: S,
    current: Option<Current>,
    etag: Option<String>,
    /// The highest speeds that the hub doesn't know yet
    peaks: HashMap<PublicKey, Bytes>,
}

enum Failed {
    Hub(HubError),
    Stopped,
}

impl From<HubError> for Failed {
    fn from(e: HubError) -> Self {
        Self::Hub(e)
    }
}

impl From<Stopped> for Failed {
    fn from(_: Stopped) -> Self {
        Self::Stopped
    }
}

/// Runs until the engine stops. `saved` is the hub's answer from an earlier run, so that
/// the network also works while the hub can't be reached.
pub async fn run<H: Hub>(
    hub: H,
    key: SecretKey,
    saved: Option<Current>,
    engine: Handle,
    contact: Contact,
    save: impl FnMut(&Current) + Send,
) {
    let mut member = Member {
        hub,
        key,
        engine,
        save,
        current: None,
        etag: None,
        peaks: HashMap::new(),
    };
    // Another key means that it's left over from before leaving and joining again
    let own = member.key.public();
    if let Some(saved) = saved.filter(|s| s.mesh.node.key == own) {
        debug!("starting with the network from last time");
        if member.apply(saved).await.is_err() {
            return;
        }
    }
    let mut failures = 0;
    loop {
        contact.asking();
        let wait = match member.ask().await {
            Ok(()) => {
                failures = 0;
                contact.asked(None);
                member.interval()
            }
            Err(Failed::Hub(e)) => {
                contact.asked(Some(e.to_string()));
                let wait = RETRY * 2u32.pow(failures);
                failures = (failures + 1).min(10);
                wait.min(member.interval())
            }
            Err(Failed::Stopped) => return debug!("the engine has stopped, so this ends too"),
        };
        trace!(?wait, "waiting until the next request");
        tokio::select! {
            () = sleep(wait) => {}
            () = contact.refresh.notified() => debug!("asking the hub early"),
        }
    }
}

impl<H: Hub, S: FnMut(&Current) + Send> Member<H, S> {
    fn interval(&self) -> Duration {
        let minutes = self.current.as_ref().map_or(5, |c| c.settings.poll_minutes);
        // The hub checks its settings, but 0 would mean asking without a pause
        Duration::from_secs(60) * minutes.max(1)
    }

    async fn ask(&mut self) -> Result<(), Failed> {
        match self.hub.network(self.etag.as_deref()).await? {
            Answer::Unchanged => trace!("nothing changed at the hub"),
            Answer::Changed { current, etag } => {
                if current.mesh.node.key != self.key.public() {
                    let e = "the hub answered for another device";
                    return Err(HubError::Other(e.into()).into());
                }
                if self.current.as_ref() == Some(&*current) {
                    debug!("the hub sent what is in use already");
                } else {
                    let peers = current.mesh.peers.len();
                    info!(peers, settings = current.settings_id, "news from the hub");
                    (self.save)(&current);
                    self.apply(*current).await?;
                }
                self.etag = etag;
            }
        }
        self.traffic().await?;
        self.report().await
    }

    async fn apply(&mut self, current: Current) -> Result<(), Stopped> {
        let (mesh, features) = (current.mesh.clone(), current.settings.features());
        let request = self.engine.request(self.key.clone(), mesh, features);
        // Problems are logged by the engine, and part of its status
        request.await?;
        self.current = Some(current);
        Ok(())
    }

    /// If the hub doesn't take it, everything else still works, and the next time makes up for
    /// it. Older hubs don't know this request.
    async fn traffic(&mut self) -> Result<(), Stopped> {
        let Some(mut traffic) = self.engine.traffic().await? else {
            return Ok(());
        };
        for peer in &mut traffic.peers {
            if let Some(before) = self.peaks.remove(&peer.key) {
                peer.peak = peer.peak.max(before);
            }
        }
        trace!(?traffic, "telling the hub");
        // What is left belongs to those who are gone
        self.peaks.clear();
        if let Err(error) = self.hub.traffic(&traffic).await {
            debug!(%error, "the hub didn't take the traffic, telling it the next time");
            self.peaks = traffic.peers.iter().map(|p| (p.key, p.peak)).collect();
        }
        Ok(())
    }

    /// Repeated with every request, because the hub forgets it when it restarts
    async fn report(&mut self) -> Result<(), Failed> {
        let status = self.engine.status().await?;
        let (Some(current), Some(status)) = (&self.current, status) else {
            return Ok(());
        };
        if status.tunnel.is_none() {
            debug!("not reporting, as it isn't known yet whether the settings work");
            return Ok(());
        }
        let report = Report {
            settings: current.settings_id.clone(),
            problem: status.settings_problem,
            services: vec![],
        };
        trace!(?report, "telling the hub");
        Ok(self.hub.report(&report).await?)
    }
}

#[cfg(test)]
#[path = "member_tests.rs"]
mod tests;
