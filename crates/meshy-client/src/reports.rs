//! Reports of problems: the logs of the last hours, sent to the device that collects them.
//! What causes one is in [`meshy_core::reports`]. See `doc/reports.md`.

use std::fmt::{self, Debug};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use std::{fs, mem};

use flate2::write::GzEncoder;
use flate2::Compression;
use meshy_core::control::Reported;
use meshy_core::engine::Handle;
use meshy_core::manager::Manager;
use meshy_core::reports::{utc, Flap, Flaps, Header, Limits, Reason};
use meshy_core::settings::LogLevel;
use meshy_core::status::Status;
use meshy_core::Cause;
use meshy_services::logs::{self, MAX_REPORT};
use serde_json::Value;
use tokio::sync::{mpsc, watch, Notify};
use tokio::task::spawn_blocking;
use tokio::time::{sleep, timeout, Instant};
use tracing::field::{Field, Visit};
use tracing::{debug, error, info, warn, Event, Subscriber};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::fmt::format::{DefaultFields, Writer};
use tracing_subscriber::fmt::{FormatFields, MakeWriter};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::EnvFilter;

use crate::filter::LogFilter;
use crate::history::{list, now, History};
use crate::FileError;

/// What the history has at debug level. neptun would write a line for each packet. The others
/// write down all that the kernel says, each second, which was 70 to 90% of the history. The names
/// that apps look up are nobody's business, and the last two would write down each of them.
const DETAILED: &str = "debug,neptun=info,neli=info,telio_wg::wg=info,\
    telio_network_monitors=info,telio_dns=info,hickory=error";
/// What causes a report. neptun also calls it an error when somebody sends it a wrong packet,
/// such as one of a session from before a restart.
const ERRORS: &str = "error,neptun=off";
/// In bytes. Those that can't be sent yet, the oldest go first.
const MAX_WAITING: u64 = 1 << 30;
const ENDING: &str = "gz";
/// The first pause after sending failed. Each further one is twice as long.
const RETRY: Duration = Duration::from_secs(60);
const LONGEST_RETRY: Duration = Duration::from_secs(3600);
/// How long someone who asked for a report waits for it to be sent
const PATIENCE: Duration = Duration::from_secs(25);
/// In characters
const MAX_TEXT: usize = 1000;

/// Keeps the history and makes reports from it. Cheap to clone.
#[derive(Clone)]
pub struct Reports(Arc<Inner>);

struct Inner {
    folder: PathBuf,
    history: History,
    /// What goes into the history
    filter: LogFilter,
    level: Mutex<LogLevel>,
    /// Tells what only this platform knows
    system: Box<dyn Fn() -> Value + Send + Sync>,
    /// Held while the file with the limits is in use
    limits: Mutex<()>,
    /// Held while a report is written, as others could choose the same name for theirs
    saving: Mutex<()>,
    errors: mpsc::Sender<Reason>,
    /// Taken by [`run`](Reports::run)
    caught: Mutex<Option<mpsc::Receiver<Reason>>>,
    /// There is something new to send
    added: Notify,
    attempts: watch::Sender<Attempt>,
}

/// How sending went the last time
#[derive(Debug, Clone, Default)]
struct Attempt {
    count: u64,
    /// Who collects the reports
    to: String,
    problem: Option<String>,
}

impl Reports {
    /// If the folder can't be used, everything else has to work nevertheless. Then there is
    /// no history, and reports fail with the reason.
    pub fn new(folder: PathBuf, system: impl Fn() -> Value + Send + Sync + 'static) -> Self {
        let (errors, caught) = mpsc::channel(16);
        let reports = Self(Arc::new(Inner {
            history: History::new(folder.clone()),
            folder,
            filter: LogFilter::new(history_filter(LogLevel::default())),
            level: Mutex::default(),
            system: Box::new(system),
            limits: Mutex::default(),
            saving: Mutex::default(),
            errors,
            caught: Mutex::new(Some(caught)),
            added: Notify::new(),
            attempts: watch::Sender::default(),
        }));
        if let Err(e) = make_folder(&reports.waiting_folder()) {
            // This is part of the log, so it can't be logged yet
            eprintln!("can't keep logs for reports: {e}");
        }
        reports
    }

    /// How detailed the history is from now on. What it has already stays.
    pub fn set_level(&self, level: LogLevel) {
        let mut current = self.0.level.lock().unwrap_or_else(PoisonError::into_inner);
        if *current == level {
            return;
        }
        info!(from = ?*current, to = ?level, "changing the level of the log for reports");
        *current = level;
        self.0.filter.replace(history_filter(level));
    }

