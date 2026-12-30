//! The clipboard of a Wayland desktop, with the protocol "wlr-data-control". Unlike the usual one,
//! it also works for programs without a window. sway and KDE have it, GNOME doesn't.

use std::collections::VecDeque;
use std::io::{ErrorKind, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream as StdStream;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use meshy_core::Cause;
use meshy_services::clipboard::MAX_TEXT;
use tokio::io::{AsyncReadExt, Interest};
use tokio::net::unix::pipe;
use tokio::net::UnixStream;
use tokio::time::timeout;
use tracing::debug;
use wayland_client::backend::WaylandError;
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_registry::WlRegistry, wl_seat::WlSeat};
use wayland_client::{
    delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};
use wayland_protocols_wlr::data_control::v1::client::{
    zwlr_data_control_device_v1::{self, ZwlrDataControlDeviceV1 as Device},
    zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 as DataManager,
    zwlr_data_control_offer_v1::{self, ZwlrDataControlOfferV1 as RawOffer},
    zwlr_data_control_source_v1::{self, ZwlrDataControlSourceV1 as Source},
};

/// What text is called, the best first
const TEXT: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];
/// Marks what we put there, or it would be sent back
const OURS: &str = "application/x-little-meshy";
/// KeePassXC and others add this to passwords
const SECRET: &str = "x-kde-passwordManagerHint";
/// File managers add these to files. The text is only their path on this machine.
const FILES: [&str; 2] = [
    "x-special/gnome-copied-files",
    "application/x-kde-cutselection",
];
/// For the program that owns the text to hand it over
const READ: Duration = Duration::from_secs(5);

/// Something that was copied, of which only the types are known yet
pub struct Offer {
    raw: RawOffer,
    types: Types,
}

type Types = Arc<Mutex<Vec<String>>>;

