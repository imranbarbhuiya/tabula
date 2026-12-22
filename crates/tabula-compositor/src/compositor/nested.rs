//! The development backend: one output shown in a window of the host session.

use std::{io, time::Duration};

use smithay::{
    backend::{
        SwapBuffersError,
        renderer::{
            damage::{Error as DamageError, OutputDamageTracker},
            gles::GlesRenderer,
        },
        winit::{self, WinitEvent, WinitEventLoop, WinitGraphicsBackend},
    },
    desktop::{
        Space, Window,
        space::{SpaceRenderElements, space_render_elements},
    },
    output::{Mode, Output, OutputNoMode, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            self, EventSource, LoopHandle, Poll, PostAction, Readiness, Token, TokenFactory,
            timer::{TimeoutAction, Timer},
        },
        winit::{
            dpi::LogicalSize, platform::pump_events::PumpStatus, window::Window as HostWindow,
        },
    },
    utils::{Physical, Size, Transform},
};
use tracing::{info, warn};

use super::{Error, LoopData, state::State};

const REFRESH_MILLIHERTZ: i32 = 60_000;
const FRAME_INTERVAL: Duration =
    Duration::from_nanos(1_000_000_000_000 / REFRESH_MILLIHERTZ as u64);
const INITIAL_SIZE: LogicalSize<f64> = LogicalSize::new(1280.0, 800.0);
const BACKGROUND: [f32; 4] = [0.07, 0.08, 0.10, 1.0];

enum Repaint {
    /// The host has not asked for a first frame. Presenting earlier would
    /// attach a buffer to a window the host has not configured yet.
    AwaitingHost,
    Everything,
    /// Only what changed, given the age of the buffer the next frame draws into.
    Damage {
        buffer_age: usize,
    },
}

pub struct NestedOutput {
    backend: WinitGraphicsBackend<GlesRenderer>,
    output: Output,
    damage_tracker: OutputDamageTracker,
    repaint: Repaint,
}

enum HostEvent {
    Window(WinitEvent),
    /// The host session is gone, or its event loop gave up. Nothing follows.
    Gone,
}

/// The host's events, ending with [`HostEvent::Gone`].
///
/// Smithay's own event source for the host drops out of the event loop without a word when the
/// host goes away, which would leave the compositor running with nothing to show it.
struct HostEvents {
    host: WinitEventLoop,
    pending: Vec<HostEvent>,
    gone: bool,
    wake: Option<Token>,
}

impl HostEvents {
    fn collect(&mut self) {
        if self.gone {
            return;
        }
        let pending = &mut self.pending;
        let status = self
            .host
            .dispatch_new_events(|event| pending.push(HostEvent::Window(event)));
        if matches!(status, PumpStatus::Exit(_)) {
            self.gone = true;
            self.pending.push(HostEvent::Gone);
        }
    }
}

impl EventSource for HostEvents {
    type Event = HostEvent;
    type Metadata = ();
    type Ret = ();
    type Error = io::Error;

    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;

    // The host's connection is also read while rendering, so events can be waiting with
    // nothing left on the connection to wake the loop for them.
    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        self.collect();
        Ok(self
            .wake
            .filter(|_| !self.pending.is_empty())
            .map(|token| (Readiness::EMPTY, token)))
    }

    fn process_events<F>(
        &mut self,
        _readiness: Readiness,
        _token: Token,
        mut callback: F,
    ) -> Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        self.collect();
        for event in self.pending.drain(..) {
            callback(event, &mut ());
        }
        Ok(if self.gone {
            PostAction::Remove
        } else {
            PostAction::Continue
        })
    }

    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.wake = Some(factory.token());
        self.host.register(poll, factory)
    }

    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.wake = Some(factory.token());
        self.host.reregister(poll, factory)
    }

    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.wake = None;
        self.host.unregister(poll)
    }
}

