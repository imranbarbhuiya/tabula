use std::{
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
    thread,
    time::{Duration, Instant},
};

use tabula_compositor::control::{
    ConnectionId, Event, Events, MAX_LINE_BYTES, OpenWindow, PROTOCOL_VERSION, Request, Server,
    WindowId, connect,
};
use tabula_scene::{Layout, LayoutContent, LayoutSurface, Placement, SurfaceId};

/// A directory of its own for one test's socket, removed when the test ends.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "tabula-control-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn socket(&self) -> PathBuf {
        self.0.join("control.sock")
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn layout(app_id: &str) -> Layout {
    let id = SurfaceId::new("main").unwrap();
    Layout::new(
        vec![LayoutSurface {
            id: id.clone(),
            content: LayoutContent::Client {
                app_id: app_id.to_owned(),
            },
            placement: Placement::Fullscreen,
        }],
        Some(id),
    )
    .unwrap()
}

fn set_layout(app_id: &str) -> Request {
    Request::SetLayout {
        layout: layout(app_id),
    }
}

fn hello(windows: Vec<OpenWindow>) -> Event {
    Event::Hello {
        protocol: PROTOCOL_VERSION,
        windows,
    }
}

fn foot() -> OpenWindow {
    OpenWindow {
        window: WindowId(1),
        app_id: "foot".to_owned(),
    }
}

fn accept(server: &mut Server, windows: Vec<OpenWindow>) -> ConnectionId {
    server
        .accept(windows)
        .unwrap()
        .expect("a waiting connection")
        .id
}

fn next(events: &mut Events) -> Event {
    events.next_event().unwrap().expect("an event")
}

/// A controller that writes raw lines, for sending what the typed client cannot.
struct Raw {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl Raw {
    fn connect(path: &Path) -> Self {
        let stream = UnixStream::connect(path).unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Self { stream, reader }
    }

    fn write(&mut self, bytes: &[u8]) {
        self.stream.write_all(bytes).unwrap();
    }

    fn line(&mut self) -> String {
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        line
    }

    fn error(&mut self) -> String {
        match serde_json::from_str(&self.line()).unwrap() {
            Event::Error { message } => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }
}

#[test]
fn a_controller_is_greeted_with_the_open_windows_then_told_of_changes() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    assert_eq!(server.path(), dir.socket());
    assert!(server.accept(Vec::new()).unwrap().is_none());
    assert!(!server.has_controller());

    let (_requests, mut events) = connect(dir.socket()).unwrap();
    accept(&mut server, vec![foot()]);
    assert!(server.has_controller());

    let opened = Event::WindowOpened {
        window: WindowId(2),
        app_id: "org.example.Editor".to_owned(),
    };
    let closed = Event::WindowClosed {
        window: WindowId(1),
        app_id: "foot".to_owned(),
    };
    server.send(&opened);
    server.send(&closed);

    assert_eq!(next(&mut events), hello(vec![foot()]));
    assert_eq!(next(&mut events), opened);
    assert_eq!(next(&mut events), closed);
}

#[test]
fn the_greeting_is_one_pinned_line() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let mut raw = Raw::connect(&dir.socket());
    accept(&mut server, vec![foot()]);

    assert_eq!(
        raw.line(),
        "{\"type\":\"hello\",\"protocol\":1,\"windows\":[{\"window\":1,\"app_id\":\"foot\"}]}\n"
    );
}

#[test]
fn layouts_arrive_in_the_order_they_were_sent() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let (mut requests, _events) = connect(dir.socket()).unwrap();
    let id = accept(&mut server, Vec::new());

    assert_eq!(server.read(id).requests, []);

    requests.send(&set_layout("foot")).unwrap();
    requests.send(&set_layout("org.example.Editor")).unwrap();
    let incoming = server.read(id);
    assert_eq!(
        incoming.requests,
        [set_layout("foot"), set_layout("org.example.Editor")]
    );
    assert!(!incoming.closed);
}

#[test]
fn a_request_split_across_writes_is_put_back_together() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let mut raw = Raw::connect(&dir.socket());
    let id = accept(&mut server, Vec::new());

    let line = serde_json::to_string(&set_layout("foot")).unwrap();
    let (head, tail) = line.split_at(line.len() / 2);

    raw.write(head.as_bytes());
    assert_eq!(server.read(id).requests, []);
    raw.write(tail.as_bytes());
    assert_eq!(server.read(id).requests, []);
    raw.write(b"\n\n  \n");
    assert_eq!(server.read(id).requests, [set_layout("foot")]);
}

#[test]
fn a_malformed_message_is_answered_with_an_error_and_the_connection_goes_on() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let mut raw = Raw::connect(&dir.socket());
    let id = accept(&mut server, Vec::new());
    raw.line();

    raw.write(b"not json\n");
    raw.write(b"{\"type\":\"raise\",\"id\":\"main\"}\n");
    raw.write(b"{\"type\":\"set_layout\",\"layout\":{\"surfaces\":[],\"focus\":\"main\"}}\n");
    raw.write(b"\xff\xfe\n");
    raw.write(
        serde_json::to_string(&set_layout("foot"))
            .unwrap()
            .as_bytes(),
    );
    raw.write(b"\n");

    let incoming = server.read(id);
    assert_eq!(incoming.requests, [set_layout("foot")]);
    assert!(!incoming.closed);
    assert!(server.has_controller());

    assert!(raw.error().starts_with("invalid message: expected ident"));
    assert!(
        raw.error()
            .starts_with("invalid message: unknown variant `raise`")
    );
    assert!(raw.error().contains("focus names `main`"));
    assert!(raw.error().starts_with("invalid message: "));

    server.send(&Event::WindowOpened {
        window: WindowId(1),
        app_id: "foot".to_owned(),
    });
    assert_eq!(
        raw.line(),
        "{\"type\":\"window_opened\",\"window\":1,\"app_id\":\"foot\"}\n"
    );
}

