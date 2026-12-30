//! Runs the services that the hub wants on this device, a bit like systemd.
//!
//! The hub's last answer is what is wanted. Everything that happens starts a comparison with
//! what runs, and the differences are fixed. The manager knows nothing about what a service
//! does. See `doc/services.md`.

use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::task::{self, AbortHandle, JoinError, JoinSet};
use tokio::time::{sleep_until, Instant};
use tracing::{debug, info, info_span, trace, warn, Instrument};

use crate::config::Node;
use crate::hub::{prove_member, Current, Proof};
use crate::keys::{PublicKey, SecretKey};
use crate::member::Contact;
use crate::services::{
    Config, Offer, Offers, Restart, Rules, Run, ServiceName, ServiceReport, ServiceState,
    MAX_CONTACT,
};
use crate::Cause;

/// A service that worked for this long starts with short waits again when it fails
const STABLE: Duration = Duration::from_secs(600);
/// How often services that can't be reached may make this device ask the hub
const REFRESH: Duration = Duration::from_secs(60);
/// In characters. It's sent to the hub again and again.
const MAX_STATUS: usize = 200;

pub type Running<'a> = Pin<Box<dyn Future<Output = Result<(), Cause>> + Send + 'a>>;

/// Something a device can do for the others. It decides itself about protocols, ports,
/// storage and processes.
pub trait Service: Send + Sync + 'static {
    /// Must always be the same while the program runs
    fn describe(&self) -> Offer;

    /// Works until [`Context::next`] says stop. An error is a failure. If it takes too long to
    /// stop, it's dropped, so everything it started has to end with it.
    fn run(&self, context: Context) -> Running<'_>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// [`Context::config`] is different now. Answer with [`ready`](Context::ready) or
    /// [`refuse`](Context::refuse). Only for services that say they can.
    Reload,
    Stop,
}

enum Order {
    Reload(Config),
    Stop,
}

enum Said {
    Ready(Value),
    Refused(String),
    Status(String),
}

/// What a service gets, all of it about itself
pub struct Context {
    /// Which start this belongs to
    instance: u64,
    config: Config,
    /// In case the current one gets refused
    before: Option<Config>,
    address: Ipv4Addr,
    last_contact: Option<Value>,
    orders: mpsc::UnboundedReceiver<Order>,
    said: mpsc::UnboundedSender<(u64, Said)>,
    manager: Manager,
}

impl Context {
    /// A value for each option, as the service's own type
    pub fn config<C: DeserializeOwned>(&self) -> Result<C, Cause> {
        let config = Value::Object(self.config.clone());
        serde_json::from_value(config).map_err(|e| format!("can't use the config: {e}").into())
    }

    /// This device's mesh address. Listening on any other one would let strangers in.
    pub fn address(&self) -> Ipv4Addr {
        self.address
    }

    /// What it said in [`ready`](Self::ready) the last time, also before a restart of the
    /// device. Using the same port again saves the others from asking the hub.
    pub fn last_contact(&self) -> Option<&Value> {
        self.last_contact.as_ref()
    }

    /// It works now, with the current config. All members can see `contact`, and nobody but
    /// this service's own code has to understand it.
    pub fn ready(&self, contact: Value) {
        self.say(Said::Ready(contact));
    }

    /// A short text for people, such as "252 GB free"
    pub fn status(&self, text: impl Into<String>) {
        self.say(Said::Status(text.into()));
    }

    /// Answers [`Event::Reload`] if the new config doesn't work. The one before is the current
    /// one again.
    pub fn refuse(&mut self, reason: impl fmt::Display) {
        if let Some(before) = self.before.take() {
            self.config = before;
        }
        self.say(Said::Refused(reason.to_string()));
    }

    /// Nothing gets lost if this is dropped while waiting, as in `select!`
    pub async fn next(&mut self) -> Event {
        match self.orders.recv().await {
            Some(Order::Reload(config)) => {
                self.before = Some(std::mem::replace(&mut self.config, config));
                Event::Reload
            }
            // Without a manager nobody could stop it any more
            Some(Order::Stop) | None => Event::Stop,
        }
    }

    /// For questions that aren't about this service
    pub fn manager(&self) -> &Manager {
        &self.manager
    }

    fn say(&self, said: Said) {
        // It may have been told to stop because the manager is ending
        let _ = self.said.send((self.instance, said));
    }
}

/// A device that runs a service
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    pub name: ServiceName,
    pub member: Node,
    pub contact: Value,
}

