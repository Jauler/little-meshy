//! `meshy-hub`: hands out the network to its members, and relays between them. Runs on a public server, behind
//! nginx. See `doc/hub.md`.

mod api;
mod client;
mod db;
mod files;
mod links;
mod qr;
mod relay;
mod store;
mod stun;
mod web;

use std::io::{self, ErrorKind, IsTerminal};
use std::net::SocketAddr;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::http::Method;
use axum::middleware::from_fn;
use axum::serve::ListenerExt;
use clap::{Parser, Subcommand};
use meshy_core::config::Stun;
use meshy_core::Cause;
use serde::de::DeserializeOwned;
use tokio::net::{TcpListener, UnixListener};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::Notify;
use tracing::{debug, error, info};
use tracing_subscriber::EnvFilter;

use api::{CreatedInvite, Hub, MemberInfo, NewInvite};
use files::Settings;
use relay::Relay;
use store::{OpenInvite, Store, Time};

/// Hands out the little-meshy network to its members
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Where the running hub can be reached by the other commands
    #[arg(
        long,
        global = true,
        value_name = "FILE",
        default_value = "/run/meshy-hub.sock"
    )]
    socket: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the hub in the foreground. Logs to stderr.
    Run {
        #[arg(long, value_name = "FILE", default_value = "/etc/meshy-hub/hub.toml")]
        config: PathBuf,
        /// Where the hub keeps its key and the members
        #[arg(long, value_name = "FOLDER", default_value = "/var/lib/meshy-hub")]
        state: PathBuf,
        /// What to log, such as "debug". Overrides the settings.
        #[arg(long, value_name = "FILTER", env = "MESHY_LOG")]
        log: Option<String>,
    },
    /// Let one more device join. Prints a token for it, which works once.
    Invite {
        /// What to call the device
        name: String,
        /// How long the invite can be used, at most 168
        #[arg(long)]
        hours: Option<u32>,
    },
    /// Show members and open invites
    List {
        /// For scripts
        #[arg(long)]
        json: bool,
    },
    /// Remove a member, or cancel an open invite
    Remove { name: String },
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    let socket = &args.socket;
    let result = match args.command {
        Command::Run { config, state, log } => run(socket, &config, &state, log).await,
        Command::Invite { name, hours } => invite(socket, name, hours).await,
        Command::List { json } => list(socket, json).await,
        Command::Remove { name } => remove(socket, &name).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn now() -> Time {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |time| time.as_secs())
}

