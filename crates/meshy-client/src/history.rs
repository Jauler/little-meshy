//! The log of the last hours at debug level, which explains problems that nobody expected.
//! It's apart from the normal log, which is for people.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// In milliseconds
const KEEP: u64 = 2 * 3600 * 1000;
const PIECE: u64 = 10 * 60 * 1000;
/// In bytes
const MAX_TOTAL: u64 = 20 << 20;
const MAX_PIECE: u64 = MAX_TOTAL / 10;
const ENDING: &str = "log";

/// Milliseconds since 1970
pub fn now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    u64::try_from(now.unwrap_or(Duration::ZERO).as_millis()).unwrap_or_default()
}

/// Files that together hold the last hours. Their names are when they begin.
pub struct History {
    folder: PathBuf,
    current: Mutex<Option<Piece>>,
}

struct Piece {
    file: File,
    began: u64,
    size: u64,
}

impl History {
    /// What an earlier run wrote is part of it
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            current: Mutex::default(),
        }
    }

    /// Written at once, so that a crash loses nothing
    pub fn write(&self, text: &[u8], now: u64) -> io::Result<()> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        let is_full = |p: &Piece| {
            // Also if the clock was set back
            p.size >= MAX_PIECE || now < p.began || now - p.began >= PIECE
        };
        if current.as_ref().is_none_or(is_full) {
            // First, as this also has to work after a failure below
            *current = None;
            let path = self.folder.join(format!("{now:013}.{ENDING}"));
            let file = File::options().create(true).append(true).open(path)?;
            self.tidy(now)?;
            *current = Some(Piece {
                file,
                began: now,
                size: 0,
            });
        }
        if let Some(piece) = current.as_mut() {
            piece.file.write_all(text)?;
            piece.size += text.len() as u64;
        }
        Ok(())
    }

    /// The oldest first
    pub fn pieces(&self) -> io::Result<Vec<PathBuf>> {
        Ok(list(&self.folder, ENDING)?
            .into_iter()
            .map(|(_, p)| p)
            .collect())
    }

    fn tidy(&self, now: u64) -> io::Result<()> {
        let pieces = list(&self.folder, ENDING)?;
        // A piece ends when the next one begins, and the last one is still needed
        let ends = pieces.iter().skip(1).map(|(began, _)| *began);
        let mut total = 0;
        for ((_, path), end) in pieces.iter().zip(ends).rev() {
            total += fs::metadata(path)?.len();
            if end + KEEP < now || total > MAX_TOTAL - MAX_PIECE {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

/// Files that have a number as their name, sorted by it
pub fn list(folder: &Path, ending: &str) -> io::Result<Vec<(u64, PathBuf)>> {
    let mut found = vec![];
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        let number = path.file_stem().and_then(|n| n.to_str()?.parse().ok());
        if let (Some(number), true) = (number, path.extension().is_some_and(|e| e == ending)) {
            found.push((number, path));
        }
    }
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::tests::Folder;

    const START: u64 = 1_800_000_000_000;
    const MINUTE: u64 = 60_000;

    fn history(folder: &Folder) -> History {
        fs::create_dir_all(&folder.0).unwrap();
        History::new(folder.0.clone())
    }

    fn text(history: &History) -> String {
        let pieces = history.pieces().unwrap();
        let read = |p: &PathBuf| fs::read_to_string(p).unwrap();
        pieces.iter().map(read).collect()
    }

    #[test]
    fn it_holds_the_last_two_hours() {
        let folder = Folder::new("hours");
        for minute in 0..180 {
            // Like a device that restarts now and then
            let history = history(&folder);
            for second in [0, 30] {
                let time = START + minute * MINUTE + second * 1000;
                history
                    .write(format!("{minute}\n").as_bytes(), time)
                    .unwrap();
            }
        }
        let text = text(&history(&folder));
        let first: u64 = text.lines().next().unwrap().parse().unwrap();
        assert!((50..=60).contains(&first), "{first}");
        assert!(text.ends_with("179\n179\n"));
    }

    #[test]
    fn a_run_uses_one_file_for_ten_minutes() {
        let folder = Folder::new("pieces");
        let history = history(&folder);
        for minute in 0..25 {
            history.write(b"x", START + minute * MINUTE).unwrap();
        }
        assert_eq!(history.pieces().unwrap().len(), 3);
        history.write(b"x", START).unwrap();
        history.write(b"x", START).unwrap();
        assert_eq!(text(&history).len(), 27, "the clock was set back");
    }

    #[test]
    fn it_never_gets_large() {
        let folder = Folder::new("large");
        let history = history(&folder);
        let line = vec![b'x'; 100_000];
        for second in 0..400 {
            history.write(&line, START + second * 1000).unwrap();
        }
        let size = |p: PathBuf| fs::metadata(p).unwrap().len();
        let total: u64 = history.pieces().unwrap().into_iter().map(size).sum();
        assert!((MAX_TOTAL / 2..=MAX_TOTAL).contains(&total), "{total}");
    }

    #[test]
    fn it_goes_on_after_a_failure() {
        let folder = Folder::new("failure");
        let history = History::new(folder.0.join("later"));
        assert!(history.write(b"a", START).is_err());
        fs::create_dir_all(folder.0.join("later")).unwrap();
        history.write(b"b", START).unwrap();
        assert_eq!(text(&history), "b");
    }
}