/// What is known about the network
#[derive(Debug, Default, PartialEq, Eq)]
struct Known {
    /// This device's own
    key: Option<SecretKey>,
    members: Vec<Node>,
    services: Vec<Provider>,
}

/// What this device should do
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Wanted {
    /// `None` while it's in no network
    own: Option<Node>,
    run: Vec<Run>,
    /// Stops everything for good
    quit: bool,
}

/// For the rest of the program: answers questions about services, from what the hub said last.
/// Cheap to clone.
#[derive(Clone)]
pub struct Manager {
    offers: Arc<Offers>,
    wanted: Arc<watch::Sender<Wanted>>,
    known: Arc<watch::Sender<Known>>,
    changes: watch::Receiver<Known>,
    reports: watch::Receiver<Vec<ServiceReport>>,
    /// The part of the reports that the hub should hear about soon
    news: watch::Receiver<Vec<ServiceReport>>,
    contact: Contact,
    refreshed: Arc<Mutex<Option<Instant>>>,
}

impl Manager {
    /// Which devices run a service. They may be offline.
    pub fn find(&self, name: &ServiceName) -> Vec<Provider> {
        let known = self.known.borrow();
        let services = known.services.iter().filter(|p| p.name == *name);
        services.cloned().collect()
    }

    /// All services in the network
    pub fn providers(&self) -> Vec<Provider> {
        self.known.borrow().services.clone()
    }

    /// Waits until members, or what they run, are different from the last call
    pub async fn changed(&mut self) {
        // Can't fail, as `known` holds the other end
        let _ = self.changes.changed().await;
    }

    /// Which member has this mesh address. Nothing for strangers.
    pub fn member(&self, address: IpAddr) -> Option<Node> {
        let known = self.known.borrow();
        let mut members = known.members.iter();
        members.find(|m| IpAddr::V4(m.ip) == address).cloned()
    }

    /// Shows another member that `said` comes from this device's little-meshy. The mesh address
    /// alone doesn't tell that, as every program on a device has the same one. `None` while this
    /// device is in no network.
    ///
    /// Nothing else is in it. If somebody could send it again, `said` needs something that is
    /// different each time and chosen by the other end.
    pub fn prove(&self, service: &ServiceName, to: &PublicKey, said: &[&[u8]]) -> Option<Proof> {
        let known = self.known.borrow();
        let own = known.key.as_ref()?;
        let order = [&own.public(), to];
        prove_member(own, to, order, &service.to_string(), said)
    }

    /// Whether a member's little-meshy made this proof with [`prove`](Self::prove), for this
    /// device
    pub fn is_proven(
        &self,
        service: &ServiceName,
        from: &PublicKey,
        said: &[&[u8]],
        proof: &Proof,
    ) -> bool {
        let known = self.known.borrow();
        let expected = known.key.as_ref().and_then(|own| {
            let order = [from, &own.public()];
            prove_member(own, from, order, &service.to_string(), said)
        });
        expected.is_some_and(|expected| expected == *proof)
    }

    /// Asks the hub again and waits for the answer, for when a service can't be reached at its
    /// contact. Does nothing if that was just done.
    pub async fn refresh(&self) {
        {
            let mut last = self
                .refreshed
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if last.is_some_and(|at| at.elapsed() < REFRESH) {
                return trace!("not asking the hub about services again so soon");
            }
            *last = Some(Instant::now());
        }
        debug!("asking the hub whether a service has moved");
        self.contact.refresh_and_wait().await;
    }

    pub(crate) fn offers(&self) -> &Offers {
        &self.offers
    }

    /// Takes over what the hub said. `key` is this device's own.
    pub(crate) fn apply(&self, current: &Current, key: &SecretKey) {
        let own = &current.mesh.node;
        let mut members = vec![own.clone()];
        members.extend(current.mesh.peers.iter().map(|p| p.node.clone()));
        let services = current.services.iter().filter_map(|service| {
            let member = members.iter().find(|m| m.key == service.member)?;
            Some(Provider {
                name: service.name.clone(),
                member: member.clone(),
                contact: service.contact.clone(),
            })
        });
        let services = services.collect();
        self.know(Known {
            key: Some(key.clone()),
            members,
            services,
        });
        self.want(Wanted {
            own: Some(own.clone()),
            run: current.run.clone(),
            quit: false,
        });
    }

    /// Stops all services, as this device isn't in a network any more
    pub fn forget(&self) {
        self.know(Known::default());
        self.want(Wanted::default());
    }

