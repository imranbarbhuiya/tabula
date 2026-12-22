use smithay::{
    desktop::{PopupGrab, PopupManager, Space, Window, WindowSurfaceType},
    input::{SeatState, keyboard, keyboard::KeyboardHandle, pointer::PointerHandle},
    reexports::wayland_server::{
        DisplayHandle,
        backend::{ClientData, ClientId, DisconnectReason},
        protocol::wl_surface::WlSurface,
    },
    utils::{Clock, Logical, Monotonic, Point},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        selection::data_device::DataDeviceState,
        shell::xdg::{XdgShellState, decoration::XdgDecorationState},
        shm::ShmState,
    },
};
use tabula_scene::Layout;
use tracing::info;

use super::windows::ClientWindow;
use crate::{
    arrange::{Arranger, Plan},
    control::Server,
};

const KEY_REPEAT_DELAY_MS: i32 = 200;
const KEY_REPEAT_RATE_HZ: i32 = 25;

pub struct State {
    /// The clock the host's input events are stamped with. Whatever the compositor sends
    /// clients a time for on its own account reads it too, so they see one timeline.
    pub clock: Clock<Monotonic>,
    pub display_handle: DisplayHandle,

    /// The windows on screen, where the plan puts them.
    pub space: Space<Window>,
    /// Every toplevel, oldest first, on screen or not.
    pub windows: Vec<ClientWindow>,
    pub windows_opened: u64,
    pub popups: PopupManager,
    /// The grab a popup of the keyboard's window holds on keyboard and pointer, if one does.
    pub popup_grab: Option<PopupGrab<Self>>,

    pub layout: Layout,
    pub arranger: Arranger,
    /// The plan the windows were last arranged by.
    pub plan: Plan,
    pub control: Server,

    pub keyboard: KeyboardHandle<Self>,
    /// The toplevel the plan last gave the keyboard to. The keyboard is on it or, while one
    /// of its popups holds a grab, on that popup.
    pub keyboard_target: Option<WlSurface>,
    pub pointer: PointerHandle<Self>,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub shm_state: ShmState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
}

impl State {
    pub fn new(
        display_handle: DisplayHandle,
        layout: Layout,
        control: Server,
    ) -> Result<Self, keyboard::Error> {
        let mut seat_state = SeatState::new();
        let mut seat = seat_state.new_wl_seat(&display_handle, "seat0");
        let keyboard = seat.add_keyboard(
            keyboard::XkbConfig::default(),
            KEY_REPEAT_DELAY_MS,
            KEY_REPEAT_RATE_HZ,
        )?;
        let pointer = seat.add_pointer();

        // The global lives in the display; nothing here needs the handle to it.
        XdgDecorationState::new::<Self>(&display_handle);

        Ok(Self {
            clock: Clock::new(),
            space: Space::default(),
            windows: Vec::new(),
            windows_opened: 0,
            popups: PopupManager::default(),
            popup_grab: None,
            layout,
            arranger: Arranger::default(),
            plan: Plan::default(),
            control,
            keyboard,
            keyboard_target: None,
            pointer,
            compositor_state: CompositorState::new::<Self>(&display_handle),
            xdg_shell_state: XdgShellState::new::<Self>(&display_handle),
            shm_state: ShmState::new::<Self>(&display_handle, Vec::new()),
            seat_state,
            data_device_state: DataDeviceState::new::<Self>(&display_handle),
            display_handle,
        })
    }

    /// The time now as input events carry it.
    pub fn now_msec(&self) -> u32 {
        self.clock.now().as_millis()
    }

    /// The surface under `position` and that surface's origin, both in
    /// global coordinates. Only windows on screen are found.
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
