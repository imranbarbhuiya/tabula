mod handlers;
mod input;
mod nested;
mod state;

use std::{
    ffi::{OsStr, OsString},
    io,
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
use tracing::{info, warn};

use self::{
    nested::NestedOutput,
    state::{ClientState, State},
};
use crate::cli::ClientCommand;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("failed to set up the event loop")]
    EventLoop(#[from] calloop::Error),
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
    #[error("failed to start `{}`", program.display())]
    Spawn {
        program: OsString,
        source: io::Error,
    },
    #[error("lost the rendering context")]
    ContextLost(#[source] Box<dyn std::error::Error + Send + Sync>),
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
pub struct LoopData {
    state: State,
    display: Display<State>,
    output: NestedOutput,
    loop_signal: LoopSignal,
    failure: Option<Error>,
}

/// Runs the compositor until the host window is closed.
pub fn run(command: Option<ClientCommand>) -> Result<(), Error> {
    let mut event_loop: EventLoop<LoopData> = EventLoop::try_new()?;
    let handle = event_loop.handle();

    let mut display = Display::new()?;
    let mut state = State::new(display.handle())?;
    let output = nested::init(&handle, &mut state)?;
    let socket_name = listen(&handle, &mut display)?;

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
    event_loop.run(None, &mut data, |data| {
        data.state.space.refresh();
        data.state.popups.cleanup();
        if let Err(err) = data.display.flush_clients() {
            warn!("failed to flush events to clients: {err}");
        }
    })?;

    data.failure.map_or(Ok(()), Err)
}

/// Opens the Wayland socket and wires client connections and requests into
/// the event loop. Returns the socket's name.
fn listen(
    handle: &LoopHandle<'static, LoopData>,
    display: &mut Display<State>,
) -> Result<OsString, Error> {
    let socket = ListeningSocketSource::new_auto()?;
    let socket_name = socket.socket_name().to_os_string();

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
            data.display.dispatch_clients(&mut data.state)?;
            Ok(PostAction::Continue)
        },
    )?;

    info!(socket = %socket_name.display(), "listening for Wayland clients");
    Ok(socket_name)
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
