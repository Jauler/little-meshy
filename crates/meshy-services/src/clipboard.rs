//! Shares what is copied on one device with the others. See `doc/clipboard.md`.
//!
//! Contact: `{"port": 41233, "receive": true, "ask": true}`, HTTP. `receive` says whether it
//! wants new copies right away, `ask` whether it may be asked for the newest one. What is said
//! is in [`talk`].

mod serve;
mod talk;

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use meshy_core::config::Node;
use meshy_core::hub::Proof;
use meshy_core::keys::PublicKey;
use meshy_core::manager::{Context, Event, Manager, Provider, Running, Service};
use meshy_core::services::{Config, Kind, Offer, Rules, ServiceName, ServiceOption};
use meshy_core::Cause;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::{debug, info, Instrument};

use crate::listen;
use talk::Connection;

pub const NAME: ServiceName = ServiceName::fixed("clipboard");

/// In bytes. Android refuses to pass on 1 MiB, and up to version 10 each letter takes two bytes.
pub const MAX_TEXT: usize = 500_000;

/// How long to wait for more devices after the first one
const EXTRA: Duration = Duration::from_secs(2);

/// What was copied. Its text never gets into logs.
#[derive(Clone, PartialEq, Eq)]
pub struct Copied {
    pub text: Arc<str>,
    /// By this device's clock. Others only say how long ago it was, as their clocks may differ.
    /// Not an `Instant`, as those stand still while a device sleeps.
    pub at: SystemTime,
    /// The device where it was copied
    pub from: Node,
}

impl Copied {
    pub fn age(&self) -> Duration {
        self.at.elapsed().unwrap_or_default()
    }
}

impl fmt::Debug for Copied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (bytes, from) = (self.text.len(), &self.from.name);
        write!(f, "{bytes} bytes from {from}, {:?} ago", self.age())
    }
}

/// What became of a copy at one of the other devices
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delivery {
    /// The device's name
    pub to: String,
    /// Why it didn't get there
    pub problem: Option<String>,
}

/// What differs per platform: how to get at the clipboard
pub trait Place: Send + Sync + 'static {
    /// Whether answering costs much, because it wakes a phone's modem. The others only send to
    /// it then, and never ask.
    fn is_phone(&self) -> bool;
    /// What the admin can choose about it
    fn options(&self) -> Vec<ServiceOption>;
    /// Brings the desk and the clipboard together, until it's dropped or something fails
    fn open(&self, config: &Config, desk: Desk) -> Result<BoxFuture<'static, Cause>, Cause>;
}

enum Order {
    Share(String, oneshot::Sender<Vec<Delivery>>),
    Ask(oneshot::Sender<Option<Copied>>),
}

/// What a platform can do with the service while it runs. Cheap to clone.
#[derive(Clone)]
pub struct Desk {
    newest: watch::Receiver<Option<Copied>>,
    orders: mpsc::UnboundedSender<Order>,
    own: Node,
    receives: bool,
}

fn check(text: &str) -> Result<(), String> {
    if text.is_empty() {
        return Err("there is nothing in it".into());
    }
    if text.len() > MAX_TEXT {
        return Err(format!("it's longer than {} KB", MAX_TEXT / 1000));
    }
    Ok(())
}

const STOPPED: &str = "sharing the clipboard was just turned off";

impl Desk {
    /// Sends a copy to all others that want it, and returns once that's clear for most of them
    pub async fn share(&self, text: String) -> Result<Vec<Delivery>, Cause> {
        check(&text)?;
        let (tell, told) = oneshot::channel();
        self.orders
            .send(Order::Share(text, tell))
            .map_err(|_| STOPPED)?;
        Ok(told.await.map_err(|_| STOPPED)?)
    }

    /// Asks the others, and returns the newest copy of all, also if it's from this device
    pub async fn ask(&self) -> Result<Option<Copied>, Cause> {
        let (tell, told) = oneshot::channel();
        self.orders.send(Order::Ask(tell)).map_err(|_| STOPPED)?;
        Ok(told.await.map_err(|_| STOPPED)?)
    }