    /// Stops all services and then the manager
    pub fn stop(&self) {
        self.want(Wanted {
            quit: true,
            ..Wanted::default()
        });
    }

    /// How the services are doing that aren't off
    pub fn reports(&self) -> Vec<ServiceReport> {
        self.reports.borrow().clone()
    }

    /// Waits until the hub should hear about the services before the normal time
    pub(crate) async fn news(&mut self) {
        if self.news.changed().await.is_err() {
            // The manager has ended, so there won't be any
            std::future::pending::<()>().await;
        }
    }

    fn know(&self, new: Known) {
        self.known.send_if_modified(|known| replace(known, new));
    }

    fn want(&self, new: Wanted) {
        self.wanted.send_if_modified(|wanted| replace(wanted, new));
    }
}

/// Whether that made a difference
fn replace<T: PartialEq>(old: &mut T, new: T) -> bool {
    let differs = *old != new;
    *old = new;
    differs
}

/// What a start was made with. Anything else needs another start, or a reload.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Given {
    config_id: String,
    address: Ipv4Addr,
}

struct Task {
    instance: u64,
    id: task::Id,
    abort: AbortHandle,
    orders: mpsc::UnboundedSender<Order>,
}

struct Up {
    task: Task,
    given: Given,
    /// Since when it has to answer that it's ready
    pending: Option<Instant>,
    ready: Option<Instant>,
    /// The config that works, if it's not the given one
    fallback: Option<String>,
}

enum Phase {
    Off,
    Up(Up),
    Stopping {
        task: Task,
        since: Instant,
        /// Set if it has to stop because of a failure
        failed: Option<Given>,
        aborted: bool,
    },
    /// It ended without being asked to
    Down {
        since: Instant,
        tried: Given,
        failed: bool,
    },
}

#[derive(Default)]
struct Trouble {
    problem: Option<String>,
    /// The config that caused it by being refused
    refused: Option<String>,
}

/// One service and what became of it
struct Managed {
    service: Arc<dyn Service>,
    offer: Offer,
    phase: Phase,
    /// In a row
    failures: u32,
    restarts: u32,
    trouble: Trouble,
    contact: Option<Value>,
    status: String,
}

/// What starting a service takes
struct Starter {
    tasks: JoinSet<Result<(), Cause>>,
    said: mpsc::UnboundedSender<(u64, Said)>,
    instances: u64,
    manager: Manager,
}

/// The part that does the work. Nothing happens until it [`run`](Self::run)s.
pub struct Runner {
    services: Vec<Managed>,
    starter: Starter,
    said: mpsc::UnboundedReceiver<(u64, Said)>,
    wanted: watch::Receiver<Wanted>,
    reports: watch::Sender<Vec<ServiceReport>>,
    news: watch::Sender<Vec<ServiceReport>>,
}

/// `contact` is the way to the hub that [`member::run`](crate::member::run) gets too
pub fn new(services: Vec<Arc<dyn Service>>, contact: Contact) -> (Manager, Runner) {
    let manage = |service: Arc<dyn Service>| Managed {
        offer: service.describe(),
        service,
        phase: Phase::Off,
        failures: 0,
        restarts: 0,
        trouble: Trouble::default(),
        contact: None,
        status: String::new(),
    };
    let services: Vec<_> = services.into_iter().map(manage).collect();
    let offers = Offers::new(services.iter().map(|s| s.offer.clone()).collect());
    let (wanted, wanted_receiver) = watch::channel(Wanted::default());
    let (known, changes) = watch::channel(Known::default());
    let (reports, reports_receiver) = watch::channel(vec![]);
    let (news, news_receiver) = watch::channel(vec![]);
    let manager = Manager {
        offers: Arc::new(offers),
        wanted: Arc::new(wanted),
        known: Arc::new(known),
        changes,
        reports: reports_receiver,
        news: news_receiver,
        contact,
        refreshed: Arc::default(),
    };
    let (said, said_receiver) = mpsc::unbounded_channel();
    let starter = Starter {
        tasks: JoinSet::new(),
        said,
        instances: 0,
        manager: manager.clone(),
    };
    let runner = Runner {
        services,
        starter,
        said: said_receiver,
        wanted: wanted_receiver,
        reports,
        news,
    };
    (manager, runner)
}

