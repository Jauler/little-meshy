//! Collects the reports of all devices when something went wrong. See `doc/reports.md`.
//!
//! Contact: `{"port": 41233}`, TCP. The sender starts with a line of JSON, [`Start`], and then
//! the file. The answer is one line, "ok" or what the problem is.

use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use std::{fmt, fs};

use meshy_core::manager::{Context, Event, Provider, Running, Service};
use meshy_core::reports::utc;
use meshy_core::services::{Kind, Offer, Rules, ServiceName, ServiceOption};
use meshy_core::Cause;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::task::{spawn_blocking, JoinSet};
use tokio::time::{interval, timeout};
use tracing::{debug, info, warn, Instrument};

use crate::listen;

pub const NAME: ServiceName = ServiceName::fixed("logs");
/// In bytes, compressed
pub const MAX_REPORT: u64 = 5 << 20;

const CONNECT: Duration = Duration::from_secs(10);
/// Enough for the largest report over a slow relay
const TRANSFER: Duration = Duration::from_secs(180);
const MAX_LINE: u64 = 1024;
/// How often old reports are looked for, besides after each new one
const TIDY: Duration = Duration::from_secs(24 * 3600);
const DAY: Duration = Duration::from_secs(24 * 3600);
const ENDING: &str = ".log.gz";
const OLDEST: &str = "The oldest go first.";

#[derive(Debug, Serialize, Deserialize)]
struct Start {
    /// When it was made, in milliseconds since 1970
    time: u64,
    size: u64,
}

/// Hands a report to the device that collects them
pub async fn send(to: &Provider, time: u64, report: &[u8]) -> Result<(), Cause> {
    let port = to.contact["port"].as_u64();
    let port = port.and_then(|p| u16::try_from(p).ok());
    let port = port.ok_or("it doesn't say how to reach it")?;
    let mut stream = timeout(CONNECT, TcpStream::connect((to.member.ip, port))).await??;
    let size = report.len() as u64;
    let start = serde_json::to_string(&Start { time, size })?;
    let talk = async {
        stream.write_all(format!("{start}\n").as_bytes()).await?;
        // It may refuse the report before taking all of it, and says why
        let written = stream.write_all(report).await;
        let answer = read_line(&mut BufReader::new(&mut stream)).await?;
        match answer.as_str() {
            "ok" => Ok(()),
            "" => Err(match written {
                Ok(()) => "it closed the connection".into(),
                Err(e) => Cause::from(e),
            }),
            problem => Err(problem.into()),
        }
    };
    timeout(TRANSFER, talk).await?
}

async fn read_line(reader: &mut (impl AsyncBufReadExt + Unpin)) -> io::Result<String> {
    let mut line = String::new();
    reader.take(MAX_LINE).read_line(&mut line).await?;
    Ok(line.trim_end().to_owned())
}

pub struct Logs {
    /// Where they are kept if the admin doesn't choose anything else
    folder: String,
}

