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
    Arrival, ConnectionId, Event, Events, MAX_LINE_BYTES, MAX_READ_BYTES, OpenWindow,
    PROTOCOL_VERSION, REFUSAL, Request, Server, WindowId, connect,
};
use tabula_scene::{AppId, Layout, LayoutContent, LayoutSurface, Placement, SurfaceId};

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
                app_id: AppId::new(app_id).unwrap(),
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

fn opened() -> Event {
    Event::WindowOpened {
        window: WindowId(2),
        app_id: "org.example.Editor".to_owned(),
    }
}

/// Takes the waiting connection, which must become the controller.
fn accept(server: &mut Server, windows: Vec<OpenWindow>) -> ConnectionId {
    match server.accept(windows).unwrap() {
        Some(Arrival::Controller(accepted)) => accepted.id,
        other => panic!("expected a new controller, got {other:?}"),
    }
}

/// Takes the waiting connection, which must be turned away.
fn refuse(server: &mut Server) {
    match server.accept(vec![foot()]).unwrap() {
        Some(Arrival::Refused) => {}
        other => panic!("expected the connection to be refused, got {other:?}"),
    }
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

    let (_requests, mut events) = connect(dir.socket()).unwrap();
    accept(&mut server, vec![foot()]);

    let opened = opened();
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
fn one_read_takes_a_bounded_amount_however_much_is_waiting() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let mut raw = Raw::connect(&dir.socket());
    let id = accept(&mut server, Vec::new());
    raw.line();

    let numbered = |number: usize| set_layout(&format!("app-{number:06}"));
    let line_bytes = serde_json::to_string(&numbered(0)).unwrap().len() + 1;
    let per_read = MAX_READ_BYTES / line_bytes + 1;
    let count = 4 * per_read;

    let mut writer = raw.stream.try_clone().unwrap();
    let sending = thread::spawn(move || {
        for number in 0..count {
            let mut line = serde_json::to_vec(&numbered(number)).unwrap();
            line.push(b'\n');
            writer.write_all(&line).unwrap();
        }
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut received = Vec::new();
    let mut reads = 0;
    while received.len() < count {
        assert!(
            Instant::now() < deadline,
            "{} of {count} arrived",
            received.len()
        );
        let incoming = server.read(id);
        assert!(!incoming.closed);
        assert!(
            incoming.requests.len() <= per_read,
            "one read gave {} requests, more than fit in {MAX_READ_BYTES} bytes",
            incoming.requests.len()
        );
        if incoming.requests.is_empty() {
            thread::sleep(Duration::from_millis(1));
        } else {
            reads += 1;
        }
        received.extend(incoming.requests);
    }
    sending.join().unwrap();

    assert!(reads >= 4, "everything arrived in {reads} reads");
    for (number, request) in received.iter().enumerate() {
        assert_eq!(*request, numbered(number));
    }
}

#[test]
fn of_the_layouts_in_one_read_the_last_is_the_one_in_force() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let (mut requests, _events) = connect(dir.socket()).unwrap();
    let id = accept(&mut server, Vec::new());

    for app_id in ["first", "second", "third"] {
        requests.send(&set_layout(app_id)).unwrap();
    }
    let incoming = server.read(id);
    assert_eq!(incoming.requests.len(), 3);
    assert_eq!(incoming.into_layout(), Some(layout("third")));

    assert_eq!(server.read(id).into_layout(), None);
}

#[test]
fn a_second_connection_is_turned_away_and_the_controller_stays() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();

    let (mut requests, mut events) = connect(dir.socket()).unwrap();
    let id = accept(&mut server, Vec::new());
    assert_eq!(next(&mut events), hello(Vec::new()));

    let mut raw = Raw::connect(&dir.socket());
    raw.write(
        serde_json::to_string(&set_layout("intruder"))
            .unwrap()
            .as_bytes(),
    );
    raw.write(b"\n");
    refuse(&mut server);
    assert_eq!(
        raw.line(),
        "{\"type\":\"error\",\"message\":\"a controller is already connected\"}\n"
    );

    let (_late_requests, mut late_events) = connect(dir.socket()).unwrap();
    refuse(&mut server);
    assert_eq!(
        next(&mut late_events),
        Event::Error {
            message: REFUSAL.to_owned()
        }
    );
    assert_eq!(late_events.next_event().unwrap(), None);

    requests.send(&set_layout("foot")).unwrap();
    let incoming = server.read(id);
    assert_eq!(incoming.requests, [set_layout("foot")]);
    assert!(!incoming.closed);
    server.send(&opened());
    assert_eq!(next(&mut events), opened());
}

