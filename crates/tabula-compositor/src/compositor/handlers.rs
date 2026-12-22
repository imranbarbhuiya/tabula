use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_data_device, delegate_output, delegate_seat, delegate_shm,
    delegate_xdg_decoration, delegate_xdg_shell,
    desktop::{
        PopupKeyboardGrab, PopupKind, PopupPointerGrab, PopupUngrabStrategy,
        find_popup_root_surface, get_popup_toplevel_coords,
    },
    input::{Seat, SeatHandler, SeatState, pointer::Focus},
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        wayland_server::{
            Client, Resource,
            protocol::{
                wl_buffer::WlBuffer, wl_output::WlOutput, wl_seat::WlSeat, wl_surface::WlSurface,
            },
        },
    },
    utils::{Logical, Rectangle, Serial},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            CompositorClientState, CompositorHandler, CompositorState, get_parent,
            is_sync_subsurface,
        },
        output::OutputHandler,
        selection::{
            SelectionHandler,
            data_device::{
                ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
                set_data_device_focus,
            },
        },
        shell::xdg::{
            PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler, XdgShellState,
            decoration::XdgDecorationHandler,
        },
        shm::{ShmHandler, ShmState},
    },
};
use tracing::warn;

use super::state::{ClientState, State};

impl CompositorHandler for State {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("every client is inserted with ClientState")
            .compositor
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);

        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self.window_of(&root) {
                window.on_commit();
            }
        }

        self.popups.commit(surface);
        self.toplevel_committed(surface);
        self.configure_new_popup(surface);
    }
}

impl State {
    /// A popup may only attach a buffer after acking a first configure, which
    /// is owed in reply to its first, buffer-less commit.
    fn configure_new_popup(&self, surface: &WlSurface) {
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface)
            && !popup.is_initial_configure_sent()
            && let Err(err) = popup.send_configure()
        {
            warn!("failed to configure a popup: {err}");
        }
    }

    /// Where the popup goes, relative to its parent: where its positioner puts it once it is
    /// kept inside the rectangle the layout gives the popup's window.
    ///
    /// The layout alone hands out the screen, and that rectangle is all of it the program has.
    /// A popup also stacks with its window, so outside the rectangle it could lie under a
    /// surface stacked higher, cut off where its program can not know.
    fn popup_geometry(
        &self,
        popup: &PopupSurface,
        positioner: PositionerState,
    ) -> Rectangle<i32, Logical> {
        let kind = PopupKind::Xdg(popup.clone());
        let placed = find_popup_root_surface(&kind)
            .ok()
            .and_then(|root| self.windows.iter().find(|entry| entry.is(&root)))
            .and_then(|entry| self.plan.get(entry.id));
        let Some(placed) = placed else {
            return positioner.get_geometry();
        };

        let mut allowed = Rectangle::from_size((placed.rect.w, placed.rect.h).into());
        allowed.loc -= get_popup_toplevel_coords(&kind);
        positioner.get_unconstrained_geometry(allowed)
    }
}

/// Answers a request the scene overrules by telling the client its state again, unchanged.
/// Before the toplevel's first commit there is nothing to repeat; that commit gets the answer.
fn restate(toplevel: &ToplevelSurface) {
    if toplevel.is_initial_configure_sent() {
        toplevel.send_configure();
    }
}

impl BufferHandler for State {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for State {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl XdgShellHandler for State {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        self.track(surface);
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        self.untrack(surface.wl_surface());
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        State::app_id_changed(self, &surface);
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        restate(&surface);
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        restate(&surface);
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, _output: Option<WlOutput>) {
        restate(&surface);
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        restate(&surface);
    }

    fn new_popup(&mut self, surface: PopupSurface, positioner: PositionerState) {
        let geometry = self.popup_geometry(&surface, positioner);
        surface.with_pending_state(|state| state.geometry = geometry);
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            warn!("failed to track a popup: {err}");
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        let geometry = self.popup_geometry(&surface, positioner);
        surface.with_pending_state(|state| {
            state.geometry = geometry;
            state.positioner = positioner;
        });
        surface.send_repositioned(token);
    }

    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        let Some(seat) = Seat::<Self>::from_resource(&seat) else {
            return;
        };
        let popup = PopupKind::Xdg(surface.clone());
        let Ok(root) = find_popup_root_surface(&popup) else {
            return;
        };
        // A grab takes the keyboard, and gives it to the popup's window when it ends. Only the
        // window the layout focuses may have it, so any other window's grab is denied, which
        // the protocol has the compositor do by dismissing the popup.
        if self.keyboard_target.as_ref() != Some(&root) {
            surface.send_popup_done();
            return;
        }
        let Ok(mut grab) = self.popups.grab_popup(root, popup, &seat, serial) else {
            return;
        };

        let keyboard = self.keyboard.clone();
        let pointer = self.pointer.clone();
        let previous = grab.previous_serial().unwrap_or(serial);
        let other_keyboard_grab =
            keyboard.is_grabbed() && !(keyboard.has_grab(serial) || keyboard.has_grab(previous));
        let other_pointer_grab =
            pointer.is_grabbed() && !(pointer.has_grab(serial) || pointer.has_grab(previous));
        if other_keyboard_grab || other_pointer_grab {
            grab.ungrab(PopupUngrabStrategy::All);
            return;
        }

        keyboard.set_focus(self, grab.current_grab(), serial);
        keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
        pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
        self.popup_grab = Some(grab);
    }
}

impl XdgDecorationHandler for State {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|state| {
            state.decoration_mode = Some(DecorationMode::ServerSide);
        });
        if toplevel.is_initial_configure_sent() {
            // Smithay tells a decoration object its mode with the toplevel's first configure
            // or when the mode changes. This object came after that configure, and the mode is
            // what it has been all along, so it would never be told. A configure sent as if it
            // were the first carries the mode again.
            toplevel.reset_initial_configure_sent();
            toplevel.send_configure();
        }
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        restate(&toplevel);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        restate(&toplevel);
    }
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let client = focused.and_then(|surface| self.display_handle.get_client(surface.id()).ok());
        set_data_device_focus(&self.display_handle, seat, client);
    }
}

impl SelectionHandler for State {
    type SelectionUserData = ();
}

impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for State {}
impl ServerDndGrabHandler for State {}

impl OutputHandler for State {}

delegate_compositor!(State);
delegate_shm!(State);
delegate_xdg_shell!(State);
delegate_xdg_decoration!(State);
delegate_seat!(State);
delegate_data_device!(State);
delegate_output!(State);