/// What to do with a copy, judging by its types
#[derive(Debug, PartialEq, Eq)]
enum Content {
    /// Its text can be read as this type
    Text(&'static str),
    Ours,
    /// Not to be shared, for this reason
    Private(&'static str),
}

fn content(types: &[String]) -> Content {
    let has = |name: &str| types.iter().any(|t| t == name);
    if has(OURS) {
        return Content::Ours;
    }
    if has(SECRET) {
        return Content::Private("it's marked as secret");
    }
    if FILES.into_iter().any(has) {
        return Content::Private("these are files, not text");
    }
    match TEXT.into_iter().find(|t| has(t)) {
        Some(name) => Content::Text(name),
        None => Content::Private("it isn't text"),
    }
}

/// The text of a copy, still to be read from the program that owns it. Programs like `wl-copy` end
/// when they can't write all of it, and the clipboard is empty then. So it's only asked for when
/// it's needed, and then read to its end.
pub struct Pending {
    offer: Offer,
    name: &'static str,
    connection: Connection,
}

impl Pending {
    pub async fn read(self) -> Result<String, Cause> {
        let (reader, writer) = std::io::pipe()?;
        self.offer.raw.receive(self.name.into(), writer.as_fd());
        self.connection.flush()?;
        // Or the end would never come
        drop(writer);
        let reader = pipe::Receiver::from_owned_fd(OwnedFd::from(reader))?;
        let mut bytes = vec![];
        let mut limited = reader.take(MAX_TEXT as u64);
        let read = timeout(READ, limited.read_to_end(&mut bytes)).await;
        read.map_err(|_| "the program with the text doesn't hand it over")??;
        let more = tokio::io::copy(&mut limited.into_inner(), &mut tokio::io::sink()).await?;
        if more > 0 {
            return Err(format!("it's longer than {} KB", MAX_TEXT / 1000).into());
        }
        Ok(String::from_utf8(bytes).map_err(|_| "it isn't UTF-8")?)
    }
}

impl Offer {
    fn content(&self) -> Content {
        content(&self.types.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for Offer {
    fn drop(&mut self) {
        self.raw.destroy();
    }
}

#[derive(Default)]
struct State {
    /// Copies that weren't looked at yet, with nothing for an empty clipboard
    changes: VecDeque<Option<Offer>>,
    is_finished: bool,
}

/// Somebody has copied something
pub enum Copy {
    /// The text can be read
    Text(Pending),
    /// It shouldn't be shared, for this reason
    Private(&'static str),
}

pub struct Clipboard {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    manager: DataManager,
    device: Device,
    readable: UnixStream,
}

impl Clipboard {
    pub fn open() -> Result<Self, Cause> {
        let connection = Connection::connect_to_env()
            .map_err(|e| format!("can't connect to the Wayland desktop: {e}"))?;
        let (globals, queue) = registry_queue_init::<State>(&connection)?;
        let handle = queue.handle();
        // From version 2 on it also tells about the text that is merely selected
        let manager: DataManager = globals.bind(&handle, 1..=1, ()).map_err(|_| {
            "this desktop doesn't let programs without a window use the clipboard. GNOME is \
             like that, sway and KDE aren't."
        })?;
        let seat: WlSeat = globals.bind(&handle, 1..=1, ())?;
        let device = manager.get_data_device(&seat, &handle, ());
        // The same socket once more, only to wait for it. Tokio wants it to be non-blocking, which
        // also changes the other one, but wayland-client never lets a call block anyway.
        let readable = StdStream::from(connection.as_fd().try_clone_to_owned()?);
        readable.set_nonblocking(true)?;
        let readable = UnixStream::from_std(readable)?;
        let mut clipboard = Self {
            connection,
            queue,
            state: State::default(),
            manager,
            device,
            readable,
        };
        // What is there at the start
        clipboard.queue.roundtrip(&mut clipboard.state)?;
        Ok(clipboard)
    }

    /// What was there before, once after opening. Nothing if it's empty or came from here.
    pub fn first(&mut self) -> Result<Option<Copy>, Cause> {
        let mut last = None;
        while let Some(change) = self.state.changes.pop_front() {
            last = self.look(change);
        }
        Ok(last)
    }

    /// Waits until somebody else copies something. Can be dropped while it waits.
    pub async fn next(&mut self) -> Result<Copy, Cause> {
        loop {
            while let Some(change) = self.state.changes.pop_front() {
                if let Some(copy) = self.look(change) {
                    return Ok(copy);
                }
            }
            if self.state.is_finished {
                return Err("the desktop doesn't share its clipboard any more".into());
            }
            self.connection.flush()?;
            if let Some(guard) = self.queue.prepare_read() {
                self.readable.readable().await?;
                let read = || match guard.read() {
                    Ok(_) => Ok(()),
                    Err(WaylandError::Io(error)) => Err(error),
                    Err(error) => Err(std::io::Error::other(error)),
                };
                match self.readable.try_io(Interest::READABLE, read) {
                    Err(error) if error.kind() != ErrorKind::WouldBlock => return Err(error.into()),
                    _ => {}
                }
            }
            self.queue.dispatch_pending(&mut self.state)?;
        }
    }

    fn look(&self, change: Option<Offer>) -> Option<Copy> {
        let Some(offer) = change else {
            debug!("the clipboard is empty now");
            return None;
        };
        let content = offer.content();
        debug!(?content, "the clipboard has changed");
        match content {
            Content::Ours => None,
            Content::Private(why) => Some(Copy::Private(why)),
            Content::Text(name) => Some(Copy::Text(Pending {
                offer,
                name,
                connection: self.connection.clone(),
            })),
        }
    }

    /// Puts something there, for as long as this program runs
    pub fn set(&mut self, text: String) -> Result<(), Cause> {
        let handle = self.queue.handle();
        let source = self.manager.create_data_source(&handle, Arc::from(text));
        for name in TEXT.into_iter().chain([OURS]) {
            source.offer(name.into());
        }
        self.device.set_selection(Some(&source));
        Ok(self.connection.flush()?)
    }
}

impl Dispatch<Device, ()> for State {
    fn event(
        state: &mut Self,
        _: &Device,
        event: zwlr_data_control_device_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_data_control_device_v1::Event;
        match event {
            Event::Selection { id } => {
                let offer = id.and_then(|raw| {
                    let types = raw.data::<Types>()?.clone();
                    Some(Offer { raw, types })
                });
                state.changes.push_back(offer);
            }
            Event::Finished => state.is_finished = true,
            _ => {}
        }
    }

    event_created_child!(State, Device, [
        zwlr_data_control_device_v1::EVT_DATA_OFFER_OPCODE => (RawOffer, Types::default()),
    ]);
}

impl Dispatch<RawOffer, Types> for State {
    fn event(
        _: &mut Self,
        _: &RawOffer,
        event: zwlr_data_control_offer_v1::Event,
        types: &Types,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_data_control_offer_v1::Event::Offer { mime_type } = event {
            let mut types = types.lock().unwrap_or_else(PoisonError::into_inner);
            types.push(mime_type);
        }
    }
}

impl Dispatch<Source, Arc<str>> for State {
    fn event(
        _: &mut Self,
        source: &Source,
        event: zwlr_data_control_source_v1::Event,
        text: &Arc<str>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use zwlr_data_control_source_v1::Event;
        match event {
            Event::Send { mime_type, fd } => {
                debug!(mime_type, "somebody pastes it");
                let text = text.clone();
                // It takes as long as the other program wants, or forever
                std::thread::spawn(move || {
                    if let Err(error) = std::fs::File::from(fd).write_all(text.as_bytes()) {
                        debug!(%error, "the other program didn't want all of it");
                    }
                });
            }
            Event::Cancelled => source.destroy(),
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore DataManager);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_text_that_is_meant_for_others_is_shared() {
        let content = |types: &[&str]| {
            let types: Vec<_> = types.iter().map(|&t| t.to_owned()).collect();
            super::content(&types)
        };
        let best = content(&["STRING", "text/html", "text/plain;charset=utf-8"]);
        assert_eq!(best, Content::Text("text/plain;charset=utf-8"));
        assert_eq!(content(&["text/plain"]), Content::Text("text/plain"));
        assert_eq!(content(&["text/plain", OURS]), Content::Ours);
        for private in [
            &["text/plain", SECRET][..],
            &[
                "text/uri-list",
                "text/plain",
                "x-special/gnome-copied-files",
            ],
            &["image/png"],
            &[],
        ] {
            assert!(matches!(content(private), Content::Private(_)));
        }
    }
}
