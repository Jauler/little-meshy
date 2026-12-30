//! Sends back what it gets. Only for tests of everything around services, so devices don't
//! offer it unless they are told to.
//!
//! Contact: `{"port": 41233}`, TCP. One line per connection, and one line back:
//! - "find": where this service runs, as JSON
//! - "crash": no answer, the service fails
//! - anything else: the configured prefix, who asked, and the same text

use std::net::SocketAddr;
use std::time::Duration;

use meshy_core::config::Node;
use meshy_core::manager::{Context, Event, Manager, Running, Service};
use meshy_core::services::{Kind, Offer, Rules, ServiceName, ServiceOption};
use meshy_core::Cause;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::{debug, Instrument};

const NAME: ServiceName = ServiceName::fixed("echo");
const TIMEOUT: Duration = Duration::from_secs(5);
/// In bytes
const LONGEST_LINE: u64 = 1024;
/// Less than what the option allows, so tests can have a config refused
const LONGEST_PREFIX: usize = 10;

pub struct Echo;

#[derive(Debug, Deserialize)]
struct Config {
    prefix: String,
}

impl Config {
    fn check(&self) -> Result<(), String> {
        if self.prefix.len() > LONGEST_PREFIX {
            return Err(format!("the prefix is longer than {LONGEST_PREFIX} bytes"));
        }
        Ok(())
    }
}

impl Service for Echo {
    fn describe(&self) -> Offer {
        Offer {
            name: NAME,
            title: "Echo".into(),
            help: "Sends back what it gets. Only for tests.".into(),
            is_single: true,
            can_reload: true,
            options: vec![ServiceOption {
                name: "prefix".into(),
                label: "Prefix".into(),
                help: "Comes before each answer.".into(),
                kind: Kind::Text {
                    max_length: 40,
                    default: "echo".into(),
                },
            }],
            rules: Rules {
                wait_secs: 1,
                ..Rules::default()
            },
        }
    }

    fn run(&self, context: Context) -> Running<'_> {
        Box::pin(run(context))
    }
}

async fn run(mut context: Context) -> Result<(), Cause> {
    let mut config: Config = context.config()?;
    config.check()?;
    let listener = listen(&context).await?;
    let contact = json!({"port": listener.local_addr()?.port()});
    context.ready(contact.clone());

    // Ends all of them when this function ends
    let mut calls = JoinSet::new();
    let mut answered = 0;
    loop {
        tokio::select! {
            event = context.next() => match event {
                Event::Reload => {
                    let new: Config = context.config()?;
                    match new.check() {
                        Ok(()) => {
                            config = new;
                            context.ready(contact.clone());
                        }
                        Err(problem) => context.refuse(problem),
                    }
                }
                Event::Stop => return Ok(()),
            },
            accepted = listener.accept() => {
                let (stream, from) = accepted?;
                let Some(member) = context.manager().member(from.ip()) else {
                    debug!(%from, "not from a member, closing the connection");
                    continue;
                };
                debug!(%from, member = member.name, "answering");
                let (prefix, manager) = (config.prefix.clone(), context.manager().clone());
                let call = async move { answer(stream, &prefix, &member, &manager).await };
                calls.spawn(call.in_current_span());
            }
            Some(call) = calls.join_next() => match call? {
                Ok(Answer::Sent) => {
                    answered += 1;
                    context.status(format!("{answered} answered"));
                }
                Ok(Answer::Crash) => return Err("somebody asked it to crash".into()),
                Err(error) => debug!(%error, "a connection failed"),
            },
        }
    }
}

/// On the same port as before if possible
async fn listen(context: &Context) -> std::io::Result<TcpListener> {
    let at = |port| TcpListener::bind(SocketAddr::from((context.address(), port)));
    let last = context.last_contact().and_then(|c| c["port"].as_u64());
    if let Some(port) = last.and_then(|p| u16::try_from(p).ok()) {
        match at(port).await {
            Ok(listener) => return Ok(listener),
            Err(error) => debug!(port, %error, "can't use the port from before, taking another"),
        }
    }
    at(0).await
}

enum Answer {
    Sent,
    Crash,
}

async fn answer(
    mut stream: TcpStream,
    prefix: &str,
    member: &Node,
    manager: &Manager,
) -> Result<Answer, Cause> {
    let mut line = String::new();
    let mut limited = BufReader::new(&mut stream).take(LONGEST_LINE);
    timeout(TIMEOUT, limited.read_line(&mut line)).await??;
    let text = match line.trim_end() {
        "crash" => return Ok(Answer::Crash),
        "find" => {
            let found = manager.find(&NAME).into_iter();
            let found = found.map(|p| json!({"name": p.member.name, "contact": p.contact}));
            Value::from_iter(found).to_string()
        }
        text => format!("{prefix} {}: {text}", member.name),
    };
    timeout(TIMEOUT, stream.write_all(format!("{text}\n").as_bytes())).await??;
    Ok(Answer::Sent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::defaults_work;

    #[test]
    fn it_works_with_the_defaults_and_can_refuse_others() {
        let mut config: Config = defaults_work(&Echo);
        assert_eq!(config.check(), Ok(()));
        config.prefix = "far too long".into();
        assert!(config.check().is_err());
    }
}
