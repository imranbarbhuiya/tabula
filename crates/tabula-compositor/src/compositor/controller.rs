//! The control channel's place in the event loop.

use std::{env, ffi::OsStr, path::PathBuf};

use smithay::reexports::calloop::{self, Interest, LoopHandle, Mode, PostAction, generic::Generic};
use tracing::{info, warn};

use super::{Error, LoopData};
use crate::control::{self, Accepted, Arrival, Server};

/// Opens the control socket at `path`, or failing that next to the Wayland socket.
pub fn bind(path: Option<PathBuf>, wayland_socket: &OsStr) -> Result<Server, Error> {
    let path = match path {
        Some(path) => path,
        None => {
            let runtime_dir = env::var_os("XDG_RUNTIME_DIR").ok_or(Error::NoRuntimeDir)?;
            control::socket_path(runtime_dir.as_ref(), wayland_socket)
        }
    };
    let server = Server::bind(&path).map_err(|source| Error::ControlSocket {
        path: path.clone(),
        source,
    })?;
    info!(socket = %path.display(), "listening for the controller");
    Ok(server)
}

/// Has the event loop accept controllers and act on what they send.
pub fn watch(handle: &LoopHandle<'static, LoopData>, server: &Server) -> Result<(), Error> {
    let listener = server.listener().map_err(|source| Error::ControlSocket {
        path: server.path().to_owned(),
        source,
    })?;

    let connections = handle.clone();
    handle.insert_source(
        Generic::new(listener, Interest::READ, Mode::Level),
        move |_, _, data| {
            let windows = data.state.open_windows();
            match data.state.control.accept(windows) {
                Ok(Some(Arrival::Controller(accepted))) => {
                    info!("controller connected");
                    if let Err(err) = watch_connection(&connections, accepted) {
                        warn!("failed to watch the controller's connection: {err}");
                        data.state.control.disconnect();
                    }
                }
                Ok(Some(Arrival::Refused)) => {
                    info!("turned a connection away: there is a controller already");
                }
                Ok(None) => {}
                Err(err) => warn!("failed to accept a controller: {err}"),
            }
            Ok(PostAction::Continue)
        },
    )?;
    Ok(())
}

fn watch_connection(
    handle: &LoopHandle<'static, LoopData>,
    accepted: Accepted,
) -> Result<(), calloop::Error> {
    let Accepted { id, stream } = accepted;
    handle
        .insert_source(
            Generic::new(stream, Interest::READ, Mode::Level),
            move |_, _, data| {
                let incoming = data.state.control.read(id);
                let closed = incoming.closed;
                if let Some(layout) = incoming.into_layout() {
                    data.state.set_layout(layout);
                }
                Ok(if closed {
                    info!("controller disconnected");
                    PostAction::Remove
                } else {
                    PostAction::Continue
                })
            },
        )
        .map(drop)
        .map_err(|err| err.error)
}