    /// Writes the history, and makes a report when there is an error. For all of the program's
    /// log, whatever the normal one shows.
    pub fn layer<S>(&self) -> impl Layer<S>
    where
        S: Subscriber + for<'a> LookupSpan<'a>,
    {
        // With `and_then`, the filter for errors would count for the history as well
        let history = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .fmt_fields(Fields(DefaultFields::new()))
            .with_writer(HistoryWriter(self.clone()));
        let history = self.0.filter.clone().around(history);
        let errors = Errors(self.0.errors.clone());
        let errors = LogFilter::new(EnvFilter::new(ERRORS)).around(errors);
        vec![history.boxed(), errors.boxed()]
    }

    /// Makes a report that somebody asked for, and tries to send it. [`run`](Self::run) has to
    /// be running.
    pub async fn ask(&self, text: String, status: Option<Status>) -> Result<Reported, Cause> {
        let mut attempts = self.0.attempts.subscribe();
        let before = attempts.borrow().count;
        let reports = self.clone();
        let path = spawn_blocking(move || reports.save(asked(text), status)).await??;
        self.0.added.notify_one();
        // The first one may have begun before the report was there
        let done = |a: &Attempt| a.count > before && (a.problem.is_some() || !path.exists());
        let attempt = timeout(PATIENCE, attempts.wait_for(done)).await;
        let attempt = attempt.map(|a| a.map(|a| a.clone()));
        Ok(match attempt {
            _ if path.exists() => Reported::Waiting(match attempt {
                Ok(Ok(Attempt {
                    problem: Some(problem),
                    ..
                })) => problem,
                _ => "it takes longer than usual".into(),
            }),
            Ok(Ok(attempt)) => Reported::Sent(attempt.to),
            _ => Reported::Sent(self.0.attempts.borrow().to.clone()),
        })
    }

    /// Makes a report that somebody asked for, to be sent by the next [`run`](Self::run)
    pub fn keep(&self, text: String) -> Result<(), FileError> {
        self.save(asked(text), None)?;
        self.0.added.notify_one();
        Ok(())
    }

    /// For the start of the program, if the run before didn't end as it should
    pub fn crashed(&self, how: String) {
        self.automatic(Reason::Crash { how }, None);
    }

    /// Makes reports when something goes wrong, and sends all of them. Runs until it's dropped.
    pub async fn run(self, engine: Handle, manager: Manager) {
        let caught = lock(&self.0.caught).take();
        tokio::join!(self.watch(engine, caught), self.deliver(manager));
    }

    async fn watch(&self, engine: Handle, mut caught: Option<mpsc::Receiver<Reason>>) {
        let mut seen = engine.seen();
        let mut flaps = Flaps::default();
        loop {
            let reasons = tokio::select! {
                Some(reason) = next(&mut caught) => vec![reason],
                Ok(()) = seen.changed() => {
                    let now = seen.borrow_and_update().clone();
                    let flaps = flaps.look(&now, Instant::now());
                    if flaps.is_empty() {
                        continue;
                    }
                    let status = engine.status().await.ok().flatten();
                    flaps.into_iter().map(|f| reason(f, status.as_ref())).collect()
                }
                else => return debug!("the engine has stopped, nothing to watch any more"),
            };
            let status = engine.status().await.ok().flatten();
            for reason in reasons {
                let (reports, status) = (self.clone(), status.clone());
                let _ = spawn_blocking(move || reports.automatic(reason, status)).await;
            }
        }
    }

    fn automatic(&self, reason: Reason, status: Option<Status>) {
        if !self.allow(&reason) {
            return debug!(%reason, "not reporting it, as there were enough reports");
        }
        info!(%reason, "making a report");
        match self.save(reason, status) {
            Ok(_) => self.0.added.notify_one(),
            Err(e) => warn!("can't make a report: {e}"),
        }
    }

    fn allow(&self, reason: &Reason) -> bool {
        let _guard = lock(&self.0.limits);
        let path = self.0.folder.join("limits.json");
        // Without the file or with a broken one, a few reports too many do no harm
        let text = fs::read(&path).unwrap_or_default();
        let mut limits: Limits = serde_json::from_slice(&text).unwrap_or_default();
        let allowed = limits.allow(reason, now() / 1000);
        if allowed {
            let written = serde_json::to_vec(&limits).map_err(io::Error::from);
            if let Err(error) = written.and_then(|text| fs::write(&path, text)) {
                // Otherwise a crash could fill the disk
                warn!(%error, "can't remember that there was a report, so not making one");
                return false;
            }
        }
        allowed
    }