/// Opens the host window, advertises it to clients as the only output, and
/// registers the host's events and the frame clock on the event loop.
pub fn init(
    handle: &LoopHandle<'static, LoopData>,
    state: &mut State,
) -> Result<NestedOutput, Error> {
    let attributes = HostWindow::default_attributes()
        .with_title("Tabula")
        .with_inner_size(INITIAL_SIZE);
    let (backend, host) = winit::init_from_attributes::<GlesRenderer>(attributes)?;

    let output = Output::new(
        "nested".to_owned(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Tabula".to_owned(),
            model: "Nested window".to_owned(),
        },
    );
    output.create_global::<State>(&state.display_handle);
    // The window's framebuffer has its origin at the bottom left.
    output.change_current_state(None, Some(Transform::Flipped180), None, None);
    resize(&output, backend.window_size());
    state.space.map_output(&output, (0, 0));

    let host_events = HostEvents {
        host,
        pending: Vec::new(),
        gone: false,
        wake: None,
    };
    handle.insert_source(host_events, |event, _, data| match event {
        HostEvent::Window(WinitEvent::Resized { size, .. }) => {
            resize(&data.output.output, size);
            data.state.arrange();
        }
        HostEvent::Window(WinitEvent::Redraw) => data.output.repaint = Repaint::Everything,
        HostEvent::Window(WinitEvent::Input(event)) => data.state.process_input_event(event),
        HostEvent::Window(WinitEvent::CloseRequested) => {
            info!("host window closed, shutting down");
            data.loop_signal.stop();
        }
        HostEvent::Window(WinitEvent::Focus(false)) => data.state.release_keys(),
        HostEvent::Window(WinitEvent::Focus(true)) => {}
        HostEvent::Gone => {
            data.failure = Some(Error::HostGone);
            data.loop_signal.stop();
        }
    })?;

    handle.insert_source(Timer::immediate(), |_, _, data| {
        match data.output.frame(&data.state) {
            Ok(()) => TimeoutAction::ToDuration(FRAME_INTERVAL),
            Err(err) => {
                data.failure = Some(Error::ContextLost(err));
                data.loop_signal.stop();
                TimeoutAction::Drop
            }
        }
    })?;

    Ok(NestedOutput {
        damage_tracker: OutputDamageTracker::from_output(&output),
        backend,
        output,
        repaint: Repaint::AwaitingHost,
    })
}

/// Makes the mode for a host window of `size` the output's only mode. The output follows the
/// window, so the size the window has is the one mode there is, current and preferred.
fn resize(output: &Output, size: Size<i32, Physical>) {
    let mode = Mode {
        size,
        refresh: REFRESH_MILLIHERTZ,
    };
    output.set_preferred(mode);
    output.change_current_state(Some(mode), None, None, None);
    for old in output.modes() {
        if old != mode {
            output.delete_mode(old);
        }
    }
}

fn no_mode(err: OutputNoMode) -> SwapBuffersError {
    SwapBuffersError::TemporaryFailure(Box::new(err))
}

impl NestedOutput {
    /// Presents what changed since the last frame and tells clients to draw
    /// their next one. Fails only when the rendering context is gone for good.
    fn frame(&mut self, state: &State) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if matches!(self.repaint, Repaint::AwaitingHost) {
            return Ok(());
        }

        match self.render(&state.space) {
            Ok(()) => {}
            Err(SwapBuffersError::ContextLost(err)) => return Err(err),
            Err(err) => {
                warn!("skipped a frame: {err}");
                self.repaint = Repaint::Everything;
            }
        }

        let now = state.clock.now();
        for window in state.space.elements() {
            window.send_frame(&self.output, now, Some(Duration::ZERO), |_, _| {
                Some(self.output.clone())
            });
        }
        Ok(())
    }

    fn render(&mut self, space: &Space<Window>) -> Result<(), SwapBuffersError> {
        let age = match self.repaint {
            Repaint::Damage { buffer_age } => buffer_age,
            Repaint::Everything | Repaint::AwaitingHost => 0,
        };
        // A buffer of unknown age can not be built on: a frame into it is a redraw of the whole
        // output. Where the host never tells the age, that would be every frame, so such a
        // frame is only drawn once something changed.
        let unknown_age = matches!(self.repaint, Repaint::Damage { buffer_age: 0 });

        let damage = {
            let (renderer, mut framebuffer) = self.backend.bind()?;
            let elements: Vec<SpaceRenderElements<GlesRenderer, _>> =
                space_render_elements(renderer, [space], &self.output, 1.0).map_err(no_mode)?;

            if unknown_age {
                let (changed, _) = self
                    .damage_tracker
                    .damage_output(1, &elements)
                    .map_err(no_mode)?;
                if changed.is_none() {
                    return Ok(());
                }
            }
            self.damage_tracker
                .render_output(renderer, &mut framebuffer, age, &elements, BACKGROUND)
                .map_err(|err| match err {
                    DamageError::Rendering(err) => SwapBuffersError::from(err),
                    DamageError::OutputNoMode(err) => no_mode(err),
                })?
                .damage
                .cloned()
        };

        if let Some(damage) = damage {
            self.backend.submit(Some(&damage))?;
            // The age can only be read while the window's surface is current.
            // That holds right after presenting, but not at the start of the
            // next frame if a client's buffer was imported in between.
            self.repaint = Repaint::Damage {
                buffer_age: self.backend.buffer_age().unwrap_or(0),
            };
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(w: i32, h: i32) -> Mode {
        Mode {
            size: (w, h).into(),
            refresh: REFRESH_MILLIHERTZ,
        }
    }

    #[test]
    fn the_output_has_one_mode_however_often_the_host_window_is_resized() {
        let output = Output::new(
            "test".to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: String::new(),
                model: String::new(),
            },
        );

        for (w, h) in [(1280, 800), (1000, 600), (1280, 800), (640, 480)] {
            resize(&output, (w, h).into());
            assert_eq!(output.modes(), [mode(w, h)]);
            assert_eq!(output.current_mode(), Some(mode(w, h)));
            assert_eq!(output.preferred_mode(), Some(mode(w, h)));
        }
    }
}
