mod controller;
mod handlers;
mod input;
mod nested;
mod state;
mod windows;

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread,
};

use smithay::{
    backend::winit,
    input::keyboard,
    reexports::{
        calloop::{
            self, EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction, generic::Generic,
        },
        wayland_server::{BindError, Display, backend::InitError},
    },
    wayland::socket::ListeningSocketSource,
};
use tabula_scene::Layout;
use tracing::{info, warn};

use self::{
    nested::NestedOutput,
    state::{ClientState, State},
};
use crate::cli::{ClientCommand, Options};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to read the layout from `{}`", path.display())]
    ReadLayout { path: PathBuf, source: io::Error },
    #[error("`{}` does not hold a layout", path.display())]
    ParseLayout {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("failed to set up the event loop")]
    EventLoop(#[source] calloop::Error),
    #[error("the event loop failed")]
    Run(#[source] calloop::Error),
    #[error("failed to act on a client's requests")]
    ClientDispatch(#[source] io::Error),
    #[error("failed to create the Wayland display")]
    Display(#[from] InitError),
    #[error("failed to watch the Wayland display for requests")]
    DisplayFd(#[source] io::Error),
    #[error("failed to create the keyboard")]
    Keyboard(#[from] keyboard::Error),
    #[error("failed to open the host window")]
    HostWindow(#[from] winit::Error),
    #[error("failed to create the Wayland socket")]
    Socket(#[from] BindError),
    #[error("XDG_RUNTIME_DIR is not set, so there is nowhere to put the control socket")]
    NoRuntimeDir,
    #[error("failed to listen for the controller at `{}`", path.display())]
    ControlSocket { path: PathBuf, source: io::Error },
    #[error("failed to start `{}`", program.display())]
    Spawn {
        program: OsString,
        source: io::Error,
    },
    #[error("lost the rendering context")]
    ContextLost(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("the host session went away")]
    HostGone,
}

impl<S> From<calloop::InsertError<S>> for Error {
    fn from(err: calloop::InsertError<S>) -> Self {
        Self::EventLoop(err.error)
    }
}

/// Everything the event sources act on.
///
/// The display stays outside [`State`] because dispatching client requests
/// borrows both at once.
pub(crate) struct LoopData {
    state: State,
    display: Display<State>,
    output: NestedOutput,
    loop_signal: LoopSignal,
    failure: Option<Error>,
}

/// Runs the compositor until the host window is closed. Losing the host is an error.
pub fn run(options: Options) -> Result<(), Error> {
    let Options {
        layout,
        control_socket,
        command,
    } = options;
    let layout = match layout {
        Some(path) => read_layout(&path)?,
        None => Layout::default(),
    };

    let mut event_loop: EventLoop<LoopData> = EventLoop::try_new().map_err(Error::EventLoop)?;
    let handle = event_loop.handle();

    let mut display = Display::new()?;
    let socket = ListeningSocketSource::new_auto()?;
    let socket_name = socket.socket_name().to_os_string();
    let control = controller::bind(control_socket, &socket_name)?;

    let mut state = State::new(display.handle(), layout, control)?;
    let output = nested::init(&handle, &mut state)?;
    listen(&handle, &mut display, socket)?;
    controller::watch(&handle, &state.control)?;

    if let Some(command) = command {
        spawn_client(command, &socket_name)?;
    }

    let mut data = LoopData {
        state,
        display,
        output,
        loop_signal: event_loop.get_signal(),
        failure: None,
    };
    event_loop
        .run(None, &mut data, |data| {
            data.state.space.refresh();
            data.state.popups.cleanup();
            data.state.settle_keyboard();
            data.state.control.flush();
            if let Err(err) = data.display.flush_clients() {
                warn!("failed to flush events to clients: {err}");
            }
        })
        .map_err(Error::Run)?;

    data.failure.map_or(Ok(()), Err)
}

fn read_layout(path: &Path) -> Result<Layout, Error> {
    let json = fs::read(path).map_err(|source| Error::ReadLayout {
        path: path.to_owned(),
        source,
    })?;
    serde_json::from_slice(&json).map_err(|source| Error::ParseLayout {
        path: path.to_owned(),
        source,
    })
}

/// Wires client connections on the Wayland socket and their requests into
/// the event loop.
fn listen(
    handle: &LoopHandle<'static, LoopData>,
    display: &mut Display<State>,
    socket: ListeningSocketSource,
) -> Result<(), Error> {
    info!(socket = %socket.socket_name().display(), "listening for Wayland clients");

    handle.insert_source(socket, |stream, _, data| {
        let client = Arc::new(ClientState::default());
        if let Err(err) = data.display.handle().insert_client(stream, client) {
            warn!("failed to accept a client: {err}");
        }
    })?;

    let display_fd = display
        .backend()
        .poll_fd()
        .try_clone_to_owned()
        .map_err(Error::DisplayFd)?;
    handle.insert_source(
        Generic::new(display_fd, Interest::READ, Mode::Level),
        |_, _, data| {
            Ok(match data.display.dispatch_clients(&mut data.state) {
                Ok(_) => PostAction::Continue,
                Err(err) => {
                    data.failure = Some(Error::ClientDispatch(err));
                    data.loop_signal.stop();
                    PostAction::Remove
                }
            })
        },
    )?;
    Ok(())
}

fn spawn_client(command: ClientCommand, socket_name: &OsStr) -> Result<(), Error> {
    let ClientCommand { program, args } = command;
    let mut child = match Command::new(&program)
        .args(args)
        .env("WAYLAND_DISPLAY", socket_name)
        .spawn()
    {
        Ok(child) => child,
        Err(source) => return Err(Error::Spawn { program, source }),
    };
    info!(program = %program.display(), pid = child.id(), "started the client command");

    // Reaping on a thread keeps the exited child from lingering as a zombie.
    thread::spawn(move || match child.wait() {
        Ok(status) => info!(%status, "the client command exited"),
        Err(err) => warn!("failed to wait for the client command: {err}"),
    });
    Ok(())
}