impl Logs {
    pub fn new(folder: &str) -> Self {
        Self {
            folder: folder.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Config {
    folder: PathBuf,
    max_gb: u64,
    keep_days: u32,
}

impl Service for Logs {
    fn describe(&self) -> Offer {
        let number = |name: &str, label: &str, help: &str, max, unit: &str, default| {
            let kind = Kind::Number {
                min: 1,
                max,
                unit: unit.into(),
                default,
            };
            option(name, label, help, kind)
        };
        let folder = Kind::Text {
            max_length: 200,
            default: self.folder.clone(),
        };
        Offer {
            name: NAME,
            title: "Log collector".into(),
            help: "Keeps the logs that devices send when something goes wrong.".into(),
            is_single: true,
            can_reload: true,
            options: vec![
                option("folder", "Folder", "Where they are kept.", folder),
                number("max_gb", "Storage limit", OLDEST, 10_000, "GB", 10),
                number("keep_days", "Keep them for", "", 3650, "days", 30),
            ],
            rules: Rules::default(),
        }
    }

    fn run(&self, context: Context) -> Running<'_> {
        Box::pin(run(context))
    }
}

fn option(name: &str, label: &str, help: &str, kind: Kind) -> ServiceOption {
    ServiceOption {
        name: name.into(),
        label: label.into(),
        help: help.into(),
        kind,
    }
}

async fn run(mut context: Context) -> Result<(), Cause> {
    let mut config: Config = context.config()?;
    let mut kept = tidy(&config).await?;
    let listener = listen(&context).await?;
    let contact = json!({"port": listener.local_addr()?.port()});
    context.ready(contact.clone());
    context.status(kept.to_string());

    let mut arriving = JoinSet::new();
    let mut time_to_tidy = interval(TIDY);
    loop {
        tokio::select! {
            event = context.next() => match event {
                Event::Reload => {
                    let new: Config = context.config()?;
                    match tidy(&new).await {
                        Ok(now) => {
                            (config, kept) = (new, now);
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
                let folder = config.folder.clone();
                let take = async move { take(stream, &folder, &member.name).await };
                arriving.spawn(take.in_current_span());
                continue;
            }
            Some(taken) = arriving.join_next() => match taken? {
                Ok(file) => {
                    info!(%file, "a report arrived");
                    kept = tidy(&config).await?;
                }
                Err(error) => {
                    warn!(%error, "a report didn't arrive");
                    continue;
                }
            },
            _ = time_to_tidy.tick() => kept = tidy(&config).await?,
        }
        context.status(kept.to_string());
    }
}

/// Returns the name of the file
async fn take(mut stream: TcpStream, folder: &Path, member: &str) -> Result<String, Cause> {
    let taken = timeout(TRANSFER, receive(&mut stream, folder, member)).await?;
    let answer = match &taken {
        Ok(_) => "ok".into(),
        Err(problem) => problem.to_string().replace('\n', " "),
    };
    let answer = format!("{answer}\n");
    timeout(CONNECT, stream.write_all(answer.as_bytes())).await??;
    taken
}

async fn receive(stream: &mut TcpStream, folder: &Path, member: &str) -> Result<String, Cause> {
    let mut reader = BufReader::new(stream);
    let Start { time, size } = serde_json::from_str(&read_line(&mut reader).await?)?;
    if size > MAX_REPORT {
        return Err(format!("the report is larger than {MAX_REPORT} bytes").into());
    }
    let mut report = vec![0; usize::try_from(size)?];
    reader.read_exact(&mut report).await?;
    // The same report has the same name, if it's sent again because the answer got lost
    let name = file_name(time, member);
    let path = folder.join(&name);
    spawn_blocking(move || {
        let new = path.with_extension("new");
        fs::write(&new, report)?;
        fs::rename(new, path)
    })
    .await??;
    Ok(name)
}

/// Sorts by time, and works on every file system
fn file_name(time: u64, member: &str) -> String {
    let date = utc(time / 1000).replace(' ', "_").replace(':', "-");
    format!("{date}.{:03}_{member}{ENDING}", time % 1000)
}

/// For the hub's page
#[derive(Debug, Default, PartialEq, Eq)]
struct Kept {
    count: usize,
    bytes: u64,
}

impl fmt::Display for Kept {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reports = if self.count == 1 { "report" } else { "reports" };
        write!(
            f,
            "{} {reports}, {} MB",
            self.count,
            self.bytes.div_ceil(1 << 20)
        )
    }
}

async fn tidy(config: &Config) -> Result<Kept, Cause> {
    let config = config.clone();
    let folder = config.folder.display().to_string();
    let tidied = spawn_blocking(move || tidy_now(&config, SystemTime::now())).await?;
    tidied.map_err(|e| format!("can't use the folder {folder}: {e}").into())
}

/// Makes the folder if needed, and removes what is too old or too much. Other files in there
/// are left alone.
fn tidy_now(config: &Config, now: SystemTime) -> io::Result<Kept> {
    if !config.folder.is_absolute() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "it has to start with /",
        ));
    }
    make_folder(&config.folder)?;
    let mut reports = vec![];
    for entry in fs::read_dir(&config.folder)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().ends_with(ENDING) {
            let data = entry.metadata()?;
            // Not the time in the name, as a device's clock may be wrong
            reports.push((data.modified()?, data.len(), entry.path()));
        }
    }
    // The newest first
    reports.sort_by(|a, b| b.cmp(a));
    let mut kept = Kept::default();
    let mut fits = true;
    for (arrived, size, path) in reports {
        let age = now.duration_since(arrived).unwrap_or_default();
        // After one that doesn't, no older one stays, even if it's smaller
        fits &= kept.bytes + size <= config.max_gb << 30;
        if fits && age < DAY * config.keep_days {
            kept.count += 1;
            kept.bytes += size;
        } else {
            debug!(path = %path.display(), ?age, fits, "removing a report");
            fs::remove_file(path)?;
        }
    }
    Ok(kept)
}

