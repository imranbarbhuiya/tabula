use std::{
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::{
        fd::OwnedFd,
        unix::{
            fs::{FileTypeExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
};

use super::{
    MAX_LINE_BYTES,
    framing::{Line, LineBuffer},
    message::{Event, OpenWindow, PROTOCOL_VERSION, Request, to_line},
};

/// How much unread output a controller may leave before it is taken to be stuck and dropped.
const MAX_UNSENT_BYTES: usize = 1024 * 1024;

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

impl Server {
    /// Listens at `path`, taking the place of a socket left behind by a compositor that is gone.
    /// Fails if something still answers there, or if the file there is not a socket.
    pub fn bind(path: impl Into<PathBuf>) -> io::Result<Self> {
        let path = path.into();
        let listener = match UnixListener::bind(&path) {
            Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
                let is_socket = fs::symlink_metadata(&path)?.file_type().is_socket();
                if !is_socket || UnixStream::connect(&path).is_ok() {
                    return Err(err);
                }
                fs::remove_file(&path)?;
                UnixListener::bind(&path)?
            }
            other => other?,
        };
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;

        Ok(Self {
            listener,
            path,
            controller: None,
            connections: 0,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A second handle to the listening socket, for watching it for readability.
    pub fn listener(&self) -> io::Result<OwnedFd> {
        Ok(self.listener.try_clone()?.into())
    }

    pub fn has_controller(&self) -> bool {
        self.controller.is_some()
    }

    /// Takes the next waiting connection, if there is one, and makes it the controller: the
    /// previous controller is told it was replaced and disconnected, and the new one is sent
    /// `hello` with `windows`.
    pub fn accept(&mut self, windows: Vec<OpenWindow>) -> io::Result<Option<Accepted>> {
        let stream = match self.listener.accept() {
            Ok((stream, _)) => stream,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(err) => return Err(err),
        };
        stream.set_nonblocking(true)?;
        let watched = stream.try_clone()?;

        if self.controller.is_some() {
            self.send(&Event::Error {
                message: "replaced by a controller that connected later".to_owned(),
            });
            self.disconnect();
        }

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

        Ok(Some(Accepted {
            id,
            stream: watched,
        }))
    }

    /// Reads what connection `id` has sent. Lines that are not requests are answered with
    /// [`Event::Error`] and otherwise skipped.
    pub fn read(&mut self, id: ConnectionId) -> Incoming {
        let mut incoming = Incoming::default();
        let mut replies = Vec::new();

        let Some(controller) = self.controller.as_mut().filter(|current| current.id == id) else {
            incoming.closed = true;
            return incoming;
        };

        let mut chunk = [0; 4096];
        loop {
            let lines = match controller.stream.read(&mut chunk) {
                Ok(0) => {
                    incoming.closed = true;
                    break;
                }
                Ok(count) => controller.received.push(&chunk[..count]),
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
        let _ = fs::remove_file(&self.path);
    }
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
