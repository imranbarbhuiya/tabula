//! The development backend: one output shown in a window of the host session.

use std::time::Duration;

use smithay::{
    backend::{
        SwapBuffersError,
        renderer::{
            damage::{Error as DamageError, OutputDamageTracker},
            element::surface::WaylandSurfaceRenderElement,
            gles::GlesRenderer,
        },
        winit::{self, WinitEvent, WinitGraphicsBackend},
    },
    desktop::{Space, Window, space::render_output},
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        calloop::{
            LoopHandle,
            timer::{TimeoutAction, Timer},
        },
        winit::{dpi::LogicalSize, window::Window as HostWindow},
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

/// Opens the host window, advertises it to clients as the only output, and
/// registers the host's events and the frame clock on the event loop.
pub fn init(
    handle: &LoopHandle<'static, LoopData>,
    state: &mut State,
) -> Result<NestedOutput, Error> {
    let attributes = HostWindow::default_attributes()
        .with_title("Tabula")
        .with_inner_size(INITIAL_SIZE);
    let (backend, host_events) = winit::init_from_attributes::<GlesRenderer>(attributes)?;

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
    let initial_mode = mode(backend.window_size());
    // The window's framebuffer has its origin at the bottom left.
    output.change_current_state(Some(initial_mode), Some(Transform::Flipped180), None, None);
    output.set_preferred(initial_mode);
    state.space.map_output(&output, (0, 0));

    handle.insert_source(host_events, |event, _, data| match event {
        WinitEvent::Resized { size, .. } => {
            let output = &data.output.output;
            output.change_current_state(Some(mode(size)), None, None, None);
            data.state.arrange();
        }
        WinitEvent::Redraw => data.output.repaint = Repaint::Everything,
        WinitEvent::Input(event) => data.state.process_input_event(event),
        WinitEvent::CloseRequested => {
            info!("host window closed, shutting down");
            data.loop_signal.stop();
        }
        WinitEvent::Focus(_) => {}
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

fn mode(size: Size<i32, Physical>) -> Mode {
    Mode {
        size,
        refresh: REFRESH_MILLIHERTZ,
    }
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

        let elapsed = state.start_time.elapsed();
        for window in state.space.elements() {
            window.send_frame(&self.output, elapsed, Some(Duration::ZERO), |_, _| {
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

        let damage = {
            let (renderer, mut framebuffer) = self.backend.bind()?;
            render_output::<_, WaylandSurfaceRenderElement<GlesRenderer>, _, _>(
                &self.output,
                renderer,
                &mut framebuffer,
                1.0,
                age,
                [space],
                &[],
                &mut self.damage_tracker,
                BACKGROUND,
            )
            .map_err(|err| match err {
                DamageError::Rendering(err) => SwapBuffersError::from(err),
                DamageError::OutputNoMode(err) => SwapBuffersError::TemporaryFailure(Box::new(err)),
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
