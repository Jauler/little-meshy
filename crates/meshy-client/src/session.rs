//! Being a member: joining, leaving, and staying up to date in between.

use meshy_core::config::Node;
use meshy_core::engine::{Handle, Stopped};
use meshy_core::hub::{Invite, Membership};
use meshy_core::keys::SecretKey;
use meshy_core::member::{self, Contact, Contacted, HubError};
use meshy_core::status::Status;
use meshy_core::Cause;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{debug, info};

use crate::http::{self, HttpHub};
use crate::state::State;

/// Joins with the text of an invite. Doesn't connect to the others yet.
pub async fn join(state: &State, invite: &str) -> Result<Node, Cause> {
    if let Some(membership) = state.membership()? {
        let url = membership.url;
        return Err(format!("this device is already in the network of {url}").into());
    }
    let invite: Invite = invite.trim().parse()?;
    let (membership, node) = http::join(invite, &state.key()?).await?;
    state.save_membership(&membership)?;
    info!(name = %node.name, ip = %node.ip, hub = membership.url, "joined");
    Ok(node)
}

/// Tells the hub and forgets the network. With `force` also if the hub can't be told.
pub async fn leave(state: &State, force: bool) -> Result<(), Cause> {
    let membership = state.membership()?.ok_or(NOT_JOINED)?;
    let mut hub = HttpHub::new(&membership, &state.key()?)?;
    match hub.leave().await {
        Ok(()) | Err(HubError::NotMember) => debug!("the hub doesn't list this device any more"),
        Err(e) if force => info!("leaving without telling the hub: {e}"),
        Err(e) => return Err(e.into()),
    }
    state.clear()?;
    Ok(())
}

pub const NOT_JOINED: &str = "this device isn't in a network yet";

/// Keeps a running engine at what the hub says
pub struct Session {
    engine: Handle,
    state: State,
    contact: Contact,
    /// Runs while this device is a member
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Session {
    /// Continues with the network this device is in, if there is one
    pub async fn new(engine: Handle, state: State) -> Result<Self, Cause> {
        let session = Self {
            engine,
            state,
            contact: Contact::default(),
            task: Mutex::default(),
        };
        match session.state.membership()? {
            Some(membership) => {
                let key = session.state.key()?;
                *session.task.lock().await = Some(session.follow(&membership, key)?);
            }
            None => info!("{NOT_JOINED}, waiting for an invite"),
        }
        Ok(session)
    }

    fn follow(&self, membership: &Membership, key: SecretKey) -> Result<JoinHandle<()>, Cause> {
        info!(hub = membership.url, "following the hub");
        let hub = HttpHub::new(membership, &key)?;
        let state = self.state.clone();
        let saved = state.network();
        let (engine, contact) = (self.engine.clone(), self.contact.clone());
        let save = move |network: &_| state.save_network(network);
        Ok(tokio::spawn(member::run(
            hub, key, saved, engine, contact, save,
        )))
    }

    pub async fn join(&self, invite: &str) -> Result<Node, Cause> {
        let mut task = self.task.lock().await;
        let node = join(&self.state, invite).await?;
        let membership = self.state.membership()?.ok_or(NOT_JOINED)?;
        *task = Some(self.follow(&membership, self.state.key()?)?);
        Ok(node)
    }

    pub async fn leave(&self, force: bool) -> Result<(), Cause> {
        let mut task = self.task.lock().await;
        leave(&self.state, force).await?;
        if let Some(task) = task.take() {
            task.abort();
            // It could still save a network
            let _ = task.await;
        }
        self.engine.forget().await?;
        Ok(self.state.clear()?)
    }

    pub fn refresh(&self) {
        self.contact.refresh();
    }

    pub fn contacted(&self) -> Contacted {
        self.contact.state()
    }

    /// Nothing while there is no network, for which [`problem`](Self::problem) may have
    /// the reason
    pub async fn status(&self) -> Result<Option<Status>, Stopped> {
        let mut status = self.engine.status().await?;
        if let Some(status) = &mut status {
            status.problems.extend(self.contact.state().problem);
        }
        Ok(status)
    }

    pub async fn problem(&self) -> String {
        if self.task.lock().await.is_none() {
            return NOT_JOINED.into();
        }
        let problem = self.contact.state().problem;
        problem.unwrap_or_else(|| "waiting for the hub's first answer".into())
    }
}
