//! `meshy`, the command line tool.

mod clipboard;
mod desktop;
mod send;
mod wayland;

use std::ffi::OsString;
use std::io::IsTerminal;
use std::net::Ipv4Addr;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use meshy_core::control::{Reported, Request, Response, Token};
use meshy_core::services::ServiceState;
use meshy_core::status::{Link, Status};
use meshy_core::Cause;
use meshyd::settings::SocketPath;
use meshyd::socket;
use tracing_subscriber::filter::{EnvFilter, LevelFilter};

/// Sets up and shows the little-meshy network
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Connect this desktop's clipboard with the other devices. Start it with the desktop.
    Clipboard {
        #[command(flatten)]
        socket: SocketPath,
    },
    /// Send what is on this desktop's clipboard to the other devices, or another text
    Copy {
        /// Instead of the clipboard. With "-" it's read from the input.
        text: Vec<String>,
        #[command(flatten)]
        socket: SocketPath,
    },
    /// Join a network with an invite from its hub
    Join {
        /// The invite. Without it you're asked, which keeps it out of the shell's history.
        invite: Option<String>,
        #[command(flatten)]
        socket: SocketPath,
    },
    /// Leave the network. Coming back needs a new invite.
    Leave {
        /// Also if the hub can't be told. It keeps listing this machine then.
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        socket: SocketPath,
    },
    /// Print the newest text that was copied on any device
    Paste {
        #[command(flatten)]
        socket: SocketPath,
    },
    /// Ask the hub for changes now instead of within the next minutes
    Refresh {
        #[command(flatten)]
        socket: SocketPath,
    },
    /// Report a problem: sends the logs of the last two hours to the device that collects them
    Report {
        /// What went wrong. It helps to find the right place in the logs.
        text: Vec<String>,
        #[command(flatten)]
        socket: SocketPath,
    },
    /// Send files to another device: meshy send photo.jpg notes.txt laptop
    ///
    /// Without anything, it lists the devices that take files.
    Send {
        /// The files, and then the name of the device
        #[arg(value_name = "FILES... DEVICE")]
        what: Vec<OsString>,
        /// Choose the device in a window. For file managers, so only the files come after it.
        #[arg(long)]
        ask: bool,
        #[command(flatten)]
        socket: SocketPath,
    },
    /// Show this machine's connections
    Status {
        /// For scripts
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        socket: SocketPath,
    },
}