/// Logs tell a lot about a network, so others can't read them
fn make_folder(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true).mode(0o700).create(folder)?;
    // Better now than when the first report arrives
    let test = folder.join("test.new");
    fs::write(&test, "")?;
    fs::remove_file(test)
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use tokio::net::TcpListener;

    use super::*;
    use crate::tests::defaults_work;

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let name = format!("meshy-services-{}-{name}", std::process::id());
            Self(std::env::temp_dir().join(name))
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn the_defaults_work() {
        let config: Config = defaults_work(&Logs::new("/some/folder"));
        assert_eq!(config.folder, Path::new("/some/folder"));
        assert_eq!((config.max_gb, config.keep_days), (10, 30));
    }

    #[test]
    fn only_old_reports_are_removed() {
        let folder = Folder::new("tidy");
        let mut config = Config {
            folder: folder.0.join("a/b"),
            max_gb: 1,
            keep_days: 2,
        };
        let now = SystemTime::now();
        assert_eq!(tidy_now(&config, now).unwrap(), Kept::default());

        let days = |n: u32| now - DAY * n;
        let file = |name: &str, age: u32, size: u64| {
            let file = fs::File::create(config.folder.join(name)).unwrap();
            // Takes no space on the disk
            file.set_len(size).unwrap();
            file.set_modified(days(age)).unwrap();
        };
        file("1.log.gz", 3, 10);
        file("2.log.gz", 1, 10);
        file("3.log.gz", 0, 1 << 20);
        file("holiday.jpg", 400, 10);
        let kept = tidy_now(&config, now).unwrap();
        assert_eq!((kept.count, kept.bytes), (2, (1 << 20) + 10));
        assert_eq!(kept.to_string(), "2 reports, 2 MB");
        assert!(config.folder.join("holiday.jpg").exists());

        file("4.log.gz", 0, (1 << 30) - 100);
        let kept = tidy_now(&config, now + Duration::from_secs(1)).unwrap();
        assert_eq!(kept.count, 1, "only one of the large ones fits");

        config.folder = "relative".into();
        assert!(tidy_now(&config, now).is_err());
    }

    #[tokio::test]
    async fn a_report_arrives_as_it_was_sent() {
        let folder = Folder::new("send");
        make_folder(&folder.0).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let to: Provider = serde_json::from_value(json!({
            "name": "logs",
            "member": {"name": "nas", "ip": "127.0.0.1",
                       "key": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE="},
            "contact": {"port": listener.local_addr().unwrap().port()},
        }))
        .unwrap();
        let place = folder.0.clone();
        let server = tokio::spawn(async move {
            let mut taken = vec![];
            for _ in 0..3 {
                let (stream, _) = listener.accept().await.unwrap();
                taken.push(
                    take(stream, &place, "phone")
                        .await
                        .map_err(|e| e.to_string()),
                );
            }
            taken
        });

        send(&to, 1_798_632_309_007, b"hello").await.unwrap();
        let large = vec![0; MAX_REPORT as usize + 1];
        let refused = send(&to, 0, &large).await.unwrap_err();
        assert!(!refused.to_string().is_empty());
        send(&to, 1_798_632_309_007, b"again").await.unwrap();

        let name = "2026-12-30_12-05-09.007_phone.log.gz";
        let taken = server.await.unwrap();
        assert_eq!((&taken[0], &taken[2]), (&Ok(name.into()), &Ok(name.into())));
        assert!(taken[1].is_err());
        assert_eq!(fs::read(folder.0.join(name)).unwrap(), b"again");
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);

        let nowhere = Provider {
            contact: json!({}),
            ..to
        };
        assert!(send(&nowhere, 0, b"").await.is_err());
    }
}
