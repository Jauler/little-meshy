//! The daemon: connects core to the Linux layer and libtelio, and answers `meshy`.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;

use clap::Parser;
use meshy_client::{log_panics, LogFilter, Reports, Session, State};
use meshy_core::control::{Request, Response, Token};
use meshy_core::engine::{self, Trigger};
use meshy_core::manager::Service;
use meshy_core::Cause;
use meshy_services::{Clipboard, Echo, Files, Logs};
use meshy_telio::Telio;
use meshyd::crash::Marker;
use meshyd::desktop::Desktop;
use meshyd::downloads::Downloads;
use meshyd::linux::{self, Linux};
use meshyd::settings::{Settings, SocketPath, StateFolder};
use meshyd::socket::{self, Asker};
use meshyd::system;
use tokio::signal::unix::{signal, SignalKind};
use tracing::{debug, error, info};
use tracing_subscriber::prelude::*;
use tracing_subscriber::EnvFilter;

/// The little-meshy daemon. Runs in the foreground and logs to stderr.
#[derive(Parser)]
#[command(version)]
struct Args {
    #[command(flatten)]
    state: StateFolder,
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
    let logs = args.state.state.join("logs");
    let reports = Reports::new(logs, system::describe);
    let log = tracing_subscriber::fmt::layer()
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr);
    let log = LogFilter::new(filter).around(log);
    let history = reports.layer();
    tracing_subscriber::registry()
        .with(log)
        .with(history)
        .init();
    log_panics();

    match run(args, settings, reports) {
        Ok(()) => 0.into(),
        Err(e) => {
            error!("{e}");
            1.into()
        }
    }
}

/// What this machine can do for the others
fn services(settings: &Settings, socket: &SocketPath) -> Vec<Arc<dyn Service>> {
    let mut services: Vec<Arc<dyn Service>> = vec![
        Arc::new(Logs::new("/var/lib/meshy/collected")),
        Arc::new(Clipboard::new(Desktop::new(socket))),
        Arc::new(Files::new(Downloads::new())),
    ];
    if settings.test_services {
        services.push(Arc::new(Echo));
    }
    services
}

async fn answer(session: &Session, asker: Asker, request: Request) -> Response {
    let result = match request {
        Request::Join(_) | Request::Leave { .. } if asker != Asker::Owner => {
            Err("only root can change which network this device is in".into())
        }
        Request::Join(Token(invite)) => session.join(&invite).await.map(Response::Joined),
        Request::Leave { force } => session.leave(force).await.map(|()| Response::Done),
        Request::Refresh => {
            session.refresh();
            Ok(Response::Done)
        }
        // Anyone who may see the status may also say that it's bad
        Request::Report(text) => session.report(text).await.map(Response::Reported),
        Request::Status => match session.status().await {
            Ok(Some(status)) => Ok(Response::Status(Box::new(status))),
            Ok(None) => Err(session.problem().await.into()),
            Err(e) => Err(e.into()),
        },
    };
    result.unwrap_or_else(|e| {
        debug!("refused: {e}");
        Response::Error(e.to_string())
    })
}

/// For the tests. In release builds, this signal ends the program, as it does by default.
#[cfg(debug_assertions)]
fn break_on_signal(telio: &Telio) -> std::io::Result<()> {
    let mut asked = signal(SignalKind::user_defined1())?;
    let break_it = telio.breaker();
    tokio::spawn(async move {
        while asked.recv().await.is_some() {
            info!("asked to break libtelio by a signal");
            break_it();
        }
    });
    Ok(())
}

#[tokio::main]
async fn run(args: Args, settings: Settings, reports: Reports) -> Result<(), Cause> {
    debug!(state = ?args.state, ?settings, "starting");
    let socket_path = args.socket.socket.clone();
    let listener = socket::listen(&socket_path)
        .map_err(|e| format!("can't listen on {}: {e}", socket_path.display()))?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;

    // Not before it's sure that no other daemon runs, which would look like a crash
    let marker = args.state.state.join("logs/running");
    let (marker, crash) = Marker::set(marker);
    if let Some(how) = crash {
        // It compresses the logs, and the start shouldn't wait for that
        let reports = reports.clone();
        tokio::task::spawn_blocking(move || reports.crashed(how));
    }

    let (engine, inbox) = engine::queue();
    let handle = engine.clone();
    let telio = Telio::new(move || handle.wake(Trigger::LinksChanged), None)?;
    #[cfg(debug_assertions)]
    break_on_signal(&telio)?;
    let services = services(&settings, &args.socket);
    let handle = engine.clone();
    let linux = Linux::new(settings, move || handle.wake(Trigger::OsChanged))?;
    let mut running = tokio::spawn(engine::run(inbox, telio, linux));

    // A state that can't be read is fatal, instead of looking like there is none
    let session = Arc::new(
        Session::new(
            engine.clone(),
            State::new(args.state.state),
            services,
            reports,
            Arc::new(linux::keep_outside),
        )
        .await?,
    );
    let for_server = session.clone();
    let server = tokio::spawn(socket::serve(listener, move |asker, request| {
        let session = for_server.clone();
        async move { answer(&session, asker, request).await }
    }));

    let mut result = Ok(());
    while result.is_ok() {
        tokio::select! {
            _ = hangup.recv() => {
                info!("asked to refresh by a signal");
                session.refresh();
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
    session.stop().await;
    engine.stop();
    if !running.is_finished() {
        running.await?;
    }
    if let Err(error) = std::fs::remove_file(&socket_path) {
        debug!(%error, "can't remove the socket");
    }
    if result.is_ok() {
        if let Err(error) = marker.clear() {
            debug!(%error, "the next start will take this for a crash");
        }
    }
    result
}