    fn waiting_folder(&self) -> PathBuf {
        self.0.folder.join("reports")
    }

    /// Returns the file. It takes a while, so don't call it where nothing may block.
    fn save(&self, reason: Reason, status: Option<Status>) -> Result<PathBuf, FileError> {
        let folder = self.waiting_folder();
        let error = |e: io::Error| FileError::new(&folder, e);
        let time = now();
        let header = Header {
            reason,
            time: utc(time / 1000),
            version: env!("CARGO_PKG_VERSION").into(),
            status,
            system: (self.0.system)(),
        };
        let header = serde_json::to_string_pretty(&header).map_err(|e| error(e.into()))?;
        let pieces = self.0.history.pieces().map_err(error)?;
        let report = compress(&header, &pieces).map_err(error)?;

        let _saving = lock(&self.0.saving);
        let paths = (time..).map(|t| folder.join(format!("{t:013}.{ENDING}")));
        let path = paths.into_iter().find(|p| !p.exists());
        let path = path.ok_or_else(|| error(io::ErrorKind::AlreadyExists.into()))?;
        let new = path.with_extension("new");
        fs::write(&new, &report).map_err(error)?;
        fs::rename(new, &path).map_err(error)?;
        debug!(path = %path.display(), size = report.len(), "the report is saved");
        self.trim().map_err(error)?;
        Ok(path)
    }