    /// Changes with each new copy, also with those of this device
    pub fn newest(&self) -> watch::Receiver<Option<Copied>> {
        self.newest.clone()
    }

    pub fn own(&self) -> &Node {
        &self.own
    }

    /// Whether the admin wants this device to get copies without being asked
    pub fn receives(&self) -> bool {
        self.receives
    }
}

/// The newest copy. It's nowhere else, and gone when the service stops.
#[derive(Clone)]
struct Board(Arc<watch::Sender<Option<Copied>>>);

impl Board {
    fn new() -> Self {
        Self(Arc::new(watch::Sender::new(None)))
    }

    fn newest(&self) -> Option<Copied> {
        self.0.borrow().clone()
    }

    /// Takes it if it's the newest
    fn put(&self, new: Copied) {
        self.0.send_if_modified(|newest| {
            let is_news = newest.as_ref().is_none_or(|old| old.at <= new.at);
            debug!(?new, ?newest, is_news, "somebody copied something");
            if is_news {
                *newest = Some(new);
            }
            is_news
        });
    }

    /// The same for an answer to a question. That may be what is here already, only looking a
    /// bit newer because of the time it was on its way.
    fn compare(&self, new: Copied) {
        if self.newest().is_some_and(|old| old.text == new.text) {
            return debug!(?new, "it's the one that is here");
        }
        self.put(new);
    }
}

/// What the service has to know about the others. That's the manager, except in tests.
trait Network: Send + Sync + 'static {
    /// Who takes part, with this device
    fn find(&self) -> Vec<Provider>;
    fn prove(&self, to: &PublicKey, said: &[&[u8]]) -> Option<Proof>;
    fn is_proven(&self, from: &PublicKey, said: &[&[u8]], proof: &Proof) -> bool;
    /// Asks the hub whether something has changed
    fn refresh(&self) -> BoxFuture<'_, ()>;
}

impl Network for Manager {
    fn find(&self) -> Vec<Provider> {
        self.find(&NAME)
    }
    fn prove(&self, to: &PublicKey, said: &[&[u8]]) -> Option<Proof> {
        self.prove(&NAME, to, said)
    }
    fn is_proven(&self, from: &PublicKey, said: &[&[u8]], proof: &Proof) -> bool {
        self.is_proven(&NAME, from, said, proof)
    }
    fn refresh(&self) -> BoxFuture<'_, ()> {
        self.refresh().boxed()
    }
}

/// How others reach the service
#[derive(Debug, Clone, Copy, Deserialize)]
struct Contact {
    port: u16,
    receive: bool,
    ask: bool,
}

/// For each device, when the last copy was made that it got from here. Locked while one is on
/// its way, so that an older one can't arrive after a newer one.
type Delivered = Arc<tokio::sync::Mutex<Option<SystemTime>>>;

/// Everything that tasks need. Cheap to clone.
#[derive(Clone)]
struct Shared {
    network: Arc<dyn Network>,
    own: Node,
    board: Board,
    receives: bool,
    delivered: Arc<Mutex<HashMap<PublicKey, Delivered>>>,
}

impl Shared {
    fn new(network: Arc<dyn Network>, own: Node, receives: bool) -> Self {
        Self {
            network,
            own,
            board: Board::new(),
            receives,
            delivered: Arc::default(),
        }
    }

    /// The other devices that fit
    fn others(&self, fits: impl Fn(Contact) -> bool) -> Vec<Provider> {
        let all = self.network.find().into_iter();
        let others = all.filter(|p| p.member.key != self.own.key);
        let others = others.filter(|p| match contact(p) {
            Ok(contact) => fits(contact),
            Err(error) => {
                debug!(name = p.member.name, %error, "can't use this device");
                false
            }
        });
        others.collect()
    }

    /// Something from this device
    fn copied(&self, text: String) {
        self.board.put(Copied {
            text: text.into(),
            at: SystemTime::now(),
            from: self.own.clone(),
        });
    }

