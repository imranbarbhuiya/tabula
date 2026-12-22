//! One run of the compositor on a virtual X display of its own, and the programs around it.

use std::{
    env,
    fs::{self, File},
    io::{self, BufRead, BufReader, Write},
    os::unix::{fs::DirBuilderExt, net::UnixStream},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use tabula_compositor::control::{self, Event, Request, Requests};
use tabula_scene::Layout;

use crate::{client::Client, screen::Screen};

/// The variable that says the tools the check drives are installed.
pub const ENABLED: &str = "TABULA_HEADLESS";
/// A directory to leave each test's last screen and its logs in.
const ARTIFACTS: &str = "TABULA_HEADLESS_ARTIFACTS";

pub const WIDTH: i32 = 1280;
pub const HEIGHT: i32 = 800;

/// How long anything is waited for before the test fails.
pub const PATIENCE: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(20);

/// Whether the check may run here. Says so when it may not.
pub fn enabled(test: &str) -> bool {
    let enabled = env::var_os(ENABLED).is_some_and(|value| value == "1");
    if !enabled {
        eprintln!("{test}: skipped, set {ENABLED}=1 where Xvfb, xdotool and foot are installed");
    }
    enabled
}

/// Calls `check` until it passes, and fails the test with its last complaint if it never does.
pub fn eventually<T>(what: &str, mut check: impl FnMut() -> Result<T, String>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        match check() {
            Ok(value) => return value,
            Err(complaint) if Instant::now() >= deadline => {
                panic!("{what}: after {PATIENCE:?} still: {complaint}")
            }
            Err(_) => thread::sleep(POLL),
        }
    }
}

pub struct Session {
    name: String,
    dir: PathBuf,
    display: String,
    wayland_socket: String,
    host_window: String,
    xvfb: Child,
    compositor: Child,
    programs: Vec<Child>,
}

