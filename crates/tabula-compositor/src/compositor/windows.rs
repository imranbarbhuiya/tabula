//! The toplevels that exist, and carrying out the plan for them.

use std::mem;

use smithay::{
    backend::renderer::utils::with_renderer_surface_state,
    desktop::{PopupUngrabStrategy, Window},
    input::pointer::MotionEvent,
    reexports::{
        wayland_protocols::xdg::{
            decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
            shell::server::xdg_toplevel::State as ToplevelFlag,
        },
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{
        compositor::with_states,
        shell::xdg::{ToplevelState, ToplevelSurface, XdgToplevelSurfaceData},
    },
};
use tabula_scene::Layout;
use tracing::info;

use super::state::State;
use crate::{
    arrange::{Plan, Shown, Size, WindowInfo},
    control::{Event, OpenWindow, WindowId},
};

pub struct ClientWindow {
    pub id: WindowId,
    pub window: Window,
    /// The app id the controller knows the window by. Unset until the window's first commit,
    /// and for as long as it has no app id.
    app_id: Option<String>,
    has_buffer: bool,
    drawn: Size,
}

impl ClientWindow {
    pub fn is(&self, toplevel: &WlSurface) -> bool {
        self.window
            .toplevel()
            .is_some_and(|own| own.wl_surface() == toplevel)
    }
}

impl State {
    pub fn window_of(&self, toplevel: &WlSurface) -> Option<&Window> {
        self.windows
            .iter()
            .find(|entry| entry.is(toplevel))
            .map(|entry| &entry.window)
    }

    /// The windows a layout can name, for a controller that has just connected.
    pub fn open_windows(&self) -> Vec<OpenWindow> {
        self.windows
            .iter()
            .filter_map(|entry| {
                Some(OpenWindow {
                    window: entry.id,
                    app_id: entry.app_id.clone()?,
                })
            })
            .collect()
    }

    pub fn track(&mut self, toplevel: ToplevelSurface) {
        self.windows_opened += 1;
        self.windows.push(ClientWindow {
            id: WindowId(self.windows_opened),
            window: Window::new_wayland_window(toplevel),
            app_id: None,
            has_buffer: false,
            drawn: Size { w: 0, h: 0 },
        });
    }

    pub fn untrack(&mut self, toplevel: &WlSurface) {
        let Some(index) = self.windows.iter().position(|entry| entry.is(toplevel)) else {
            return;
        };
        let closed = self.windows.remove(index);
        if let Some(app_id) = closed.app_id {
            info!(window = closed.id.0, %app_id, "window closed");
            self.control.send(&Event::WindowClosed {
                window: closed.id,
                app_id,
            });
        }
        self.arrange();
    }

    /// Follows a commit on a toplevel's own surface: its first one makes the window known and
    /// is owed a configure, and gaining or losing a buffer changes whether it can be on screen.
    pub fn toplevel_committed(&mut self, surface: &WlSurface) {
        let Some(index) = self.windows.iter().position(|entry| entry.is(surface)) else {
            return;
        };
        let entry = &mut self.windows[index];
        let Some(toplevel) = entry.window.toplevel().cloned() else {
            return;
        };

        let has_buffer =
            with_renderer_surface_state(surface, |state| state.buffer().is_some()) == Some(true);
        let buffer_changed = mem::replace(&mut entry.has_buffer, has_buffer) != has_buffer;

        let geometry = entry.window.geometry().size;
        let drawn = Size {
            w: geometry.w,
            h: geometry.h,
        };
        if has_buffer && mem::replace(&mut entry.drawn, drawn) != drawn {
            info!(
                window = entry.id.0,
                width = drawn.w,
                height = drawn.h,
                "window drew at a new size"
            );
        }

        let first = !toplevel.is_initial_configure_sent();
        if first {
            self.report_app_id(index);
        }
        if first || buffer_changed {
            self.arrange();
        }
        if first {
            toplevel.send_configure();
        }
    }

    pub fn app_id_changed(&mut self, toplevel: &ToplevelSurface) {
        // Until its first commit a window is not known under any app id; that commit reads it.
        if !toplevel.is_initial_configure_sent() {
            return;
        }
        let surface = toplevel.wl_surface();
        if let Some(index) = self.windows.iter().position(|entry| entry.is(surface)) {
            self.report_app_id(index);
            self.arrange();
        }
    }

    /// Tells the controller if the window at `index` is now known by another app id than
    /// before, or by one for the first time.
    fn report_app_id(&mut self, index: usize) {
        let entry = &mut self.windows[index];
        let Some(toplevel) = entry.window.toplevel() else {
            return;
        };
        let current = with_states(toplevel.wl_surface(), |states| {
            let data = states.data_map.get::<XdgToplevelSurfaceData>()?;
            data.lock().ok()?.app_id.clone()
        })
        .filter(|app_id| !app_id.is_empty());
        if entry.app_id == current {
            return;
        }

        let window = entry.id;
        let previous = mem::replace(&mut entry.app_id, current.clone());
        if let Some(app_id) = previous {
            info!(window = window.0, %app_id, "window closed");
            self.control.send(&Event::WindowClosed { window, app_id });
        }
        if let Some(app_id) = current {
            info!(window = window.0, %app_id, "window opened");
            self.control.send(&Event::WindowOpened { window, app_id });
        }
    }

    pub fn set_layout(&mut self, layout: Layout) {
        if layout == self.layout {
            return;
        }
        info!(surfaces = layout.surfaces().len(), "layout replaced");
        self.layout = layout;
        self.arrange();
    }

    pub fn output_size(&self) -> Size {
        self.space
            .outputs()
            .next()
            .and_then(|output| self.space.output_geometry(output))
            .map_or(Size { w: 0, h: 0 }, |geometry| Size {
                w: geometry.size.w,
                h: geometry.size.h,
            })
    }

    /// Makes the screen what the layout, the output and the windows call for. Safe to call
    /// whenever any of them may have changed.
    pub fn arrange(&mut self) {
        let output = self.output_size();
        let offered: Vec<WindowInfo<'_>> = self
            .windows
            .iter()
            .filter_map(|entry| {
                Some(WindowInfo {
                    id: entry.id,
                    app_id: entry.app_id.as_deref()?,
                })
            })
            .collect();
        let plan = self.arranger.plan(&self.layout, output, &offered);

        for entry in &self.windows {
            let Some(toplevel) = entry.window.toplevel() else {
                continue;
            };
            let shown = plan.get(entry.id);
            toplevel.with_pending_state(|state| configure(state, shown));
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }

        self.log_changes(&plan);
        let restacked = self.restack(&plan);
        self.give_keyboard(&plan);
        if restacked {
            self.refresh_pointer_focus();
        }
        self.plan = plan;
    }

    /// Puts the planned windows that have something to show on screen, in order, and takes
    /// every other window off it. Returns whether anything moved.
    fn restack(&mut self, plan: &Plan) -> bool {
        let wanted: Vec<(Window, Point<i32, Logical>)> = plan
            .shown()
            .iter()
            .filter_map(|shown| {
                let entry = self.windows.iter().find(|entry| entry.id == shown.window)?;
                entry
                    .has_buffer
                    .then(|| (entry.window.clone(), (shown.rect.x, shown.rect.y).into()))
            })
            .collect();
        let present: Vec<(Window, Point<i32, Logical>)> = self
            .space
            .elements()
            .filter_map(|window| Some((window.clone(), self.space.element_location(window)?)))
            .collect();
        if wanted == present {
            return false;
        }

        for (window, _) in &present {
            if !wanted.iter().any(|(kept, _)| kept == window) {
                self.space.unmap_elem(window);
            }
        }
        // Mapping moves a window to the top, so going back to front leaves them in plan order.
        for (window, location) in wanted {
            self.space.map_element(window, location, false);
        }
        true
    }

    /// Gives the keyboard to the focused window once it is on screen, and to nothing otherwise.
    fn give_keyboard(&mut self, plan: &Plan) {
        let focused = plan
            .focused()
            .and_then(|id| self.windows.iter().find(|entry| entry.id == id))
            .filter(|entry| entry.has_buffer);
        let target = focused
            .and_then(|entry| entry.window.toplevel())
            .map(|toplevel| toplevel.wl_surface().clone());

        if target != self.keyboard_target {
            match focused {
                Some(entry) => info!(window = entry.id.0, "keyboard focus moved"),
                None => info!("keyboard focus cleared"),
            }
            self.keyboard_target = target;
        }
        self.settle_keyboard();
    }

    /// Puts the keyboard back where the plan gave it, if it is anywhere else.
    ///
    /// Arranging is not the only thing that moves it: a popup's grab takes it for the popup
    /// and, when the grab ends, has Smithay hand it to the popup's window, whatever the plan
    /// says by then. So this runs after every turn of the event loop as well.
    pub fn settle_keyboard(&mut self) {
        if let Some(grab) = &self.popup_grab {
            let for_target = grab.keyboard_grab_start_data().focus == self.keyboard_target;
            if for_target && !grab.has_ended() {
                return;
            }
            self.end_popup_grab();
        }

        let keyboard = self.keyboard.clone();
        if keyboard.current_focus() != self.keyboard_target {
            let target = self.keyboard_target.clone();
            keyboard.set_focus(self, target, SERIAL_COUNTER.next_serial());
        }
    }

    /// Dismisses the popups that hold a grab and takes keyboard and pointer back from them.
    fn end_popup_grab(&mut self) {
        let Some(mut grab) = self.popup_grab.take() else {
            return;
        };
        grab.ungrab(PopupUngrabStrategy::All);

        // The keyboard first: the pointer's grab, on its way out, gives the keyboard to the
        // popup's window if the keyboard is still grabbed.
        let keyboard = self.keyboard.clone();
        if keyboard.has_grab(grab.serial()) {
            keyboard.unset_grab(self);
        }
        let pointer = self.pointer.clone();
        if pointer.has_grab(grab.serial()) {
            let time = self.now_msec();
            pointer.unset_grab(self, SERIAL_COUNTER.next_serial(), time);
        }
    }

    /// Re-evaluates what is under the pointer after windows moved without the pointer moving,
    /// so a window that left the screen stops receiving its events.
    fn refresh_pointer_focus(&mut self) {
        let pointer = self.pointer.clone();
        let location = pointer.current_location();
        let under = self.surface_under(location);
        let time = self.now_msec();
        pointer.motion(
            self,
            under,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
    }

    fn log_changes(&self, plan: &Plan) {
        for shown in plan.shown() {
            if self.plan.get(shown.window) != Some(shown) {
                info!(
                    window = shown.window.0,
                    surface = %shown.surface,
                    x = shown.rect.x,
                    y = shown.rect.y,
                    width = shown.rect.w,
                    height = shown.rect.h,
                    fullscreen = shown.fullscreen,
                    focused = shown.focused,
                    "window placed"
                );
            }
        }
        for shown in self.plan.shown() {
            let exists = self.windows.iter().any(|entry| entry.id == shown.window);
            if exists && plan.get(shown.window).is_none() {
                info!(window = shown.window.0, surface = %shown.surface, "window hidden");
            }
        }

        let order =
            |plan: &Plan| -> Vec<u64> { plan.shown().iter().map(|shown| shown.window.0).collect() };
        if order(plan) != order(&self.plan) {
            info!(back_to_front = ?order(plan), "windows stacked");
        }
    }
}

/// Writes what the plan says about a window into the state its client is told. A shown window
/// is told to fill its rectangle edge to edge and leave decorations to the compositor, which
/// draws none; a hidden one is told it is not being shown and keeps the size it has.
fn configure(state: &mut ToplevelState, shown: Option<&Shown>) {
    const TILED: [ToplevelFlag; 4] = [
        ToplevelFlag::TiledLeft,
        ToplevelFlag::TiledRight,
        ToplevelFlag::TiledTop,
        ToplevelFlag::TiledBottom,
    ];
    let mut flag = |flag: ToplevelFlag, on: bool| {
        if on {
            state.states.set(flag);
        } else {
            state.states.unset(flag);
        }
    };

    flag(ToplevelFlag::Suspended, shown.is_none());
    flag(
        ToplevelFlag::Activated,
        shown.is_some_and(|shown| shown.focused),
    );
    if let Some(shown) = shown {
        flag(ToplevelFlag::Fullscreen, shown.fullscreen);
        for edge in TILED {
            flag(edge, !shown.fullscreen);
        }
    }

    state.decoration_mode = Some(DecorationMode::ServerSide);
    if let Some(shown) = shown {
        let size = (shown.rect.w, shown.rect.h).into();
        state.size = Some(size);
        state.bounds = Some(size);
    }
}

#[cfg(test)]
mod tests {
    use tabula_scene::SurfaceId;

    use super::*;
    use crate::arrange::Rect;

    const TILED: [ToplevelFlag; 4] = [
        ToplevelFlag::TiledLeft,
        ToplevelFlag::TiledRight,
        ToplevelFlag::TiledTop,
        ToplevelFlag::TiledBottom,
    ];

    fn shown(rect: Rect, fullscreen: bool, focused: bool) -> Shown {
        Shown {
            window: WindowId(1),
            surface: SurfaceId::new("main").unwrap(),
            rect,
            fullscreen,
            focused,
        }
    }

    fn half() -> Rect {
        Rect {
            x: 640,
            y: 0,
            w: 640,
            h: 800,
        }
    }

    fn whole() -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: 1280,
            h: 800,
        }
    }

    fn configured(shown: Option<&Shown>) -> ToplevelState {
        let mut state = ToplevelState::default();
        configure(&mut state, shown);
        state
    }

    fn tiled_edges(state: &ToplevelState) -> usize {
        TILED
            .into_iter()
            .filter(|edge| state.states.contains(*edge))
            .count()
    }

    #[test]
    fn a_window_in_a_region_is_tiled_at_the_size_of_its_rectangle() {
        let state = configured(Some(&shown(half(), false, true)));

        assert_eq!(state.size, Some((640, 800).into()));
        assert_eq!(state.bounds, Some((640, 800).into()));
        assert_eq!(tiled_edges(&state), 4);
        assert!(state.states.contains(ToplevelFlag::Activated));
        assert!(!state.states.contains(ToplevelFlag::Fullscreen));
        assert!(!state.states.contains(ToplevelFlag::Suspended));
        assert_eq!(state.decoration_mode, Some(DecorationMode::ServerSide));
    }

    #[test]
    fn a_fullscreen_window_is_fullscreen_and_not_tiled() {
        let state = configured(Some(&shown(whole(), true, true)));

        assert_eq!(state.size, Some((1280, 800).into()));
        assert_eq!(state.bounds, Some((1280, 800).into()));
        assert!(state.states.contains(ToplevelFlag::Fullscreen));
        assert_eq!(tiled_edges(&state), 0);
    }

    #[test]
    fn only_a_focused_window_is_activated() {
        let state = configured(Some(&shown(half(), false, false)));

        assert!(!state.states.contains(ToplevelFlag::Activated));
        assert!(!state.states.contains(ToplevelFlag::Suspended));
        assert_eq!(tiled_edges(&state), 4);
    }

    #[test]
    fn a_window_that_was_never_shown_is_suspended_and_told_no_size() {
        let state = configured(None);

        assert!(state.states.contains(ToplevelFlag::Suspended));
        assert!(!state.states.contains(ToplevelFlag::Activated));
        assert_eq!(state.size, None);
        assert_eq!(state.bounds, None);
        assert_eq!(state.decoration_mode, Some(DecorationMode::ServerSide));
    }

    #[test]
    fn a_hidden_window_keeps_its_size_and_shape_but_not_the_focus() {
        let mut state = configured(Some(&shown(whole(), true, true)));
        configure(&mut state, None);

        assert!(state.states.contains(ToplevelFlag::Suspended));
        assert!(!state.states.contains(ToplevelFlag::Activated));
        assert!(state.states.contains(ToplevelFlag::Fullscreen));
        assert_eq!(state.size, Some((1280, 800).into()));
        assert_eq!(state.bounds, Some((1280, 800).into()));
    }

    #[test]
    fn a_window_that_returns_takes_the_state_of_its_new_place() {
        let mut state = configured(Some(&shown(whole(), true, true)));
        configure(&mut state, None);
        configure(&mut state, Some(&shown(half(), false, false)));

        assert_eq!(state.size, Some((640, 800).into()));
        assert_eq!(state.bounds, Some((640, 800).into()));
        assert_eq!(tiled_edges(&state), 4);
        for gone in [
            ToplevelFlag::Suspended,
            ToplevelFlag::Fullscreen,
            ToplevelFlag::Activated,
        ] {
            assert!(!state.states.contains(gone), "{gone:?}");
        }
    }
}
