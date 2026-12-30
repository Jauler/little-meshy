//! Writes the log to Android's, where `adb logcat -s meshy` shows it.

use std::io::{self, Write};

use meshy_client::{LogFilter, Reports};
use tracing::Level;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::prelude::*;
use tracing_subscriber::EnvFilter;

/// The system cuts longer messages off
const MAX_MESSAGE: usize = 3900;

pub fn start(filter: &str, reports: &Reports) {
    let filter = EnvFilter::try_new(filter).unwrap_or_else(|_| EnvFilter::new("info"));
    let log = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        // The system's log has both already
        .without_time()
        .with_level(false)
        .with_writer(Logcat);
    let log = LogFilter::new(filter).around(log);
    let history = reports.layer();
    // Fails if it was started before, which is fine
    let _ = tracing_subscriber::registry()
        .with(log)
        .with(history)
        .try_init();
}

struct Logcat;
struct Message(Level);

impl<'a> MakeWriter<'a> for Logcat {
    type Writer = Message;
    fn make_writer(&'a self) -> Message {
        Message(Level::INFO)
    }
    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Message {
        Message(*meta.level())
    }
}

impl Write for Message {
    /// Called once per message
    fn write(&mut self, text: &[u8]) -> io::Result<usize> {
        for part in text.trim_ascii_end().chunks(MAX_MESSAGE) {
            write_part(self.0, part);
        }
        Ok(text.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(target_os = "android")]
fn write_part(level: Level, text: &[u8]) {
    use std::ffi::{c_char, c_int, CString};

    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(priority: c_int, tag: *const c_char, text: *const c_char) -> c_int;
    }
    // From android/log.h
    let priority = match level {
        Level::ERROR => 6,
        Level::WARN => 5,
        Level::INFO => 4,
        Level::DEBUG => 3,
        Level::TRACE => 2,
    };
    // Text with a zero byte can't be passed on
    let Ok(text) = CString::new(text) else {
        return;
    };
    // SAFETY: both strings end with a zero byte and are only read during the call
    unsafe { __android_log_write(priority, c"meshy".as_ptr(), text.as_ptr()) };
}

#[cfg(not(target_os = "android"))]
fn write_part(level: Level, text: &[u8]) {
    eprintln!("{level} {}", String::from_utf8_lossy(text));
}