    /// Brings the newest copy to all that want it. Tells soon how that went, and then goes on
    /// with those that take longer.
    async fn share(self, tell: oneshot::Sender<Vec<Delivery>>) {
        let others = self.others(|c| c.receive);
        debug!(count = others.len(), "sending it to the others");
        let mut late: Vec<_> = others.iter().map(|p| p.member.name.clone()).collect();
        let running = others.into_iter().map(|provider| async {
            let to = provider.member.name.clone();
            let result = self.deliver(provider).await;
            if let Err(error) = &result {
                info!(to, %error, "a copy didn't get there");
            }
            Delivery {
                to,
                problem: result.err().map(|e| e.to_string()),
            }
        });
        let mut running: FuturesUnordered<_> = running.collect();
        let mut done = vec![];
        collect(&mut running, |delivery: Delivery| {
            let has_arrived = delivery.problem.is_none();
            late.retain(|name| *name != delivery.to);
            done.push(delivery);
            has_arrived
        })
        .await;
        done.extend(late.into_iter().map(|to| Delivery {
            to,
            problem: Some("it hasn't answered yet, still trying".into()),
        }));
        // Whoever asked may be gone
        drop(tell.send(done));
        while running.next().await.is_some() {}
    }

    async fn deliver(&self, provider: Provider) -> Result<(), Cause> {
        let key = provider.member.key;
        let delivered = {
            let mut all = self.delivered.lock();
            let all = all.as_mut().map_err(|_| "another task crashed")?;
            all.entry(key).or_default().clone()
        };
        let mut delivered = delivered.lock().await;
        // It may have changed while waiting for the one before
        let newest = self.board.newest().filter(|c| c.from.key == self.own.key);
        let Some(newest) = newest.filter(|c| Some(c.at) != *delivered) else {
            debug!(to = provider.member.name, "nothing left to send");
            return Ok(());
        };
        let mut connection = self.connect(provider).await?;
        connection.put(&newest).await?;
        *delivered = Some(newest.at);
        Ok(())
    }

    /// Asks everyone at once for what they have, and returns the newest of all
    async fn ask(self) -> Option<Copied> {
        let others = self.others(|c| c.ask);
        debug!(
            count = others.len(),
            "asking the others for the newest copy"
        );
        let running = others.iter().map(|provider| self.ask_one(provider));
        let mut running: FuturesUnordered<_> = running.collect();
        collect(&mut running, |has_answered| has_answered).await;
        self.board.newest()
    }

    /// Whether it has answered
    async fn ask_one(&self, provider: &Provider) -> bool {
        let from = &provider.member.name;
        // A phone that has just woken up can need 20 s to notice that its connection to the relay
        // is dead, so the first try may be lost
        for _ in 0..2 {
            let answer = async { self.connect(provider.clone()).await?.get().await };
            match answer.await {
                Ok(copied) => {
                    debug!(from, ?copied, "it has answered");
                    if let Some(copied) = copied {
                        self.board.compare(copied);
                    }
                    return true;
                }
                Err(error) => debug!(from, %error, "can't ask it"),
            }
        }
        false
    }

    /// If it has moved, only the hub knows where
    async fn connect(&self, provider: Provider) -> Result<Connection, Cause> {
        let before = contact(&provider)?.port;
        let error = match Connection::open(self, &provider, before).await {
            Ok(connection) => return Ok(connection),
            Err(error) => error,
        };
        debug!(to = provider.member.name, %error, "looking whether it has moved");
        self.network.refresh().await;
        let key = provider.member.key;
        let all = self.network.find().into_iter();
        let now = all.filter(|p| p.member.key == key).find_map(|p| {
            let port = contact(&p).ok()?.port;
            (port != before).then_some((p, port))
        });
        match now {
            Some((provider, port)) => Connection::open(self, &provider, port).await,
            None => Err(error),
        }
    }
}

/// Handles results until all are there. Once `is_good` was true for one, only for a bit longer, as
/// somebody is waiting and the others may be off.
async fn collect<F: Future>(
    running: &mut FuturesUnordered<F>,
    mut is_good: impl FnMut(F::Output) -> bool,
) {
    while let Some(result) = running.next().await {
        if is_good(result) {
            break;
        }
    }
    let rest = async {
        while let Some(result) = running.next().await {
            is_good(result);
        }
    };
    if timeout(EXTRA, rest).await.is_err() {
        debug!("not waiting for the others");
    }
}