#[test]
fn a_second_bind_on_a_live_socket_fails_and_leaves_the_controller_alone() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let (mut requests, mut events) = connect(dir.socket()).unwrap();
    let id = accept(&mut server, Vec::new());
    assert_eq!(next(&mut events), hello(Vec::new()));

    let error = Server::bind(dir.socket()).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::AddrInUse);

    // The attempt connected to nothing: no connection waits, and the controller is still
    // the controller, heard and spoken to on the socket that is still there.
    assert!(server.accept(Vec::new()).unwrap().is_none());
    requests.send(&set_layout("foot")).unwrap();
    let incoming = server.read(id);
    assert_eq!(incoming.requests, [set_layout("foot")]);
    assert!(!incoming.closed);
    server.send(&opened());
    assert_eq!(next(&mut events), opened());

    let _late = Raw::connect(&dir.socket());
    refuse(&mut server);
}

#[test]
fn a_controller_skips_what_a_later_compositor_may_add() {
    let dir = Dir::new();
    let listener = UnixListener::bind(dir.socket()).unwrap();
    let (_requests, mut events) = connect(dir.socket()).unwrap();
    let (mut compositor, _) = listener.accept().unwrap();

    let lines = [
        r#"{"type":"hello","protocol":2,"output":{"w":1280,"h":800},"windows":[{"window":1,"app_id":"foot","title":"sh"}]}"#,
        r#"{"type":"output_resized","w":1000,"h":600}"#,
        r#"{"type":"window_closed","window":1,"app_id":"foot","reason":"exited"}"#,
        r#"{"type":"window_opened","window":2}"#,
    ];
    for line in lines {
        compositor.write_all(line.as_bytes()).unwrap();
        compositor.write_all(b"\n").unwrap();
    }
    drop(compositor);

    assert_eq!(
        next(&mut events),
        Event::Hello {
            protocol: 2,
            windows: vec![foot()]
        }
    );
    assert_eq!(
        next(&mut events),
        Event::WindowClosed {
            window: WindowId(1),
            app_id: "foot".to_owned()
        }
    );
    // A known event that lacks what this version reads is still an error, not skipped.
    let error = events.next_event().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidData);
    assert!(error.to_string().contains("missing field `app_id`"));
    assert_eq!(events.next_event().unwrap(), None);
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

    server.send(&Event::WindowOpened {
        window: WindowId(1),
        app_id: "foot".to_owned(),
    });

    let (_requests, mut events) = connect(dir.socket()).unwrap();
    accept(&mut server, vec![foot()]);
    assert_eq!(next(&mut events), hello(vec![foot()]));
}

#[test]
fn a_controller_that_closes_its_connection_wakes_its_reader_and_frees_its_place() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let (requests, mut events) = connect(dir.socket()).unwrap();
    let id = accept(&mut server, Vec::new());
    assert_eq!(next(&mut events), hello(Vec::new()));

    let reading = thread::spawn(move || events.next_event().unwrap());
    requests.close().unwrap();
    assert_eq!(reading.join().unwrap(), None);
    assert!(server.read(id).closed);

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
    assert!(server.read(id).closed);
    assert_eq!(next(&mut events), hello(Vec::new()));
    assert_eq!(events.next_event().unwrap(), None);
}