impl Runner {
    /// Ends after [`Manager::stop`], once all services have ended
    pub async fn run(mut self) {
        loop {
            let wanted = self.wanted.borrow_and_update().clone();
            let now = Instant::now();
            let mut deadline = None;
            for service in &mut self.services {
                let next = service.consolidate(now, &wanted, &mut self.starter);
                deadline = [deadline, next].into_iter().flatten().min();
            }
            self.publish(&wanted);
            if wanted.quit && self.starter.tasks.is_empty() {
                return debug!("all services have ended");
            }
            let timeout = async {
                match deadline {
                    Some(at) => sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                // Can't fail, as `starter` has a manager
                _ = self.wanted.changed() => trace!("something else is wanted"),
                Some((instance, said)) = self.said.recv() => {
                    if let Some(service) = self.services.iter_mut().find(|s| s.is(instance)) {
                        service.hear(said, Instant::now());
                    }
                }
                Some(ended) = self.starter.tasks.join_next_with_id() => {
                    let (id, result) = outcome(ended);
                    if let Some(service) = self.services.iter_mut().find(|s| s.has(id)) {
                        service.ended(result, Instant::now());
                    }
                }
                () = timeout => trace!("a time limit is over"),
            }
        }
    }

    fn publish(&self, wanted: &Wanted) {
        let reports = self.services.iter().filter_map(|s| s.report(wanted));
        let reports: Vec<_> = reports.collect();
        let is_moving =
            |r: &ServiceReport| matches!(r.state, ServiceState::Starting | ServiceState::Stopping);
        if !reports.iter().any(is_moving) {
            // These change often, so they wait for the next normal report
            let news = reports.iter().map(|r| ServiceReport {
                restarts: 0,
                status: String::new(),
                ..r.clone()
            });
            let news = news.collect();
            self.news.send_if_modified(|old| replace(old, news));
        }
        self.reports.send_if_modified(|old| replace(old, reports));
    }
}

fn outcome(
    ended: Result<(task::Id, Result<(), Cause>), JoinError>,
) -> (task::Id, Result<(), String>) {
    match ended {
        Ok((id, result)) => (id, result.map_err(|e| e.to_string())),
        // Only where a panic doesn't end the whole program
        Err(e) if e.is_panic() => (e.id(), Err("it crashed".into())),
        Err(e) => (e.id(), Err("it was ended by force".into())),
    }
}

fn seconds(n: u32) -> Duration {
    Duration::from_secs(n.into())
}

impl Managed {
    /// Fixes the differences to what is wanted. Returns when to look again at the latest.
    fn consolidate(
        &mut self,
        now: Instant,
        wanted: &Wanted,
        starter: &mut Starter,
    ) -> Option<Instant> {
        let run = wanted.run.iter().find(|r| r.name == self.offer.name);
        let want = wanted.own.as_ref().zip(run);
        let want = want.map(|(own, run)| {
            let given = Given {
                config_id: run.config_id.clone(),
                address: own.ip,
            };
            (given, run)
        });
        let rules = run.map_or(self.offer.rules, |r| r.rules);
        // Each change of the phase may allow the next one
        loop {
            match (&mut self.phase, &want) {
                (Phase::Off, None) => {
                    self.forget();
                    return None;
                }
                (Phase::Off, Some((given, run))) => self.start(now, given.clone(), run, starter),
                (Phase::Up(_) | Phase::Down { .. }, None) => {
                    info!(service = %self.offer.name, "it's turned off");
                    self.stop(now, false);
                }
                (Phase::Up(up), Some((given, run))) => {
                    match keep(up, &self.offer, &mut self.trouble, now, given, run, rules) {
                        Ok(deadline) => return deadline,
                        Err(failed) => self.stop(now, failed),
                    }
                }
                (
                    Phase::Stopping {
                        task,
                        since,
                        aborted,
                        ..
                    },
                    _,
                ) => {
                    let deadline = *since + seconds(rules.stop_secs);
                    if *aborted {
                        return None;
                    }
                    if now < deadline {
                        return Some(deadline);
                    }
                    warn!(service = %self.offer.name, "it doesn't stop, ending it by force");
                    task.abort.abort();
                    *aborted = true;
                }
                (
                    Phase::Down {
                        since,
                        tried,
                        failed,
                    },
                    Some((given, run)),
                ) => {
                    if tried != given {
                        debug!(service = %self.offer.name, "trying again with other values");
                        self.forget();
                        self.start(now, given.clone(), run, starter);
                        continue;
                    }
                    let may = match rules.restart {
                        Restart::Always => true,
                        Restart::Failure => *failed,
                        Restart::Never => false,
                    };
                    if !may {
                        return None;
                    }
                    let until = *since + wait(rules, self.failures);
                    if now < until {
                        return Some(until);
                    }
                    self.restarts = self.restarts.saturating_add(1);
                    self.start(now, given.clone(), run, starter);
                }
            }
        }
    }

