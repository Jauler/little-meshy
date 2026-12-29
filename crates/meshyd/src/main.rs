//! The daemon: connects core to the Linux layer and libtelio, and answers `meshy`.

use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use meshy_core::control::{Request, Response};
use meshy_core::engine::{self, Handle, Trigger};
use meshy_core::Cause;
use meshy_telio::Telio;
use meshyd::linux::Linux;
use meshyd::settings::{NodeFiles, Settings, SocketPath};
use meshyd::socket;
use tokio::signal::unix::{signal, SignalKind};
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;

/// The little-meshy daemon. Runs in the foreground and logs to stderr.
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(flatten)]
    files: NodeFiles,
    #[command(flatten)]
    socket: SocketPath,
    /// Settings of this machine, by default /etc/meshy/meshyd.toml if it exists
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// What to log, such as "debug" or "info,meshyd=debug". Overrides the settings.
    #[arg(long, value_name = "FILTER", env = "MESHY_LOG")]
    log: Option<String>,
}

fn main() -> std::process::ExitCode {
    let args = Args::parse();
    // The settings hold the log filter, so problems with them can't be logged yet
    let settings = match Settings::read(args.config.as_deref()) {
        Ok(settings) => settings,
        Err(e) => {
            eprintln!("{e}");
            return 1.into();
        }
    };
    let filter = args.log.as_ref().unwrap_or(&settings.log);
    let filter = match EnvFilter::try_new(filter) {
        Ok(filter) => filter,
        Err(e) => {
            eprintln!("can't understand the log filter \"{filter}\": {e}");
            return 1.into();
        }
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    match run(args, settings) {
        Ok(()) => 0.into(),
        Err(e) => {
            error!("{e}");
            1.into()
        }
    }
}

struct Daemon {
    engine: Handle,
    files: NodeFiles,
    config: Option<PathBuf>,
    settings: Settings,
}

impl Daemon {
    /// Reads the files and requests what they say. Returns what couldn't be done yet.
    async fn load(&self) -> Result<Vec<String>, Cause> {
        let network = self.files.read_network()?;
        let key = self.files.read_key()?;
        let settings = Settings::read(self.config.as_deref())?;
        let mut problems = self.engine.request(key, &network).await?;
        if settings != self.settings {
            warn!("the settings changed, which only takes effect after a restart");
            problems.push("restart meshyd to apply the changed settings".into());
        }
        Ok(problems)
    }

    async fn reload(&self) -> Response {
        match self.load().await {
            Ok(problems) => {
                info!("files read again");
                Response::Reloaded(problems)
            }
            Err(e) => {
                warn!("keeping the previous network: {e}");
                Response::Error(e.to_string())
            }
        }
    }

    async fn answer(&self, request: Request) -> Response {
        match request {
            Request::Reload => self.reload().await,
            Request::Status => match self.engine.status().await {
                Ok(Some(status)) => Response::Status(status),
                Ok(None) => Response::Error("meshyd is still starting".into()),
                Err(e) => Response::Error(e.to_string()),
            },
        }
    }
}

#[tokio::main]
async fn run(args: Args, settings: Settings) -> Result<(), Cause> {
    debug!(files = ?args.files, ?settings, "starting");
    let socket_path = args.socket.socket;
    let listener = socket::listen(&socket_path)
        .map_err(|e| format!("can't listen on {}: {e}", socket_path.display()))?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;

    let (engine, inbox) = engine::queue();
    let handle = engine.clone();
    let telio = Telio::new(move || handle.wake(Trigger::LinksChanged), None)?;
    let handle = engine.clone();
    let linux = Linux::new(settings.clone(), move || handle.wake(Trigger::OsChanged))?;
    let mut running = tokio::spawn(engine::run(inbox, telio, linux));

    let daemon = Arc::new(Daemon {
        engine,
        files: args.files,
        config: args.config,
        settings,
    });
    let server = daemon.clone();
    let server = tokio::spawn(socket::serve(listener, move |request| {
        let daemon = server.clone();
        async move { daemon.answer(request).await }
    }));

    // Files that can't be used are fatal now, but not on a later reload
    let mut result = daemon.load().await.map(|_| ());
    while result.is_ok() {
        tokio::select! {
            _ = hangup.recv() => {
                daemon.reload().await;
            }
            _ = terminate.recv() => break,
            _ = interrupt.recv() => break,
            ended = &mut running => {
                let reason = ended.err().map(|e| e.to_string());
                result = Err(format!("the engine ended unexpectedly: {reason:?}").into());
            }
        }
    }

    server.abort();
    daemon.engine.stop();
    if !running.is_finished() {
        running.await?;
    }
    if let Err(error) = std::fs::remove_file(&socket_path) {
        debug!(%error, "can't remove the socket");
    }
    result
}