impl Session {
    /// Starts a virtual display and the compositor on it, and waits until the compositor
    /// listens for clients and for its controller and its window has the host's keyboard.
    pub fn start(name: &str) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let dir = env::temp_dir().join(format!(
            "tabula-headless-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(dir.join("run"))
            .unwrap();
        fs::create_dir(dir.join("screen")).unwrap();

        let mut xvfb = Command::new("Xvfb")
            .args(["-displayfd", "1", "-nolisten", "tcp"])
            .args(["-screen", "0", &format!("{WIDTH}x{HEIGHT}x24")])
            .arg("-fbdir")
            .arg(dir.join("screen"))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(log(&dir, "xvfb"))
            .spawn()
            .expect("Xvfb starts");
        // Xvfb writes the number of the display it took once it accepts connections.
        let mut number = String::new();
        BufReader::new(xvfb.stdout.take().unwrap())
            .read_line(&mut number)
            .unwrap();
        let display = format!(":{}", number.trim());
        assert!(display.len() > 1, "Xvfb did not name its display");

        let compositor = compositor(&dir, &display, "compositor")
            .spawn()
            .expect("the compositor starts");

        let mut session = Self {
            name: name.to_owned(),
            dir,
            display,
            wayland_socket: String::new(),
            host_window: String::new(),
            xvfb,
            compositor,
            programs: Vec::new(),
        };

        // The control socket is the last thing the compositor opens, and it appears under its
        // name only once it listens.
        eventually("the compositor starts listening", || {
            if let Some(status) = session.compositor.try_wait().unwrap() {
                panic!("the compositor stopped at once: {status}");
            }
            if session.control_socket().exists() {
                Ok(())
            } else {
                Err("no control socket yet".to_owned())
            }
        });
        session.wayland_socket = fs::read_dir(session.dir.join("run"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .find(|name| name.starts_with("wayland-") && !name.ends_with(".lock"))
            .expect("the compositor's Wayland socket");

        session.host_window = eventually("the compositor's window opens", || {
            let found = session.xdotool_output(&["search", "--name", "^Tabula$"])?;
            found
                .lines()
                .next()
                .map(str::to_owned)
                .ok_or_else(|| "no window is titled Tabula".to_owned())
        });
        // No window manager runs, so nothing else gives the window the host's keyboard.
        session.focus_host();
        session
    }

    pub fn control_socket(&self) -> PathBuf {
        self.dir.join("control.sock")
    }

    /// A file of this session's own, for a program to write to.
    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub fn controller(&self) -> Controller {
        Controller::connect(&self.control_socket())
    }

    /// Connects a Wayland client that the test drives request by request.
    pub fn client(&self) -> Client {
        Client::connect(&self.dir.join("run"), &self.wayland_socket)
    }

    /// Starts a terminal with a background of one colour, running `command` or a shell.
    pub fn terminal(&mut self, app_id: &str, colour: u32, command: Option<&str>) {
        let mut foot = Command::new("foot");
        foot.arg(format!("--app-id={app_id}"))
            .args(["-o", "term=xterm-256color"])
            .args(["-o", &format!("colors.background={colour:06x}")])
            .args(["-o", "colors.foreground=ffffff"]);
        if let Some(command) = command {
            foot.args(["sh", "-c", command]);
        }
        let terminal = foot
            .env("WAYLAND_DISPLAY", &self.wayland_socket)
            .env("XDG_RUNTIME_DIR", self.dir.join("run"))
            .env_remove("DISPLAY")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(log(&self.dir, app_id))
            .spawn()
            .expect("foot starts");
        self.programs.push(terminal);
    }

    /// Ends the program started `index`th, as its user closing it would.
    pub fn close_program(&mut self, index: usize) {
        let program = &mut self.programs[index];
        program.kill().unwrap();
        program.wait().unwrap();
    }

    pub fn screen(&self) -> Result<Screen, String> {
        Screen::read(&self.dir.join("screen/Xvfb_screen0"))
    }

    /// Waits until the screen passes `check`.
    pub fn see(&self, what: &str, check: impl Fn(&Screen) -> Result<(), String>) {
        eventually(what, || check(&self.screen()?));
    }

    fn xdotool_output(&self, args: &[&str]) -> Result<String, String> {
        let output = Command::new("xdotool")
            .args(args)
            .env("DISPLAY", &self.display)
            .output()
            .expect("xdotool runs");
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(format!(
                "xdotool {args:?}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ))
        }
    }

    /// Acts on the virtual display as its user would.
    pub fn xdotool(&self, args: &[&str]) {
        self.xdotool_output(args).unwrap();
    }

    pub fn focus_host(&self) {
        eventually("the compositor's window takes the host's keyboard", || {
            // Fails while the window is not on the host's screen yet.
            let _ = self.xdotool_output(&["windowfocus", &self.host_window]);
            let focused = self.xdotool_output(&["getwindowfocus"])?;
            if focused.trim() == self.host_window {
                Ok(())
            } else {
                Err(format!(
                    "the host's keyboard is on window {}",
                    focused.trim()
                ))
            }
        });
    }

    /// Takes the compositor's window off the host's screen, which takes the keyboard from it.
    pub fn hide_host(&self) {
        self.xdotool(&["windowunmap", &self.host_window]);
    }

    pub fn show_host(&self) {
        self.xdotool(&["windowmap", &self.host_window]);
        self.focus_host();
    }

    pub fn resize_host(&self, width: i32, height: i32) {
        self.xdotool(&[
            "windowsize",
            &self.host_window,
            &width.to_string(),
            &height.to_string(),
        ]);
    }

    /// Types `text` and Return on the host's keyboard.
    pub fn type_line(&self, text: &str) {
        self.xdotool(&["type", "--delay", "20", text]);
        self.xdotool(&["key", "Return"]);
    }

    /// Ends the virtual display under the compositor.
    pub fn end_host(&mut self) {
        self.xvfb.kill().unwrap();
        self.xvfb.wait().unwrap();
    }

    /// Starts a second compositor that is given the same control socket as the first, waits
    /// for it to give up, and returns how it ended and what it said.
    pub fn rival_compositor(&self) -> (ExitStatus, String) {
        let mut rival = compositor(&self.dir, &self.display, "rival")
            .spawn()
            .expect("the compositor starts");
        let deadline = Instant::now() + PATIENCE;
        let status = loop {
            if let Some(status) = rival.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = rival.kill();
                let _ = rival.wait();
                panic!("a second compositor went on running on the first one's control socket");
            }
            thread::sleep(POLL);
        };
        let said = fs::read_to_string(self.dir.join("rival.log")).unwrap();
        (status, said)
    }

    pub fn compositor_running(&mut self) -> bool {
        self.compositor.try_wait().unwrap().is_none()
    }

    /// Waits for the compositor to stop by itself.
    pub fn compositor_exit(&mut self) -> ExitStatus {
        eventually("the compositor stops", || {
            self.compositor
                .try_wait()
                .unwrap()
                .ok_or_else(|| "it is still running".to_owned())
        })
    }

    pub fn compositor_log(&self) -> String {
        fs::read_to_string(self.dir.join("compositor.log")).unwrap_or_default()
    }

    /// Copies the screen as it is now and every log to the directory `TABULA_HEADLESS_ARTIFACTS`
    /// names, if it names one.
    fn keep_evidence(&self) {
        let Some(artifacts) = env::var_os(ARTIFACTS) else {
            return;
        };
        let kept = Path::new(&artifacts).join(&self.name);
        if fs::create_dir_all(&kept).is_err() {
            return;
        }
        if let Ok(screen) = self.screen() {
            let _ = screen.save(&kept.join("screen.ppm"));
        }
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if entry.path().extension().is_some_and(|kind| kind == "log") {
                let _ = fs::copy(entry.path(), kept.join(entry.file_name()));
            }
        }
        eprintln!("{}: screen and logs kept in {}", self.name, kept.display());
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if thread::panicking() {
            eprintln!("--- {}: the compositor's log", self.name);
            eprintln!("{}", self.compositor_log());
        }
        self.keep_evidence();
        for child in self
            .programs
            .iter_mut()
            .chain([&mut self.compositor, &mut self.xvfb])
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The compositor, set to run in `dir` on `display` and to write what it says to `<name>.log`.
fn compositor(dir: &Path, display: &str, name: &str) -> Command {
    let mut compositor = Command::new(env!("CARGO_BIN_EXE_tabula-compositor"));
    compositor
        .arg("--control-socket")
        .arg(dir.join("control.sock"))
        .env("DISPLAY", display)
        .env("XDG_RUNTIME_DIR", dir.join("run"))
        .env("LIBGL_ALWAYS_SOFTWARE", "1")
        .env("NO_COLOR", "1")
        .env_remove("WAYLAND_DISPLAY")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log(dir, name));
    compositor
}

fn log(dir: &Path, name: &str) -> File {
    File::create(dir.join(format!("{name}.log"))).unwrap()
}

/// The controller's end of the control channel, with a limit on how long an event is waited
/// for.
pub struct Controller {
    requests: Requests,
    events: Receiver<io::Result<Option<Event>>>,
}

impl Controller {
    fn connect(socket: &Path) -> Self {
        let (requests, mut events) = control::connect(socket).expect("the controller connects");
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            loop {
                let event = events.next_event();
                let over = !matches!(event, Ok(Some(_)));
                if sender.send(event).is_err() || over {
                    break;
                }
            }
        });
        Self {
            requests,
            events: receiver,
        }
    }

    pub fn set_layout(&mut self, layout: &Layout) {
        self.requests
            .send(&Request::SetLayout {
                layout: layout.clone(),
            })
            .expect("the compositor takes the layout");
    }

    /// The next event, which must come.
    pub fn event(&self) -> Event {
        match self.events.recv_timeout(PATIENCE) {
            Ok(Ok(Some(event))) => event,
            Ok(Ok(None)) => panic!("the compositor closed the control connection"),
            Ok(Err(err)) => panic!("the control connection failed: {err}"),
            Err(RecvTimeoutError::Timeout) => {
                panic!("no event from the compositor in {PATIENCE:?}")
            }
            Err(RecvTimeoutError::Disconnected) => panic!("the control connection is over"),
        }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        // The thread reading events holds the connection open until this ends it.
        let _ = self.requests.close();
    }
}

/// A connection to the control socket that reads and writes lines as they are.
pub struct RawController {
    stream: UnixStream,
    reader: BufReader<UnixStream>,
}

impl RawController {
    pub fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).expect("the control socket takes connections");
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Self { stream, reader }
    }

    /// Sends a line, which the compositor must take.
    pub fn send(&mut self, line: &str) {
        self.offer(line).expect("the compositor takes the line");
    }

    /// Sends a line to a compositor that may already have closed the connection.
    pub fn offer(&mut self, line: &str) -> io::Result<()> {
        self.stream.write_all(format!("{line}\n").as_bytes())
    }

    /// The next line without its newline, or `None` once the compositor has closed the
    /// connection.
    pub fn line(&mut self) -> Option<String> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => None,
            Ok(_) => Some(line.trim_end().to_owned()),
            // How Linux reports a peer that closed without reading what it was sent.
            Err(err) if err.kind() == io::ErrorKind::ConnectionReset => None,
            Err(err) => panic!("no line from the compositor: {err}"),
        }
    }
}