async fn run(socket: &Path, config: &Path, state: &Path, log: Option<String>) -> Result<(), Cause> {
    let settings = Settings::read(config)?;
    let filter = log.as_ref().unwrap_or(&settings.log);
    let filter = EnvFilter::try_new(filter)
        .map_err(|e| format!("can't understand the log filter \"{filter}\": {e}"))?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(io::stderr)
        .init();
    debug!(?settings, "starting");

    // First, because it fails when another hub is running, which might write the files
    let admin = listen(socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    let store = Store::open(&state.join("hub.db"))?;
    let key_file = state.join("key");
    let key = match files::read_key(&key_file)? {
        Some(key) => key,
        // Members only talk to the hub that has the key from their invite
        None if !store.members()?.is_empty() => {
            let file = key_file.display();
            return Err(format!("{file} is missing, but there are members. Restore it.").into());
        }
        None => files::create_key(&key_file)?,
    };
    let devices = TcpListener::bind(settings.listen).await;
    let devices = devices.map_err(|e| format!("can't listen on {}: {e}", settings.listen))?;
    let devices = devices.tap_io(|stream| {
        // Relayed packets shouldn't wait for more to come
        if let Err(error) = stream.set_nodelay(true) {
            debug!(%error, "can't turn off delays");
        }
    });
    let web = match settings.web_listen {
        Some(address) => {
            let listener = TcpListener::bind(address).await;
            Some(listener.map_err(|e| format!("can't listen on {address}: {e}"))?)
        }
        None => None,
    };
    let mut relay_address = settings.relay();
    let stun = match settings.stun_ports {
        Some([port, ping_port]) => {
            // Not the other key, so that either can be replaced alone
            let file = state.join("stun-key");
            let key = match files::read_key(&file)? {
                Some(key) => key,
                None => files::create_key(&file)?,
            };
            let stun = Stun {
                key: key.public(),
                port,
                ping_port,
            };
            let server = stun::Server::start(&key, &stun).await;
            let server = server.map_err(|e| format!("can't answer STUN: {e}"))?;
            relay_address.stun = Some(stun);
            Some(server)
        }
        None => None,
    };
    info!(
        url = settings.url,
        key = %key.public(),
        members = store.members()?.len(),
        listen = %settings.listen,
        web = ?settings.web_listen,
        stun = ?settings.stun_ports,
        "the hub is running"
    );
    let hub = Arc::new(Hub {
        key,
        relay_address,
        relay: Relay::default(),
        url: settings.url,
        invite_lifetime: Time::from(settings.invite_hours) * 3600,
        store: Mutex::new(store),
        reports: Mutex::default(),
        links: Mutex::default(),
        versions: Mutex::default(),
        members_changed: Notify::default(),
        now,
        started_at: now(),
    });
    let web = async {
        match web {
            Some(listener) => {
                let web = web::web(hub.clone()).layer(from_fn(web::not_for_members));
                let web = web.into_make_service_with_connect_info::<SocketAddr>();
                axum::serve(listener, web).await
            }
            None => std::future::pending().await,
        }
    };

    if let Some(server) = stun {
        tokio::spawn(server.run(hub.clone()));
    }

    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let result = tokio::select! {
        r = async { axum::serve(devices, api::devices(hub.clone())).await } => r,
        r = async { axum::serve(admin, api::admin(hub.clone())).await } => r,
        r = web => r,
        _ = terminate.recv() => Ok(()),
        _ = interrupt.recv() => Ok(()),
    };
    // Changes are saved before they are answered, so there is nothing to finish
    info!("stopping");
    if let Err(error) = std::fs::remove_file(socket) {
        error!(%error, "can't remove the socket");
    }
    Ok(result?)
}

/// Fails if another hub answers on this path, and replaces a file that a crash left
fn listen(path: &Path) -> io::Result<UnixListener> {
    match std::os::unix::net::UnixStream::connect(path) {
        Ok(_) => return Err(io::Error::new(ErrorKind::AddrInUse, "a hub is running")),
        // Connecting to an ordinary file is refused as well, and that isn't ours to delete
        Err(e) if e.kind() == ErrorKind::ConnectionRefused => {
            if std::fs::symlink_metadata(path)?.file_type().is_socket() {
                std::fs::remove_file(path)?;
            }
        }
        Err(_) => {}
    }
    let listener = UnixListener::bind(path)?;
    // Whoever can use it can let devices in
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

async fn get<T: DeserializeOwned>(socket: &Path, path: &str) -> Result<T, Cause> {
    let body = client::request(socket, Method::GET, path, None::<&()>).await?;
    Ok(serde_json::from_slice(&body)?)
}

async fn delete(socket: &Path, path: &str) -> Result<(), Cause> {
    client::request(socket, Method::DELETE, path, None::<&()>).await?;
    Ok(())
}

async fn invite(socket: &Path, name: String, hours: Option<u32>) -> Result<(), Cause> {
    let body = NewInvite { name, hours };
    let body = client::request(socket, Method::POST, "/v1/invites", Some(&body)).await?;
    let CreatedInvite { invite, token, .. } = serde_json::from_slice(&body)?;
    // Separate from the token, so that it can be piped to somewhere
    eprintln!(
        "{} gets the address {}. This token works once, for the next {}:",
        invite.name,
        invite.ip,
        duration(invite.expires_at.saturating_sub(now()))
    );
    println!("{token}");
    if io::stderr().is_terminal() {
        eprintln!(
            "\nOr scan it with the phone:\n{}",
            qr::for_terminal(&token)?
        );
    }
    Ok(())
}

async fn list(socket: &Path, json: bool) -> Result<(), Cause> {
    let members: Vec<MemberInfo> = get(socket, "/v1/members").await?;
    let invites: Vec<OpenInvite> = get(socket, "/v1/invites").await?;
    if json {
        let all = serde_json::json!({ "members": members, "invites": invites });
        println!("{}", serde_json::to_string_pretty(&all)?);
    } else {
        print!("{}", table(&members, &invites, now()));
    }
    Ok(())
}

async fn remove(socket: &Path, name: &str) -> Result<(), Cause> {
    let members: Vec<MemberInfo> = get(socket, "/v1/members").await?;
    if let Some(member) = members.iter().find(|m| m.name == name) {
        delete(socket, &format!("/v1/members/{}", member.key.to_url())).await?;
        println!("removed {name}. The others notice when they ask the hub next time.");
        return Ok(());
    }
    let invites: Vec<OpenInvite> = get(socket, "/v1/invites").await?;
    let invite = invites.iter().find(|i| i.name == name);
    let invite = invite.ok_or(format!("there is no member or open invite called {name}"))?;
    delete(socket, &format!("/v1/invites/{}", invite.id)).await?;
    println!("cancelled the invite for {name}");
    Ok(())
}

/// Rounded down, in the largest unit that fits
fn duration(seconds: Time) -> String {
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds / 60),
        3600..172_800 => format!("{} h", seconds / 3600),
        _ => format!("{} days", seconds / 86_400),
    }
}

