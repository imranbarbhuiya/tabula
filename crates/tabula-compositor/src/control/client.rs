use std::{
    io::{self, BufRead, BufReader, Write},
    net::Shutdown,
    os::unix::net::UnixStream,
    path::Path,
};

use super::message::{Event, Request, event_from_line, to_line};

/// Connects to the compositor's control socket at `path` as its controller.
///
/// The two halves can be used from different threads. The first event is always
/// [`Event::Hello`].
pub fn connect(path: impl AsRef<Path>) -> io::Result<(Requests, Events)> {
    let stream = UnixStream::connect(path)?;
    let reader = BufReader::new(stream.try_clone()?);
    Ok((Requests { stream }, Events { reader }))
}

/// The sending half of a controller's connection.
#[derive(Debug)]
pub struct Requests {
    stream: UnixStream,
}

impl Requests {
    pub fn send(&mut self, request: &Request) -> io::Result<()> {
        self.stream.write_all(&to_line(request))
    }

    /// Ends the connection, which leaves the compositor without a controller. Dropping this
    /// half is not enough while the other half lives, and a thread waiting in
    /// [`Events::next_event`] is woken by this with `None`.
    pub fn close(&self) -> io::Result<()> {
        self.stream.shutdown(Shutdown::Both)
    }
}

/// The receiving half of a controller's connection.
#[derive(Debug)]
pub struct Events {
    reader: BufReader<UnixStream>,
}

impl Events {
    /// Waits for the next event this version knows, skipping any of a type it does not. `None`
    /// means the compositor closed the connection, whether or not it had read everything sent
    /// to it.
    pub fn next_event(&mut self) -> io::Result<Option<Event>> {
        let mut line = String::new();
        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => return Ok(None),
                Ok(_) => {}
                // How Linux reports a peer that closed with requests still unread.
                Err(err) if err.kind() == io::ErrorKind::ConnectionReset => return Ok(None),
                Err(err) => return Err(err),
            }
            match event_from_line(&line) {
                Ok(Some(event)) => return Ok(Some(event)),
                Ok(None) => {}
                Err(err) => return Err(io::Error::new(io::ErrorKind::InvalidData, err)),
            }
        }
    }
}

impl Iterator for Events {
    type Item = io::Result<Event>;

    fn next(&mut self) -> Option<Self::Item> {
        self.next_event().transpose()
    }
}
