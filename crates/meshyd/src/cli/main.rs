//! `meshy`, the command line tool.

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use meshy_core::config::node_block;
use meshy_core::control::{Request, Response};
use meshy_core::status::{Link, Status};
use meshy_core::Cause;
use meshyd::settings::{NodeFiles, SocketPath};
use meshyd::socket;

/// Sets up and shows the little-meshy network
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Create this machine's key and print its entry for the network file
    Init {
        /// What to call this machine
        #[arg(long)]
        name: String,
        /// Its mesh address, such as 100.64.1.1
        #[arg(long)]
        ip: String,
        #[command(flatten)]
        files: NodeFiles,
    },
    /// Check the network file. Doesn't need the daemon.
    Check {
        #[command(flatten)]
        files: NodeFiles,
    },
    /// Make the daemon read its files again
    Reload {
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
    tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::WARN)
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
        Command::Init { name, ip, files } => init(&name, &ip, &files),
        Command::Check { files } => check(&files),
        Command::Reload { socket } => match ask(&socket, &Request::Reload)? {
            Response::Reloaded(problems) => {
                println!("reloaded");
                for problem in problems {
                    eprintln!("not done yet: {problem}");
                }
                Ok(())
            }
            other => Err(unexpected(other)),
        },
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

fn init(name: &str, ip: &str, files: &NodeFiles) -> Result<(), Cause> {
    let (key, new) = files.read_or_create_key()?;
    let what = if new { "created" } else { "kept the existing" };
    let path = files.key.display();
    // Separate from the entry, so that it can be redirected into the file
    eprintln!("{what} key {path}. Add this to the network file on every machine:");
    print!("{}", node_block(name, ip, &key.public()));
    Ok(())
}

fn check(files: &NodeFiles) -> Result<(), Cause> {
    let network = files.read_network()?;
    println!(
        "{} is valid, nodes: {}, relays: {}",
        files.network.display(),
        network.nodes.len(),
        network.relays.len()
    );
    // Without root the key can't be read, but the rest is still worth checking
    match files.read_key() {
        Ok(key) => println!(
            "this machine is {}",
            network.mesh_for(&key.public())?.node.name
        ),
        Err(e) => eprintln!("didn't check that this machine is listed: {e}"),
    }
    Ok(())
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
            Link::Relay => "through relay",
            Link::Direct => "direct",
        };
        text += &format!("{:width$}  {:15}  {link}{endpoint}\n", peer.name, peer.ip);
    }
    for problem in &status.problems {
        text += &format!("problem: {problem}\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshy_core::status::PeerStatus;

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
        let text = table(&status);
        assert!(text.contains("no relay, not running"));
        assert!(text.ends_with("problem: no luck\n"));
    }
}