fn contact(provider: &Provider) -> Result<Contact, Cause> {
    Ok(Contact::deserialize(&provider.contact)?)
}

pub struct Clipboard {
    place: Arc<dyn Place>,
}

impl Clipboard {
    pub fn new(place: impl Place) -> Self {
        Self {
            place: Arc::new(place),
        }
    }
}

#[derive(Debug, Deserialize)]
struct Chosen {
    receive: bool,
}

impl Service for Clipboard {
    fn describe(&self) -> Offer {
        let mut options = vec![ServiceOption {
            name: "receive".into(),
            label: "Receive automatically".into(),
            help: "What is copied on the others can be pasted here right away. Without it, only \
                   when this device asks for it. For phones, frequent copies cost battery."
                .into(),
            kind: Kind::Switch { default: true },
        }];
        options.extend(self.place.options());
        Offer {
            name: NAME,
            title: "Shared clipboard".into(),
            help: "Copy on one device, paste on another. Only devices where this is turned on \
                   can send or see copies."
                .into(),
            is_single: false,
            can_reload: false,
            options,
            rules: Rules::default(),
        }
    }

    fn run(&self, context: Context) -> Running<'_> {
        Box::pin(run(self.place.clone(), context))
    }
}

async fn run(place: Arc<dyn Place>, mut context: Context) -> Result<(), Cause> {
    let Chosen { receive } = context.config()?;
    let own = own(&context)?;
    let shared = Shared::new(Arc::new(context.manager().clone()), own, receive);
    let (orders, mut ordered) = mpsc::unbounded_channel();
    let mut newest = shared.board.0.subscribe();
    let desk = Desk {
        newest: newest.clone(),
        orders,
        own: shared.own.clone(),
        receives: receive,
    };
    let mut clipboard = place.open(&context.config()?, desk)?;
    let listener = listen(&context).await?;
    let port = listener.local_addr()?.port();
    let can_ask = !place.is_phone();
    context.ready(json!({"port": port, "receive": receive, "ask": can_ask}));

    // Ends all of them when this function ends
    let mut tasks = JoinSet::new();
    if receive && can_ask {
        // A phone does this when somebody starts to use it
        let shared = shared.clone();
        tasks.spawn(async { drop(shared.ask().await) }.in_current_span());
    }
    let (mut sent, mut received) = (0, 0);
    loop {
        tokio::select! {
            event = context.next() => match event {
                // It doesn't offer to reload
                Event::Reload => context.refuse("this needs a restart"),
                Event::Stop => return Ok(()),
            },
            error = &mut clipboard => return Err(error),
            accepted = listener.accept() => {
                let (stream, from) = accepted?;
                let Some(member) = context.manager().member(from.ip()) else {
                    debug!(%from, "not from a member, closing the connection");
                    continue;
                };
                debug!(%from, member = member.name, "connected");
                tasks.spawn(serve::serve(shared.clone(), stream, member).in_current_span());
            }
            Some(order) = ordered.recv() => {
                let shared = shared.clone();
                match order {
                    Order::Share(text, tell) => {
                        shared.copied(text);
                        tasks.spawn(shared.share(tell).in_current_span());
                    }
                    Order::Ask(tell) => {
                        let task = async { drop(tell.send(shared.ask().await)) };
                        tasks.spawn(task.in_current_span());
                    }
                }
            }
            Ok(()) = newest.changed() => {
                let is_own = newest.borrow_and_update().as_ref().is_some_and(|c| c.from.key == shared.own.key);
                *(if is_own { &mut sent } else { &mut received }) += 1;
                context.status(format!("{sent} sent, {received} received"));
            }
            Some(ended) = tasks.join_next() => ended?,
        }
    }
}

fn own(context: &Context) -> Result<Node, Cause> {
    let own = context.manager().member(context.address().into());
    Ok(own.ok_or("this device isn't in a network any more")?)
}

#[cfg(test)]
mod tests;
