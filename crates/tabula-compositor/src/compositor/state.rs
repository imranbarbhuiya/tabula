use std::time::Instant;

use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    desktop::{PopupManager, Space, Window, WindowSurfaceType},
    input::{SeatState, keyboard, keyboard::KeyboardHandle, pointer::PointerHandle},
    reexports::wayland_server::{
        DisplayHandle,
        backend::{ClientData, ClientId, DisconnectReason},
        protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        selection::data_device::DataDeviceState,
        shell::xdg::XdgShellState,
        shm::ShmState,
    },
};
use tracing::info;

const KEY_REPEAT_DELAY_MS: i32 = 200;
const KEY_REPEAT_RATE_HZ: i32 = 25;

pub struct State {
    pub start_time: Instant,
    pub display_handle: DisplayHandle,

    pub space: Space<Window>,
    /// Toplevels that exist but have not committed their first buffer.
    pub unmapped: Vec<Window>,
    pub popups: PopupManager,

    pub keyboard: KeyboardHandle<Self>,
    pub pointer: PointerHandle<Self>,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
}

impl State {
    pub fn new(display_handle: DisplayHandle) -> Result<Self, keyboard::Error> {
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&display_handle, "seat0");
        let keyboard = seat.add_keyboard(
            keyboard::XkbConfig::default(),
            KEY_REPEAT_DELAY_MS,
            KEY_REPEAT_RATE_HZ,
        )?;
        let pointer = seat.add_pointer();

        Ok(Self {
            start_time: Instant::now(),
            space: Space::default(),
            unmapped: Vec::new(),
            popups: PopupManager::default(),
            keyboard,
            pointer,
            compositor_state: CompositorState::new::<Self>(&display_handle),
            xdg_shell_state: XdgShellState::new::<Self>(&display_handle),
            shm_state: ShmState::new::<Self>(&display_handle, Vec::new()),
            seat_state,
            data_device_state: DataDeviceState::new::<Self>(&display_handle),
            display_handle,
        })
    }

    pub fn mapped_window(&self, toplevel: &WlSurface) -> Option<&Window> {
        self.space
            .elements()
            .find(|window| is_toplevel(window, toplevel))
    }

    /// Maps a pending toplevel once its surface has a buffer.
    pub fn map_if_ready(&mut self, surface: &WlSurface) {
        let Some(index) = self
            .unmapped
            .iter()
            .position(|window| is_toplevel(window, surface))
        else {
            return;
        };
        let has_buffer = with_renderer_surface_state(surface, |state| state.buffer().is_some());
        if has_buffer != Some(true) {
            return;
        }

        let window = self.unmapped.swap_remove(index);
        let size = window.geometry().size;
        self.space.map_element(window.clone(), (0, 0), false);
        info!(width = size.w, height = size.h, "toplevel mapped");
        self.focus(Some(&window));
    }

    /// Gives keyboard focus to `window` and raises it, or clears the focus.
    pub fn focus(&mut self, window: Option<&Window>) {
        if let Some(window) = window {
            self.space.raise_element(window, true);
        }
        for toplevel in self.space.elements().filter_map(Window::toplevel) {
            toplevel.send_pending_configure();
        }

        let surface = window
            .and_then(Window::toplevel)
            .map(|toplevel| toplevel.wl_surface().clone());
        let keyboard = self.keyboard.clone();
        keyboard.set_focus(self, surface, SERIAL_COUNTER.next_serial());
    }

    /// The surface under `position` and that surface's origin, both in
    /// global coordinates.
    pub fn surface_under(
        &self,
        position: Point<f64, Logical>,
    ) -> Option<(WlSurface, Point<f64, Logical>)> {
        let (window, location) = self.space.element_under(position)?;
        let (surface, offset) =
            window.surface_under(position - location.to_f64(), WindowSurfaceType::ALL)?;
        Some((surface, (offset + location).to_f64()))
    }
}

pub fn is_toplevel(window: &Window, surface: &WlSurface) -> bool {
    window
        .toplevel()
        .is_some_and(|toplevel| toplevel.wl_surface() == surface)
}

#[derive(Default)]
pub struct ClientState {
    pub compositor: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, client_id: ClientId) {
        info!(?client_id, "client connected");
    }

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        info!(?client_id, ?reason, "client disconnected");
    }
}