fn table(members: &[MemberInfo], invites: &[OpenInvite], now: Time) -> String {
    if members.is_empty() && invites.is_empty() {
        return "nobody is here yet, start with meshy-hub invite\n".into();
    }
    let names = members.iter().map(|m| &m.name);
    let names = names.chain(invites.iter().map(|i| &i.name));
    let width = names.map(String::len).max().unwrap_or(0);
    let mut text = String::new();
    for member in members {
        let seen = match member.last_seen {
            _ if member.on_relay => "connected to the relay".into(),
            Some(time) => format!("seen {} ago", duration(now.saturating_sub(time))),
            None => "not seen since the hub started".into(),
        };
        let (name, ip, key) = (&member.name, member.ip, member.key);
        text += &format!("{name:width$}  {ip:15}  {key}  {seen}\n");
    }
    for invite in invites {
        let left = duration(invite.expires_at.saturating_sub(now));
        let (name, ip) = (&invite.name, invite.ip);
        text += &format!("{name:width$}  {ip:15}  invited, {left} left\n");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::Folder;

    #[test]
    fn commands_are_well_formed() {
        use clap::CommandFactory;
        Args::command().debug_assert();
    }

    #[test]
    fn the_table_shows_members_and_invites() {
        let member = |name: &str, n: u8, last_seen| MemberInfo {
            can_route: false,
            name: name.into(),
            ip: [100, 64, 1, n].into(),
            key: [n; 32].into(),
            joined_at: 0,
            last_seen,
            version: None,
            on_relay: n == 3,
            overrides: Default::default(),
            direct: Default::default(),
            applied: api::SettingsUse::Unknown,
            links: None,
            services: vec![],
        };
        let invite = OpenInvite {
            id: "x".into(),
            name: "nas".into(),
            ip: [100, 64, 1, 4].into(),
            expires_at: 10_000,
        };
        let members = [
            member("phone", 1, Some(700)),
            member("laptop", 2, None),
            member("tv", 3, Some(700)),
        ];
        let text = table(&members, &[invite], 1000);
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[0].starts_with("phone   100.64.1.1       AQEB"));
        assert!(lines[0].ends_with("seen 5 min ago"));
        assert!(lines[1].ends_with("not seen since the hub started"));
        assert!(lines[2].ends_with("connected to the relay"));
        assert_eq!(lines[3], "nas     100.64.1.4       invited, 2 h left");
        assert!(table(&[], &[], 0).contains("meshy-hub invite"));
    }

    #[test]
    fn durations_are_short() {
        for (seconds, text) in [
            (59, "59 s"),
            (3599, "59 min"),
            (86_400, "24 h"),
            (200_000, "2 days"),
        ] {
            assert_eq!(duration(seconds), text);
        }
    }

    #[tokio::test]
    async fn only_a_dead_socket_is_replaced() {
        let folder = Folder::new();
        let path = folder.0.join("hub.sock");
        let first = listen(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(listen(&path).unwrap_err().kind(), ErrorKind::AddrInUse);
        drop(first);
        // Other tests start programs, which hold a copy of the socket for a moment
        for _ in 0..100 {
            if std::os::unix::net::UnixStream::connect(&path).is_err() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        listen(&path).unwrap();

        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "not a socket").unwrap();
        assert!(listen(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not a socket");
    }

    #[tokio::test]
    async fn the_commands_explain_what_went_wrong() {
        let folder = Folder::new();
        let path = folder.0.join("hub.sock");
        let error = list(&path, false).await.unwrap_err().to_string();
        assert!(error.contains("is it running?"), "{error}");

        let hub = Arc::new(Hub {
            key: meshy_core::keys::SecretKey::generate().unwrap(),
            url: "https://mesh.example.com".into(),
            relay_address: meshy_core::config::Relay {
                host: "mesh.example.com".into(),
                ip: [192, 0, 2, 1].into(),
                port: 443,
                tls: true,
                stun: None,
            },
            relay: Relay::default(),
            invite_lifetime: 3600,
            store: Mutex::new(Store::open(&folder.0.join("hub.db")).unwrap()),
            reports: Mutex::default(),
            links: Mutex::default(),
            versions: Mutex::default(),
            members_changed: Notify::default(),
            now,
            started_at: 0,
        });
        let listener = listen(&path).unwrap();
        tokio::spawn(async { axum::serve(listener, api::admin(hub)).await });
        invite(&path, "phone".into(), None).await.unwrap();
        let error = invite(&path, "phone".into(), Some(1)).await.unwrap_err();
        assert!(error.to_string().contains("already taken"), "{error}");
        remove(&path, "phone").await.unwrap();
        let error = remove(&path, "phone").await.unwrap_err();
        assert!(error.to_string().contains("no member"), "{error}");
        list(&path, true).await.unwrap();
    }
}