    fn trim(&self) -> io::Result<()> {
        let mut total = 0;
        for (_, path) in list(&self.waiting_folder(), ENDING)?.iter().rev() {
            total += fs::metadata(path)?.len();
            if total > MAX_WAITING {
                info!(path = %path.display(), "removing a report, too many are waiting");
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    /// Sends what waits, now and whenever something changes
    async fn deliver(&self, mut manager: Manager) {
        let mut failures = 0;
        loop {
            let sent = self.send_all(&manager).await;
            let is_there = !manager.find(&logs::NAME).is_empty();
            let wait = match &sent {
                Ok(_) => {
                    failures = 0;
                    None
                }
                Err(problem) => {
                    debug!("{problem}, reports have to wait");
                    let wait = RETRY * 2u32.pow(failures);
                    failures = (failures + 1).min(10);
                    // Without a collector there is nothing to try
                    is_there.then_some(wait.min(LONGEST_RETRY))
                }
            };
            self.0.attempts.send_modify(|attempt| {
                attempt.count += 1;
                attempt.problem = None;
                match sent {
                    Ok(Some(to)) => attempt.to = to,
                    Ok(None) => {}
                    Err(problem) => attempt.problem = Some(problem.to_string()),
                }
            });
            if wait.is_some() {
                // It may have moved
                manager.refresh().await;
            }
            tokio::select! {
                () = self.0.added.notified() => {}
                () = manager.changed() => {}
                () = sleep(wait.unwrap_or(LONGEST_RETRY)), if wait.is_some() => {}
            }
        }
    }

    /// Returns who has them now, if there were any
    async fn send_all(&self, manager: &Manager) -> Result<Option<String>, Cause> {
        let mut to = None;
        // Again for each, as more may be added in the meantime
        while let Some((time, path)) = list(&self.waiting_folder(), ENDING)?.into_iter().next() {
            let collector = manager.find(&logs::NAME).into_iter().next();
            let collector = collector.ok_or("no device collects logs at the moment")?;
            let name = &collector.member.name;
            let report = fs::read(&path)?;
            let sent = logs::send(&collector, time, &report).await;
            sent.map_err(|e| format!("{name}, which collects logs, didn't take it: {e}"))?;
            info!(to = %name, reason = "it waited", size = report.len(), "sent a report");
            fs::remove_file(&path)?;
            to = Some(name.clone());
        }
        Ok(to)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Never, once there is nothing to wait for
async fn next(caught: &mut Option<mpsc::Receiver<Reason>>) -> Option<Reason> {
    caught.as_mut()?.recv().await
}

fn asked(text: String) -> Reason {
    Reason::Asked {
        text: text.trim().chars().take(MAX_TEXT).collect(),
    }
}

fn reason(flap: Flap, status: Option<&Status>) -> Reason {
    match flap {
        Flap::Relay => Reason::Relay,
        Flap::Path(key) => {
            let peer = status.and_then(|s| s.peers.iter().find(|p| p.key == key));
            Reason::Path {
                peer: peer.map_or_else(|| key.to_string(), |p| p.name.clone()),
            }
        }
    }
}

fn make_folder(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
}

/// The header, an empty line, and the logs. Leaves out the oldest if it's too much.
fn compress(header: &str, pieces: &[PathBuf]) -> io::Result<Vec<u8>> {
    for skipped in 0..=pieces.len() {
        let mut encoder = GzEncoder::new(vec![], Compression::default());
        write!(encoder, "{header}\n\n")?;
        for piece in pieces.iter().skip(skipped) {
            match fs::File::open(piece) {
                Ok(mut file) => {
                    io::copy(&mut file, &mut encoder)?;
                }
                // It got too old in the meantime
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        let report = encoder.finish()?;
        if report.len() as u64 <= MAX_REPORT {
            return Ok(report);
        }
    }
    Err(io::Error::other(
        "the report is too large, even without logs",
    ))
}

#[derive(Clone)]
struct HistoryWriter(Reports);

impl<'a> MakeWriter<'a> for HistoryWriter {
    type Writer = Self;
    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

impl Write for HistoryWriter {
    /// Called once per line. A full disk is no reason to fail, and can't be logged here.
    fn write(&mut self, text: &[u8]) -> io::Result<usize> {
        let _ = self.0 .0.history.write(text, now());
        Ok(text.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Of a type of its own, as layers with the same one share the text, and the colors in it
struct Fields(DefaultFields);

impl<'w> FormatFields<'w> for Fields {
    fn format_fields<R: RecordFields>(&self, writer: Writer<'w>, fields: R) -> fmt::Result {
        self.0.format_fields(writer, fields)
    }
}

fn history_filter(level: LogLevel) -> EnvFilter {
    EnvFilter::new(match level {
        LogLevel::Debug => DETAILED,
        LogLevel::Info => "info,hickory=error",
        LogLevel::Warn => "warn,hickory=error",
    })
}

struct Errors(mpsc::Sender<Reason>);

impl<S: Subscriber> Layer<S> for Errors {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let data = event.metadata();
        let mut text = Text::default();
        event.record(&mut text);
        let place = format!("{}:{}", data.target(), data.line().unwrap_or_default());
        // If there are too many at once, the first ones say enough
        let _ = self.0.try_send(Reason::Error {
            message: text.0,
            place,
        });
    }
}

/// The message, then the other fields
#[derive(Default)]
struct Text(String);

impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            let rest = mem::take(&mut self.0);
            self.0 = format!("{value:?}{rest}");
        } else {
            self.0 += &format!(" {field}={value:?}");
        }
    }
}

/// A panic ends the program, so this is the last chance to have it in the history. The next
/// start reports it.
pub fn log_panics() {
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        // First, in case that the log is what failed
        usual(panic);
        error!("{panic}");
    }));
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use flate2::read::GzDecoder;
    use meshy_core::engine;
    use meshy_core::member::Contact;
    use serde_json::json;
    use tracing_subscriber::prelude::*;

    use super::*;
    use crate::state::tests::Folder;

    fn reports(folder: &Folder) -> Reports {
        Reports::new(folder.0.join("logs"), || json!({"cards": 1}))
    }

    fn waiting(reports: &Reports) -> Vec<String> {
        let read = |(_, path): (u64, PathBuf)| {
            let mut text = String::new();
            let file = fs::File::open(path).unwrap();
            GzDecoder::new(file).read_to_string(&mut text).unwrap();
            text
        };
        let found = list(&reports.waiting_folder(), ENDING).unwrap();
        found.into_iter().map(read).collect()
    }

    #[test]
    fn a_report_has_the_reason_and_the_debug_log() {
        let folder = Folder::new("report");
        let reports = reports(&folder);
        let log = tracing_subscriber::registry().with(reports.layer());
        tracing::subscriber::with_default(log, || {
            let span = tracing::info_span!("service", name = "echo");
            span.in_scope(|| debug!(size = 5, "a detail"));
            tracing::trace!("too much");
        });
        reports.keep(" it's slow\n".into()).unwrap();
        reports.keep(String::new()).unwrap();

        let all = waiting(&reports);
        assert_eq!(all.len(), 2);
        let (header, log) = all[0].split_once("\n\n").unwrap();
        let header: Header = serde_json::from_str(header).unwrap();
        let text = "it's slow".into();
        assert_eq!(header.reason, Reason::Asked { text });
        assert_eq!(header.system, json!({"cards": 1}));
        assert!(log.contains("DEBUG service{name=\"echo\"}: "), "{log}");
        assert!(log.contains("a detail size=5\n"), "{log}");
        assert!(!log.contains("too much"), "{log}");
    }

    #[test]
    fn the_history_follows_its_level() {
        let folder = Folder::new("level");
        let reports = reports(&folder);
        let log = tracing_subscriber::registry().with(reports.layer());
        tracing::subscriber::with_default(log, || {
            let lines = |at: &str| {
                debug!("a detail at {at}");
                info!("news at {at}");
                warn!("trouble at {at}");
            };
            for (level, at) in [
                (LogLevel::Info, "info"),
                (LogLevel::Warn, "warn"),
                (LogLevel::Debug, "debug"),
            ] {
                reports.set_level(level);
                // Asking for the same again changes nothing
                reports.set_level(level);
                lines(at);
            }
        });
        reports.keep(String::new()).unwrap();
        let log = &waiting(&reports)[0];
        let has = |text: &str| log.contains(text);
        assert!(!has("a detail at info") && has("news at info"), "{log}");
        assert!(!has("news at warn") && has("trouble at warn"), "{log}");
        assert!(has("a detail at debug"), "{log}");
        assert_eq!(log.matches("changing the level").count(), 2, "{log}");
    }

    #[test]
    fn names_that_apps_look_up_are_not_kept() {
        let folder = Folder::new("names");
        let reports = reports(&folder);
        let log = tracing_subscriber::registry().with(reports.layer());
        tracing::subscriber::with_default(log, || {
            for level in [LogLevel::Debug, LogLevel::Info, LogLevel::Warn] {
                reports.set_level(level);
                debug!(target: "telio_dns::forward", "forwarding lookup: secret.example");
                info!(target: "hickory_server::server", "query: secret.example");
                warn!(target: "hickory_proto::xfer", "no answer for secret.example");
                warn!(target: "telio_dns::forward", "a lookup failed");
            }
        });
        reports.keep(String::new()).unwrap();
        let log = &waiting(&reports)[0];
        assert!(!log.contains("secret"), "{log}");
        assert_eq!(log.matches("a lookup failed").count(), 3, "{log}");
    }

    #[test]
    fn a_crash_is_reported_once() {
        let folder = Folder::new("crash");
        for _ in 0..3 {
            reports(&folder).crashed("killed".into());
        }
        let all = waiting(&reports(&folder));
        assert_eq!(all.len(), 1);
        assert!(all[0].contains("killed"));
    }

    #[tokio::test(start_paused = true)]
    async fn errors_are_reported_and_wait_for_a_collector() {
        let folder = Folder::new("errors");
        let reports = reports(&folder);
        let (engine, _inbox) = engine::queue();
        let (manager, _runner) = meshy_core::manager::new(vec![], Contact::default());
        let log = tracing_subscriber::registry().with(reports.layer());
        tracing::subscriber::with_default(log, || {
            for _ in 0..2 {
                tracing::error!(target: "neptun::device", "a wrong packet");
                // While its text is made, another line is logged. libtelio has some of those.
                let nested = || {
                    debug!("inside");
                    5
                };
                debug!("only a detail {}", nested());
                tracing::error!(code = 7, "it broke");
            }
        });
        // Nobody answers questions about the status
        drop(_inbox);
        let task = tokio::spawn(reports.clone().run(engine, manager));
        let asked = reports.ask("hello".into(), None).await.unwrap();
        let why = "no device collects logs at the moment";
        assert_eq!(asked, Reported::Waiting(why.into()));
        for _ in 0..1000 {
            if waiting(&reports).len() == 2 {
                break;
            }
            tokio::task::yield_now().await;
            std::thread::sleep(Duration::from_millis(1));
        }
        let all = waiting(&reports).concat();
        assert!(all.contains("it broke code=7"), "{all}");
        assert_eq!(all.matches("\"kind\": \"error\"").count(), 1);
        task.abort();
    }

    #[test]
    fn reports_at_the_same_time_are_all_kept() {
        let folder = Folder::new("together");
        let reports = reports(&folder);
        std::thread::scope(|scope| {
            for thread in 0..8 {
                let reports = &reports;
                scope.spawn(move || {
                    for n in 0..5 {
                        reports.keep(format!("{thread} {n}")).unwrap();
                    }
                });
            }
        });
        assert_eq!(waiting(&reports).len(), 40);
    }

    #[test]
    fn a_large_history_is_cut() {
        let folder = Folder::new("cut");
        let reports = reports(&folder);
        // Can't be compressed
        let mut state = 1u32;
        let mut noise = |_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        };
        let pieces = ["1", "2"].map(|n| reports.0.folder.join(format!("{n}.log")));
        for piece in &pieces {
            let noise: Vec<u8> = (0..3 << 20).map(&mut noise).collect();
            fs::write(piece, noise).unwrap();
        }
        let size = compress("", &pieces).unwrap().len();
        assert!((3 << 20..4 << 20).contains(&size), "{size}");
    }
}