    fn start(&mut self, now: Instant, given: Given, run: &Run, starter: &mut Starter) {
        let name = self.offer.name.clone();
        starter.instances += 1;
        let instance = starter.instances;
        info!(service = %name, config = given.config_id, "starting");
        let (orders, orders_receiver) = mpsc::unbounded_channel();
        let known = || {
            let own = starter.manager.find(&name).into_iter();
            let mut own = own.filter(|p| p.member.ip == given.address);
            own.next().map(|p| p.contact)
        };
        let context = Context {
            instance,
            config: run.config.clone(),
            before: None,
            address: given.address,
            last_contact: self.contact.clone().or_else(known),
            orders: orders_receiver,
            said: starter.said.clone(),
            manager: starter.manager.clone(),
        };
        let service = self.service.clone();
        let span = info_span!("service", %name);
        let work = async move { service.run(context).await };
        let abort = starter.tasks.spawn(work.instrument(span));
        self.status.clear();
        self.trouble.refused = None;
        self.phase = Phase::Up(Up {
            task: Task {
                instance,
                id: abort.id(),
                abort,
                orders,
            },
            given,
            pending: Some(now),
            ready: None,
            fallback: None,
        });
    }

    fn stop(&mut self, now: Instant, failed: bool) {
        self.phase = match std::mem::replace(&mut self.phase, Phase::Off) {
            Phase::Up(up) => {
                // If it's gone, its end is noticed next
                let _ = up.task.orders.send(Order::Stop);
                if failed {
                    self.count(up.ready, now);
                }
                Phase::Stopping {
                    task: up.task,
                    since: now,
                    failed: failed.then_some(up.given),
                    aborted: false,
                }
            }
            _ => Phase::Off,
        };
    }

    /// How long to wait depends on how often it failed
    fn count(&mut self, ready: Option<Instant>, now: Instant) {
        if ready.is_some_and(|since| now >= since + STABLE) {
            self.failures = 0;
        }
        self.failures = self.failures.saturating_add(1);
    }

    fn ended(&mut self, result: Result<(), String>, now: Instant) {
        let name = &self.offer.name;
        self.phase = match std::mem::replace(&mut self.phase, Phase::Off) {
            Phase::Up(up) => {
                let failed = result.is_err();
                match &result {
                    Ok(()) => info!(service = %name, "it ended by itself"),
                    Err(e) => warn!(service = %name, "it failed: {e}"),
                }
                self.trouble.problem = result.err();
                self.trouble.refused = None;
                self.count(up.ready, now);
                Phase::Down {
                    since: now,
                    tried: up.given,
                    failed,
                }
            }
            Phase::Stopping {
                failed: Some(tried),
                ..
            } => Phase::Down {
                since: now,
                tried,
                failed: true,
            },
            _ => {
                debug!(service = %name, ?result, "it has stopped");
                Phase::Off
            }
        };
    }

    fn hear(&mut self, said: Said, now: Instant) {
        let name = &self.offer.name;
        let Phase::Up(up) = &mut self.phase else {
            return trace!(service = %name, "it said something while stopping");
        };
        match said {
            Said::Ready(contact) => {
                if contact.to_string().len() > MAX_CONTACT {
                    let problem = format!("its contact is longer than {MAX_CONTACT} bytes");
                    warn!(service = %name, "{problem}");
                    self.trouble.problem = Some(problem);
                    return self.stop(now, true);
                }
                info!(service = %name, %contact, config = up.given.config_id, "it's ready");
                up.pending = None;
                up.fallback = None;
                up.ready.get_or_insert(now);
                self.contact = Some(contact);
                self.trouble.problem = None;
                self.trouble.refused = None;
            }
            Said::Refused(reason) => {
                let Some(fallback) = up.fallback.take() else {
                    return debug!(service = %name, reason, "it refused what nobody asked for");
                };
                warn!(service = %name, "it can't use the new values: {reason}");
                up.pending = None;
                self.trouble.refused = Some(std::mem::replace(&mut up.given.config_id, fallback));
                self.trouble.problem = Some(reason);
            }
            Said::Status(text) => {
                trace!(service = %name, text, "it has a new status");
                self.status = text.chars().take(MAX_STATUS).collect();
            }
        }
    }