#[test]
fn a_controller_that_stops_reading_loses_its_place() {
    let dir = Dir::new();
    let mut server = Server::bind(dir.socket()).unwrap();
    let (_requests, _events) = connect(dir.socket()).unwrap();
    let stuck = accept(&mut server, Vec::new());

    let _waiting = Raw::connect(&dir.socket());
    refuse(&mut server);

    let event = Event::Error {
        message: "x".repeat(64 * 1024),
    };
    for _ in 0..64 {
        server.send(&event);
    }
    assert!(server.read(stuck).closed);

    let (_requests, mut events) = connect(dir.socket()).unwrap();
    accept(&mut server, vec![foot()]);
    assert_eq!(next(&mut events), hello(vec![foot()]));
}

#[test]
fn the_socket_file_is_private_and_removed_with_the_server() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let dir = Dir::new();
    let server = Server::bind(dir.socket()).unwrap();
    let metadata = fs::metadata(dir.socket()).unwrap();
    assert!(metadata.file_type().is_socket());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);

    let lock = fs::metadata(dir.0.join("control.sock.lock")).unwrap();
    assert!(lock.is_file());
    assert_eq!(lock.permissions().mode() & 0o077, 0);

    // Nothing is left of where the socket was bound before it was made private.
    let mut names: Vec<_> = fs::read_dir(&dir.0)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["control.sock", "control.sock.lock"]);

    drop(server);
    assert!(!dir.socket().exists());
}

#[test]
fn what_an_earlier_bind_left_where_it_stages_its_socket_is_cleared() {
    let dir = Dir::new();
    let staging = dir.0.join("control.sock.new");
    fs::create_dir(&staging).unwrap();
    drop(UnixListener::bind(staging.join("s")).unwrap());

    let _server = Server::bind(dir.socket()).unwrap();

    assert!(dir.socket().exists());
    assert!(!staging.exists());
}

#[test]
fn a_file_that_no_bind_leaves_survives_where_the_socket_is_staged_and_stops_the_bind() {
    let dir = Dir::new();
    let foreign = dir.0.join("control.sock.new/notes");
    fs::create_dir(foreign.parent().unwrap()).unwrap();
    fs::write(&foreign, "keep").unwrap();

    assert!(Server::bind(dir.socket()).is_err());

    assert_eq!(fs::read_to_string(&foreign).unwrap(), "keep");
    assert!(!dir.socket().exists());
}

#[test]
fn a_link_where_the_socket_is_staged_is_not_followed_and_stops_the_bind() {
    let dir = Dir::new();
    let elsewhere = dir.0.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("s"), "keep").unwrap();
    let link = dir.0.join("control.sock.new");
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();

    let error = Server::bind(dir.socket()).err().unwrap();

    assert_eq!(error.kind(), ErrorKind::AddrInUse);
    assert_eq!(fs::read_to_string(elsewhere.join("s")).unwrap(), "keep");
    assert!(link.is_symlink());
    assert!(!dir.socket().exists());
}

#[test]
fn binding_replaces_a_dead_socket_but_nothing_else() {
    let dir = Dir::new();

    // A socket file nobody listens on any more.
    drop(UnixListener::bind(dir.socket()).unwrap());
    assert!(dir.socket().exists());
    let server = Server::bind(dir.socket()).unwrap();

    // A socket a server is listening on.
    let error = Server::bind(dir.socket()).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::AddrInUse);
    drop(server);

    // A socket left behind next to the lock file of the server that had it.
    drop(UnixListener::bind(dir.socket()).unwrap());
    drop(Server::bind(dir.socket()).unwrap());

    // A file that is not a socket.
    fs::write(dir.socket(), "keep").unwrap();
    let error = Server::bind(dir.socket()).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::AddrInUse);
    assert_eq!(fs::read_to_string(dir.socket()).unwrap(), "keep");
}