fn main() -> ExitCode {
    let filter = EnvFilter::builder().with_default_directive(LevelFilter::WARN.into());
    tracing_subscriber::fmt()
        // The same variable as for meshyd
        .with_env_filter(filter.with_env_var("MESHY_LOG").from_env_lossy())
        .with_writer(std::io::stderr)
        .without_time()
        .with_target(false)
        .init();
    match run(Args::parse().command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run(command: Command) -> Result<(), Cause> {
    match command {
        Command::Clipboard { socket } => clipboard::watch(&socket),
        Command::Copy { text, socket } => clipboard::copy(&text, &socket),
        Command::Paste { socket } => clipboard::paste(&socket),
        Command::Join { invite, socket } => {
            let invite = invite.map_or_else(read_invite, Ok)?;
            match ask(&socket, &Request::Join(Token(invite)))? {
                Response::Joined(node) => {
                    println!("joined as {}, {}", node.name, node.ip);
                    Ok(())
                }
                other => Err(unexpected(other)),
            }
        }
        Command::Leave { force, socket } => done(ask(&socket, &Request::Leave { force })?),
        Command::Refresh { socket } => done(ask(&socket, &Request::Refresh)?),
        Command::Report { text, socket } => {
            match ask(&socket, &Request::Report(text.join(" ")))? {
                Response::Reported(Reported::Sent(to)) => println!("the report was sent to {to}"),
                Response::Reported(Reported::Waiting(why)) => {
                    println!("the report is saved and will be sent later: {why}");
                }
                other => return Err(unexpected(other)),
            }
            Ok(())
        }
        Command::Send { what, ask, socket } if ask => send::send_from_desktop(what, &socket),
        Command::Send { what, socket, .. } => send::send(what, &socket),
        Command::Status { json, socket } => match ask(&socket, &Request::Status)? {
            Response::Status(status) if json => {
                println!("{}", serde_json::to_string_pretty(&status)?);
                Ok(())
            }
            Response::Status(status) => {
                print!("{}", table(&status));
                Ok(())
            }
            other => Err(unexpected(other)),
        },
    }
}

fn ask(socket: &SocketPath, request: &Request) -> Result<Response, Cause> {
    let path = &socket.socket;
    socket::ask(path, request).map_err(|e| {
        let path = path.display();
        match e.kind() {
            std::io::ErrorKind::PermissionDenied => {
                format!("not allowed to use {path}. Use root, or join the group meshy.").into()
            }
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
                format!("meshyd isn't running, nothing answers on {path}").into()
            }
            _ => format!("can't talk to meshyd on {path}: {e}").into(),
        }
    })
}

fn unexpected(response: Response) -> Cause {
    match response {
        Response::Error(e) => e.into(),
        other => format!("unexpected answer from meshyd: {other:?}").into(),
    }
}

fn done(response: Response) -> Result<(), Cause> {
    match response {
        Response::Done => Ok(()),
        other => Err(unexpected(other)),
    }
}

fn read_invite() -> Result<String, Cause> {
    if std::io::stdin().is_terminal() {
        eprint!("Paste the invite: ");
    }
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

fn table(status: &Status) -> String {
    let this = format!("{} (this node)", status.name);
    let names = status.peers.iter().map(|p| p.name.len());
    let width = names.chain([this.len()]).max().unwrap_or(0);
    let relay = if status.relay_connected {
        "relay connected"
    } else {
        "no relay"
    };
    let tunnel = status.tunnel.as_deref().unwrap_or("not running");
    let mut text = format!("{this:width$}  {:15}  {relay}, {tunnel}\n", status.ip);
    for peer in &status.peers {
        let endpoint = peer.endpoint.map(|e| format!("  {e}")).unwrap_or_default();
        let link = match peer.link {
            Link::Offline => "offline",
            Link::Idle => "idle",
            Link::Relay => "through relay",
            Link::Direct => "direct",
        };
        text += &format!("{:width$}  {:15}  {link}{endpoint}\n", peer.name, peer.ip);
    }
    if let Some(domain) = &status.top_level_domain {
        text += &format!(
            "names end with .{domain}, such as {}.{domain}\n",
            status.name
        );
    }
    text += &networks(status);
    for service in &status.services {
        let state = match service.state {
            ServiceState::Starting => "starting",
            ServiceState::Running => "running",
            ServiceState::Stopping => "stopping",
            ServiceState::Failed => "failed",
            ServiceState::Ended => "ended",
        };
        text += &format!("service {}: {state}", service.name);
        let details = service.problem.iter().chain([&service.status]);
        for detail in details.filter(|d| !d.is_empty()) {
            text += &format!(", {detail}");
        }
        text += "\n";
    }
    let others = status.providers.iter();
    for provider in others.filter(|p| p.member.key != status.key) {
        text += &format!("service {}: on {}\n", provider.name, provider.member.name);
    }
    for problem in &status.problems {
        text += &format!("problem: {problem}\n");
    }
    text
}

/// What is reached through others, and what others reach through this node
fn networks(status: &Status) -> String {
    let mut text = String::new();
    for peer in &status.peers {
        for network in &peer.networks {
            text += &format!("network {network}: through {}", peer.name);
            let hidden = status.networks.hidden.iter();
            let by: Vec<_> = hidden
                .filter(|h| h.network == *network)
                .map(|h| h.by.to_string())
                .collect();
            if !by.is_empty() {
                text += &format!(", but this machine has its own route to {}", by.join(", "));
            }
            text += "\n";
        }
    }
    let gateway = status.networks.gateway.as_ref();
    for access in &status.gateway_to {
        let name = |ip: &Ipv4Addr| status.peers.iter().find(|p| p.ip == *ip).map(|p| &*p.name);
        let names: Vec<_> = access.from.iter().filter_map(name).collect();
        let who = if names.is_empty() {
            "nobody".into()
        } else {
            names.join(", ")
        };
        text += &format!("network {}: open for {who}", access.network);
        if gateway.is_some_and(|g| g.unknown.contains(&access.network)) {
            text += ", but the only way there is the one to the internet";
        }
        text += "\n";
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshy_core::keys::PublicKey;
    use meshy_core::status::PeerStatus;
    use serde_json::json;

    #[test]
    fn commands_are_well_formed() {
        use clap::CommandFactory;
        Args::command().debug_assert();
    }

    #[test]
    fn the_table_shows_every_peer_and_problem() {
        let peer = |name: &str, n: u8, link, endpoint: Option<&str>| PeerStatus {
            name: name.into(),
            ip: [100, 64, 1, n].into(),
            key: [n; 32].into(),
            link,
            endpoint: endpoint.map(|e| e.parse().unwrap()),
            networks: vec![],
        };
        let mut status = Status {
            name: "laptop".into(),
            ip: [100, 64, 1, 1].into(),
            key: [1; 32].into(),
            tunnel: Some("neptun".into()),
            relay_connected: true,
            peers: vec![
                peer("server", 2, Link::Relay, None),
                peer("phone", 13, Link::Direct, Some("192.0.2.9:41234")),
                peer("nas", 4, Link::Offline, None),
            ],
            top_level_domain: None,
            settings_problem: None,
            services: vec![],
            providers: vec![],
            gateway_to: vec![],
            networks: Default::default(),
            problems: vec![],
        };
        assert_eq!(
            table(&status),
            "\
laptop (this node)  100.64.1.1       relay connected, neptun
server              100.64.1.2       through relay
phone               100.64.1.13      direct  192.0.2.9:41234
nas                 100.64.1.4       offline
"
        );
        status.tunnel = None;
        status.relay_connected = false;
        status.problems = vec!["no luck".into()];
        status.top_level_domain = Some("meshy".into());
        let text = table(&status);
        assert!(text.contains("\nnames end with .meshy, such as laptop.meshy\n"));
        assert!(text.contains("no relay, not running"));
        assert!(text.ends_with("problem: no luck\n"));
    }

    #[test]
    fn the_table_shows_networks_in_both_directions() {
        let peer = |name: &str, n: u8, networks: &[&str]| {
            json!({"name": name, "ip": format!("100.64.1.{n}"), "key": PublicKey::from([n; 32]),
                   "link": "relay", "endpoint": null, "networks": networks})
        };
        let nas = peer("nas", 2, &["192.168.1.0/24", "10.0.0.0/8"]);
        let phone = peer("phone", 3, &[]);
        let access = |network, from: &[&str]| json!({"network": network, "from": from});
        let status = json!({
            "name": "laptop", "ip": "100.64.1.1", "key": PublicKey::from([1; 32]),
            "tunnel": null, "relay_connected": true, "problems": [], "peers": [nas, phone],
            "gateway_to": [access("172.16.0.0/16", &["100.64.1.2", "100.64.1.3"]),
                           access("172.17.0.0/16", &[])],
            "networks": {
                "hidden": [{"network": "10.0.0.0/8", "by": "10.1.0.0/16"}],
                "gateway": {"unknown": ["172.17.0.0/16"], "problem": null},
            },
        });
        let text = table(&serde_json::from_value(status).unwrap());
        let networks: Vec<_> = text.lines().skip(3).collect();
        assert_eq!(
            networks,
            [
                "network 192.168.1.0/24: through nas",
                "network 10.0.0.0/8: through nas, but this machine has its own route to 10.1.0.0/16",
                "network 172.16.0.0/16: open for nas, phone",
                "network 172.17.0.0/16: open for nobody, but the only way there is the one to the internet",
            ]
        );
    }

    #[test]
    fn the_table_shows_services_here_and_elsewhere() {
        let on = |name: &str, n: u8| {
            json!({"name": "logs", "contact": {"port": 5},
                   "member": {"name": name, "ip": "100.64.1.1", "key": PublicKey::from([n; 32])}})
        };
        let report = |name, problem: Option<&str>, status| {
            json!({"name": name, "state": "running", "config_id": "a", "problem": problem,
                   "contact": null, "status": status})
        };
        let status = json!({
            "name": "laptop", "ip": "100.64.1.1", "key": PublicKey::from([1; 32]),
            "tunnel": null, "relay_connected": true, "peers": [], "problems": [],
            "services": [report("logs", None, "9 GB free"), report("echo", Some("too long"), "")],
            "providers": [on("laptop", 1), on("server", 2)],
        });
        let text = table(&serde_json::from_value(status).unwrap());
        let services: Vec<_> = text.lines().skip(1).collect();
        assert_eq!(
            services,
            [
                "service logs: running, 9 GB free",
                "service echo: running, too long",
                "service logs: on server"
            ]
        );
    }
}