    /// For when it's off, so that the next time isn't affected by this one
    fn forget(&mut self) {
        self.failures = 0;
        self.restarts = 0;
        self.trouble.problem = None;
        self.trouble.refused = None;
        self.contact = None;
        self.status.clear();
    }

    fn is(&self, instance: u64) -> bool {
        self.task().is_some_and(|t| t.instance == instance)
    }

    fn has(&self, id: task::Id) -> bool {
        self.task().is_some_and(|t| t.id == id)
    }

    fn task(&self) -> Option<&Task> {
        match &self.phase {
            Phase::Up(Up { task, .. }) | Phase::Stopping { task, .. } => Some(task),
            Phase::Off | Phase::Down { .. } => None,
        }
    }

    /// Nothing if it's off
    fn report(&self, wanted: &Wanted) -> Option<ServiceReport> {
        let is_wanted = wanted.run.iter().any(|r| r.name == self.offer.name);
        let trying = if self.trouble.problem.is_some() {
            ServiceState::Failed
        } else {
            ServiceState::Starting
        };
        let mut contact = None;
        let (state, config_id) = match &self.phase {
            Phase::Off => return None,
            Phase::Up(up) if up.ready.is_some() => {
                contact.clone_from(&self.contact);
                // Not the one it's still reloading, as nobody knows yet whether that works
                let tried = self.trouble.refused.as_ref().or(up.fallback.as_ref());
                let tried = tried.unwrap_or(&up.given.config_id);
                (ServiceState::Running, tried.clone())
            }
            Phase::Up(up) => (trying, up.given.config_id.clone()),
            Phase::Stopping { failed, .. } => {
                let tried = failed.as_ref().map(|g| g.config_id.clone());
                let state = if is_wanted {
                    trying
                } else {
                    ServiceState::Stopping
                };
                (state, tried.unwrap_or_default())
            }
            Phase::Down { tried, failed, .. } => {
                let state = if *failed {
                    ServiceState::Failed
                } else {
                    ServiceState::Ended
                };
                (state, tried.config_id.clone())
            }
        };
        Some(ServiceReport {
            name: self.offer.name.clone(),
            state,
            config_id,
            problem: self.trouble.problem.clone(),
            contact,
            restarts: self.restarts,
            status: self.status.clone(),
        })
    }
}

/// Checks a service that is up. Either it can stay so, until this deadline, or it has to stop.
/// The error is whether that's because of a failure.
fn keep(
    up: &mut Up,
    offer: &Offer,
    trouble: &mut Trouble,
    now: Instant,
    given: &Given,
    run: &Run,
    rules: Rules,
) -> Result<Option<Instant>, bool> {
    let name = &offer.name;
    let late = up.pending.map(|since| since + seconds(rules.start_secs));
    if late.is_some_and(|at| now >= at) {
        let secs = rules.start_secs;
        let problem = format!("it wasn't ready after {secs} s");
        warn!(service = %name, "{problem}");
        trouble.problem = Some(problem);
        return Err(true);
    }
    let every = seconds(rules.restart_every_hours) * 3600;
    let planned = up.ready.filter(|_| !every.is_zero());
    let planned = planned.map(|since| since + every);
    if planned.is_some_and(|at| now >= at) {
        info!(service = %name, "restarting it as planned");
        return Err(false);
    }
    let mut deadline = [late, planned].into_iter().flatten().min();
    if up.given == *given {
        if up.pending.is_none() && trouble.refused.take().is_some() {
            // The admin went back to what works
            trouble.problem = None;
        }
        return Ok(deadline);
    }
    let is_same_place = up.given.address == given.address;
    if !(offer.can_reload && up.ready.is_some() && is_same_place) {
        info!(service = %name, "restarting it with other values");
        return Err(false);
    }
    // One at a time, or an answer could belong to either
    if up.pending.is_none() && trouble.refused.as_ref() != Some(&given.config_id) {
        info!(service = %name, config = given.config_id, "reloading");
        let before = std::mem::replace(&mut up.given, given.clone());
        up.fallback = Some(before.config_id);
        up.pending = Some(now);
        let late = now + seconds(rules.start_secs);
        deadline = Some(deadline.map_or(late, |at| at.min(late)));
        // If it's gone, its end is noticed next
        let _ = up.task.orders.send(Order::Reload(run.config.clone()));
    }
    Ok(deadline)
}

fn wait(rules: Rules, failures: u32) -> Duration {
    let doubled = 2u32.saturating_pow(failures.saturating_sub(1));
    let secs = rules.wait_secs.saturating_mul(doubled);
    seconds(secs.min(rules.longest_wait_secs))
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;
