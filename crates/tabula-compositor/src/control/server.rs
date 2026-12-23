use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::{
            fs::{DirBuilderExt, FileTypeExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
};

use tabula_scene::Layout;

use super::{
    MAX_LINE_BYTES,
    framing::{Line, LineBuffer},
    message::{Event, OpenWindow, PROTOCOL_VERSION, Request, to_line},
};

/// How much unread output a controller may leave before it is taken to be stuck and dropped.
const MAX_UNSENT_BYTES: usize = 1024 * 1024;

/// How much one [`Server::read`] takes from the connection.
pub const MAX_READ_BYTES: usize = 64 * 1024;

/// What a connection is told when the compositor already has a controller.
pub const REFUSAL: &str = "a controller is already connected";

/// The compositor's end of the control channel.
///
/// Nothing here blocks or waits: the owner watches the listening socket and the controller's
/// connection for readability and calls [`accept`](Self::accept) and [`read`](Self::read) when
/// they are, and calls [`flush`](Self::flush) regularly.
pub struct Server {
    listener: UnixListener,
    path: PathBuf,
    controller: Option<Controller>,
    connections: u64,
    /// Held for as long as the socket is this server's.
    _lock: File,
}

struct Controller {
    id: ConnectionId,
    stream: UnixStream,
    received: LineBuffer,
    unsent: Vec<u8>,
}

/// Tells one connection from the next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConnectionId(u64);

/// What became of a connection [`Server::accept`] took.
#[derive(Debug)]
pub enum Arrival {
    /// It is the controller now and has been greeted.
    Controller(Accepted),
    /// There is a controller already; it was told so and closed.
    Refused,
}

/// A controller that has just connected and been greeted.
#[derive(Debug)]
pub struct Accepted {
    pub id: ConnectionId,
    /// A second handle to the connection, for watching it for readability.
    pub stream: UnixStream,
}

/// What [`Server::read`] found.
#[derive(Debug, Default, PartialEq)]
pub struct Incoming {
    /// The requests that arrived, oldest first.
    pub requests: Vec<Request>,
    /// The connection is over, or is no longer the controller's, and has nothing more to give.
    pub closed: bool,
}

impl Incoming {
    /// The layout these requests leave in force, if they set one. Every layout replaces the one
    /// before it, so only the last is worth arranging by.
    pub fn into_layout(self) -> Option<Layout> {
        self.requests
            .into_iter()
            .map(|Request::SetLayout { layout }| layout)
            .next_back()
    }
}

impl Server {
    /// Listens at `path`, taking the place of a socket left behind by a compositor that is gone.
    /// Fails if another server is listening there, or if the file there is not a socket.
    ///
    /// Which of the two it is is told from a lock on `<path>.lock`, held for as long as the
    /// server lives, and never by connecting: the server that is there would take the
    /// connection for a controller. Six bytes must be left of the length a socket path may
    /// have.
    pub fn bind(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let lock = lock(&path)?;

        match fs::symlink_metadata(&path) {
            Ok(metadata) if !metadata.file_type().is_socket() => {
                return Err(in_use(&path, "is not a socket"));
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let listener = bind_private(&path)?;
        listener.set_nonblocking(true)?;

        Ok(Self {
            listener,
            path,
            controller: None,
            connections: 0,
            _lock: lock,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A second handle to the listening socket, for watching it for readability.
    pub fn listener(&self) -> io::Result<OwnedFd> {
        Ok(self.listener.try_clone()?.into())
    }

    /// Takes the next waiting connection, if there is one. With no controller it becomes the
    /// controller and is sent `hello` with `windows`. Otherwise the controller stays, and the
    /// newcomer is sent an `error` saying so and closed.
    pub fn accept(&mut self, windows: Vec<OpenWindow>) -> io::Result<Option<Arrival>> {
        let mut stream = match self.listener.accept() {
            Ok((stream, _)) => stream,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(err) => return Err(err),
        };
        stream.set_nonblocking(true)?;

        if self.controller.is_some() {
            // The line fits a fresh connection's buffer; a peer that is already gone is no loss.
            let _ = stream.write_all(&to_line(&Event::Error {
                message: REFUSAL.to_owned(),
            }));
            return Ok(Some(Arrival::Refused));
        }
        let watched = stream.try_clone()?;

        self.connections += 1;
        let id = ConnectionId(self.connections);
        self.controller = Some(Controller {
            id,
            stream,
            received: LineBuffer::new(MAX_LINE_BYTES),
            unsent: Vec::new(),
        });
        self.send(&Event::Hello {
            protocol: PROTOCOL_VERSION,
            windows,
        });

        Ok(Some(Arrival::Controller(Accepted {
            id,
            stream: watched,
        })))
    }

    /// Reads up to [`MAX_READ_BYTES`] of what connection `id` has sent, leaving the rest for
    /// the next call, so that a controller that never stops writing can not keep the caller
    /// here. Lines that are not requests are answered with [`Event::Error`] and otherwise
    /// skipped.
    pub fn read(&mut self, id: ConnectionId) -> Incoming {
        let mut incoming = Incoming::default();
        let mut replies = Vec::new();

        let Some(controller) = self.controller.as_mut().filter(|current| current.id == id) else {
            incoming.closed = true;
            return incoming;
        };

        let mut chunk = [0; 4096];
        let mut taken = 0;
        while taken < MAX_READ_BYTES {
            let room = chunk.len().min(MAX_READ_BYTES - taken);
            let lines = match controller.stream.read(&mut chunk[..room]) {
                Ok(0) => {
                    incoming.closed = true;
                    break;
                }
                Ok(count) => {
                    taken += count;
                    controller.received.push(&chunk[..count])
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    incoming.closed = true;
                    break;
                }
            };
            for line in lines {
                match parse(line) {
                    Ok(Some(request)) => incoming.requests.push(request),
                    Ok(None) => {}
                    Err(message) => replies.push(Event::Error { message }),
                }
            }
        }

        for reply in &replies {
            self.send(reply);
        }
        if incoming.closed {
            self.disconnect();
        } else if self.controller.is_none() {
            incoming.closed = true;
        }
        incoming
    }

    /// Queues `event` for the controller and sends as much as it will take. Does nothing when
    /// there is no controller.
    pub fn send(&mut self, event: &Event) {
        if let Some(controller) = &mut self.controller {
            controller.unsent.extend_from_slice(&to_line(event));
            self.flush();
        }
    }

    /// Sends what earlier calls could not. A controller that stopped reading is disconnected.
    pub fn flush(&mut self) {
        let Some(controller) = &mut self.controller else {
            return;
        };

        let mut sent = 0;
        let alive = loop {
            if sent == controller.unsent.len() {
                break true;
            }
            match controller.stream.write(&controller.unsent[sent..]) {
                Ok(0) => break false,
                Ok(count) => sent += count,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break true,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break false,
            }
        };
        controller.unsent.drain(..sent);

        if !alive || controller.unsent.len() > MAX_UNSENT_BYTES {
            self.disconnect();
        }
    }

    /// Drops the controller, if there is one, closing its connection.
    pub fn disconnect(&mut self) {
        if let Some(controller) = self.controller.take() {
            // The handle given out by `accept` keeps the connection open after this one is
            // dropped. Shutting it down is what the peer and that handle's watcher notice.
            let _ = controller.stream.shutdown(Shutdown::Both);
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.disconnect();
        // The lock file stays. Were it removed, a server that had already opened it could go on
        // to lock a file that no longer has the name, while the next one locks a new file.
        let _ = fs::remove_file(&self.path);
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path);
    name.push(suffix);
    name.into()
}

fn in_use(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::AddrInUse,
        format!("`{}` {why}", path.display()),
    )
}

/// Takes the lock that says the socket at `path` has a server.
fn lock(path: &Path) -> io::Result<File> {
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(with_suffix(path, ".lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(lock),
        Err(TryLockError::WouldBlock) => Err(in_use(path, "has a compositor listening on it")),
        Err(TryLockError::Error(err)) => Err(err),
    }
}

/// Binds a socket that only its owner can connect to at `path`, replacing whatever is there.
///
/// A socket gets its permissions from the umask when it is bound, so it is bound out of reach,
/// inside a directory nobody else can enter, made private, and only then moved into place.
/// The caller holds the lock, so the directory is nobody else's. Only what an earlier bind
/// could have left in it is cleared; anything else there stops the bind.
fn bind_private(path: &Path) -> io::Result<UnixListener> {
    let staging = with_suffix(path, ".new");
    let staged = staging.join("s");
    clear_staging(&staging, &staged)?;
    DirBuilder::new().mode(0o700).create(&staging)?;

    let bound = UnixListener::bind(&staged).and_then(|listener| {
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o600))?;
        fs::rename(&staged, path)?;
        Ok(listener)
    });
    let _ = clear_staging(&staging, &staged);
    bound
}

/// Removes the staging directory and the socket in it. A link in its place is not followed: what
/// it leads to was never this server's to remove.
fn clear_staging(staging: &Path, staged: &Path) -> io::Result<()> {
    match fs::symlink_metadata(staging) {
        Ok(metadata) if !metadata.is_dir() => return Err(in_use(staging, "is not a directory")),
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    }
    for removed in [fs::remove_file(staged), fs::remove_dir(staging)] {
        match removed {
            Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
            _ => {}
        }
    }
    Ok(())
}

fn parse(line: Line) -> Result<Option<Request>, String> {
    match line {
        Line::TooLong => Err(format!(
            "message is longer than {MAX_LINE_BYTES} bytes and was skipped"
        )),
        Line::Complete(line) if line.iter().all(u8::is_ascii_whitespace) => Ok(None),
        Line::Complete(line) => serde_json::from_slice(&line)
            .map(Some)
            .map_err(|err| format!("invalid message: {err}")),
    }
}