#[test]
fn a_message_that_is_too_long_is_skipped_and_the_next_one_is_handled() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let mut raw = Raw::connect(&dir.socket());
    let id = accept(&mut server, Vec::new());
    raw.line();

    let mut writer = raw.stream.try_clone().unwrap();
    let sending = thread::spawn(move || {
        writer.write_all(&vec![b'x'; MAX_LINE_BYTES + 1]).unwrap();
        writer.write_all(b"\n").unwrap();
        let next = serde_json::to_string(&set_layout("foot")).unwrap();
        writer.write_all(next.as_bytes()).unwrap();
        writer.write_all(b"\n").unwrap();
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut requests = Vec::new();
    while requests.is_empty() {
        assert!(Instant::now() < deadline, "the request never arrived");
        let incoming = server.read(id);
        assert!(!incoming.closed);
        requests = incoming.requests;
        thread::sleep(Duration::from_millis(1));
    }
    sending.join().unwrap();

    assert_eq!(requests, [set_layout("foot")]);
    assert_eq!(
        raw.error(),
        format!("message is longer than {MAX_LINE_BYTES} bytes and was skipped")
    );
}

#[test]
fn a_second_controller_takes_over_from_the_first() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();

    let (mut first_requests, mut first_events) = connect(dir.socket()).unwrap();
    let first = accept(&mut server, Vec::new());
    first_requests.send(&set_layout("ignored")).unwrap();

    let (mut second_requests, mut second_events) = connect(dir.socket()).unwrap();
    let second = accept(&mut server, vec![foot()]);
    assert_ne!(first, second);

    assert_eq!(next(&mut first_events), hello(Vec::new()));
    assert_eq!(
        next(&mut first_events),
        Event::Error {
            message: "replaced by a controller that connected later".to_owned()
        }
    );
    assert_eq!(first_events.next_event().unwrap(), None);

    let stale = server.read(first);
    assert_eq!(stale.requests, []);
    assert!(stale.closed);

    assert_eq!(next(&mut second_events), hello(vec![foot()]));
    second_requests.send(&set_layout("foot")).unwrap();
    let incoming = server.read(second);
    assert_eq!(incoming.requests, [set_layout("foot")]);
    assert!(!incoming.closed);
    assert!(server.has_controller());
}

#[test]
fn a_controller_that_leaves_is_noticed_and_another_can_follow() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();

    let (mut requests, events) = connect(dir.socket()).unwrap();
    let id = accept(&mut server, Vec::new());
    requests.send(&set_layout("foot")).unwrap();
    drop((requests, events));

    let incoming = server.read(id);
    assert_eq!(incoming.requests, [set_layout("foot")]);
    assert!(incoming.closed);
    assert!(!server.has_controller());

    server.send(&Event::WindowOpened {
        window: WindowId(1),
        app_id: "foot".to_owned(),
    });

    let (_requests, mut events) = connect(dir.socket()).unwrap();
    accept(&mut server, vec![foot()]);
    assert_eq!(next(&mut events), hello(vec![foot()]));
}

#[test]
fn disconnecting_the_controller_closes_its_connection() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let (_requests, mut events) = connect(dir.socket()).unwrap();
    let id = accept(&mut server, Vec::new());

    server.disconnect();
    assert!(!server.has_controller());
    assert!(server.read(id).closed);
    assert_eq!(next(&mut events), hello(Vec::new()));
    assert_eq!(events.next_event().unwrap(), None);
}

#[test]
fn a_controller_that_stops_reading_is_dropped() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let (_requests, _events) = connect(dir.socket()).unwrap();
    accept(&mut server, Vec::new());

    let event = Event::Error {
        message: "x".repeat(64 * 1024),
    };
    for _ in 0..64 {
        server.send(&event);
    }
    assert!(!server.has_controller());
}

#[test]
fn the_socket_file_is_private_and_removed_with_the_server() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let dir = Dir::new();
    let server = Server::bind(dir.socket()).unwrap();
    let metadata = fs::metadata(dir.socket()).unwrap();
    assert!(metadata.file_type().is_socket());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);

    drop(server);
    assert!(!dir.socket().exists());
}

#[test]
fn binding_replaces_a_dead_socket_but_nothing_else() {
    let dir = Dir::new();

    // A socket file nobody listens on any more.
    drop(UnixListener::bind(dir.socket()).unwrap());
    assert!(dir.socket().exists());
    let server = Server::bind(dir.socket()).unwrap();

    // A socket somebody is listening on.
    let error = Server::bind(dir.socket()).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::AddrInUse);
    drop(server);

    // A file that is not a socket.
    fs::write(dir.socket(), "keep").unwrap();
    let error = Server::bind(dir.socket()).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::AddrInUse);
    assert_eq!(fs::read_to_string(dir.socket()).unwrap(), "keep");
}
