//! A Wayland client that does exactly what a test tells it and remembers what it was told.

use std::{
    fs::{self, File},
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    backend::ObjectId,
    delegate_noop,
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_keyboard::{self, KeyState, WlKeyboard},
        wl_output::{self, WlOutput},
        wl_pointer::{self, WlPointer},
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
        wl_shm::{Format, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::{
    decoration::zv1::client::{
        zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
        zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
    },
    shell::client::{
        xdg_popup::{self, XdgPopup},
        xdg_positioner::{Anchor, ConstraintAdjustment, Gravity, XdgPositioner},
        xdg_surface::{self, XdgSurface},
        xdg_toplevel::{self, XdgToplevel},
        xdg_wm_base::{self, XdgWmBase},
    },
};

use crate::session::PATIENCE;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Enter(ObjectId),
    Leave(ObjectId),
    Press(u32),
    Release(u32),
    /// The modifiers held down changed to this set.
    Modifiers(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Popup {
    Configure { x: i32, y: i32, w: i32, h: i32 },
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub w: i32,
    pub h: i32,
    pub current: bool,
    pub preferred: bool,
}

/// Everything the compositor has told the client, in the order it came.
#[derive(Debug, Default)]
pub struct Seen {
    globals: Vec<(u32, String, u32)>,
    pub keys: Vec<Key>,
    /// The pointer's motions: the time, and where on the surface, in whole pixels.
    pub motions: Vec<(u32, i32, i32)>,
    /// The size each toplevel was last told to take; zero means its own choice.
    pub sizes: Vec<(ObjectId, i32, i32)>,
    /// The surfaces whose configure was acknowledged, once per configure.
    pub configured: Vec<ObjectId>,
    pub popups: Vec<(ObjectId, Popup)>,
    /// For each time a decoration was told its mode, whether the compositor sees to it.
    pub decorations: Vec<bool>,
    pub modes: Vec<Mode>,
    /// The serial of the latest keyboard enter.
    pub serial: u32,
}

pub struct Client {
    queue: EventQueue<Seen>,
    handle: QueueHandle<Seen>,
    pub seen: Seen,
    registry: WlRegistry,
    compositor: WlCompositor,
    shm: WlShm,
    wm_base: XdgWmBase,
    seat: WlSeat,
    decorations: ZxdgDecorationManagerV1,
    runtime_dir: PathBuf,
    buffers: u32,
}

pub struct Window {
    pub surface: WlSurface,
    pub xdg: XdgSurface,
    pub toplevel: XdgToplevel,
}

pub struct PopupWindow {
    pub surface: WlSurface,
    pub xdg: XdgSurface,
    pub popup: XdgPopup,
}

/// Where a popup asks to go: its size, and the rectangle of its parent whose bottom right
/// corner it hangs from. It may be slid back inside whatever confines it, nothing else.
pub struct Placement {
    pub size: (i32, i32),
    pub anchor: (i32, i32, i32, i32),
}

impl Client {
    pub fn connect(runtime_dir: &Path, socket: &str) -> Self {
        let stream = UnixStream::connect(runtime_dir.join(socket)).expect("the Wayland socket");
        let connection = Connection::from_socket(stream).expect("a Wayland connection");
        let mut queue = connection.new_event_queue();
        let handle = queue.handle();
        let registry = connection.display().get_registry(&handle, ());

        let mut seen = Seen::default();
        queue.roundtrip(&mut seen).unwrap();
        let compositor = bind(&registry, &seen, &handle, 4);
        let shm = bind(&registry, &seen, &handle, 1);
        let wm_base = bind(&registry, &seen, &handle, 3);
        let seat: WlSeat = bind(&registry, &seen, &handle, 5);
        let decorations = bind(&registry, &seen, &handle, 1);
        // The seat says what it has before it is asked for any of it.
        queue.roundtrip(&mut seen).unwrap();
        seat.get_keyboard(&handle, ());
        seat.get_pointer(&handle, ());
        queue.roundtrip(&mut seen).unwrap();

        Self {
            queue,
            handle,
            seen,
            registry,
            compositor,
            shm,
            wm_base,
            seat,
            decorations,
            runtime_dir: runtime_dir.to_owned(),
            buffers: 0,
        }
    }

    /// Sends what is pending and takes in everything the compositor says in reply.
    pub fn sync(&mut self) {
        self.queue
            .roundtrip(&mut self.seen)
            .expect("the compositor keeps the client connected");
    }

    /// Waits until what was seen passes `check`.
    pub fn wait<T>(&mut self, what: &str, check: impl Fn(&Seen) -> Option<T>) -> T {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.sync();
            if let Some(found) = check(&self.seen) {
                return found;
            }
            assert!(
                Instant::now() < deadline,
                "{what}: not after {PATIENCE:?}; the client saw {:#?}",
                self.seen
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Binds the output anew, the way a client that starts now would, and returns the modes
    /// it is told.
    pub fn output_modes(&mut self) -> Vec<Mode> {
        self.seen.modes.clear();
        let _output: WlOutput = bind(&self.registry, &self.seen, &self.handle, 2);
        self.sync();
        self.seen.modes.clone()
    }

    fn toplevel(&self, app_id: &str) -> Window {
        let surface = self.compositor.create_surface(&self.handle, ());
        let xdg = self.wm_base.get_xdg_surface(&surface, &self.handle, ());
        let toplevel = xdg.get_toplevel(&self.handle, ());
        toplevel.set_app_id(app_id.to_owned());
        Window {
            surface,
            xdg,
            toplevel,
        }
    }

    /// A toplevel that has made its first commit, the one that asks to be configured.
    pub fn window(&mut self, app_id: &str) -> Window {
        let window = self.toplevel(app_id);
        window.surface.commit();
        window
    }

    /// Like [`window`](Self::window), for a program that asks about decorations before that
    /// commit, as toolkits do.
    pub fn decorated_window(&mut self, app_id: &str) -> (Window, ZxdgToplevelDecorationV1) {
        let window = self.toplevel(app_id);
        let decoration = self.decorate(&window);
        window.surface.commit();
        (window, decoration)
    }

    pub fn decorate(&self, window: &Window) -> ZxdgToplevelDecorationV1 {
        self.decorations
            .get_toplevel_decoration(&window.toplevel, &self.handle, ())
    }

    /// Waits until the window is told to be `size` and draws it in `colour` at that size.
    pub fn show(&mut self, window: &Window, size: (i32, i32), colour: u32) {
        let toplevel = window.toplevel.id();
        self.wait(&format!("the window is told to be {size:?}"), |seen| {
            (told(seen, &toplevel) == Some(size)).then_some(())
        });
        self.fill(&window.surface, size.0, size.1, colour);
    }

    pub fn configures(&self, surface: &ObjectId) -> usize {
        count(&self.seen.configured, surface)
    }

    /// Attaches a buffer of one colour to `surface` and commits it.
    pub fn fill(&mut self, surface: &WlSurface, w: i32, h: i32, colour: u32) {
        self.buffers += 1;
        let path = self
            .runtime_dir
            .join(format!("pixels-{}-{}", std::process::id(), self.buffers));
        let mut file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .unwrap();
        // Once the compositor has the descriptor the name is not needed.
        fs::remove_file(&path).unwrap();
        file.write_all(&colour.to_le_bytes().repeat((w * h) as usize))
            .unwrap();

        let pool = self
            .shm
            .create_pool(file.as_fd(), w * h * 4, &self.handle, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, Format::Xrgb8888, &self.handle, ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        self.sync();
    }

    /// A popup of `parent` that has made its first commit. With `grab` it asks for the
    /// keyboard, naming that serial as the input that opened it.
    pub fn popup(
        &mut self,
        parent: &XdgSurface,
        placement: &Placement,
        grab: Option<u32>,
    ) -> PopupWindow {
        let positioner = self.wm_base.create_positioner(&self.handle, ());
        let (x, y, w, h) = placement.anchor;
        positioner.set_size(placement.size.0, placement.size.1);
        positioner.set_anchor_rect(x, y, w, h);
        positioner.set_anchor(Anchor::BottomRight);
        positioner.set_gravity(Gravity::BottomRight);
        positioner
            .set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::SlideY);

        let surface = self.compositor.create_surface(&self.handle, ());
        let xdg = self.wm_base.get_xdg_surface(&surface, &self.handle, ());
        let popup = xdg.get_popup(Some(parent), &positioner, &self.handle, ());
        positioner.destroy();
        if let Some(serial) = grab {
            popup.grab(&self.seat, serial);
        }
        surface.commit();
        self.sync();
        PopupWindow {
            surface,
            xdg,
            popup,
        }
    }
}

impl Seen {
    /// The surface the keyboard is on, going by the latest thing it said about that.
    pub fn keyboard_on(&self) -> Option<&ObjectId> {
        self.keys.iter().rev().find_map(|key| match key {
            Key::Enter(surface) => Some(Some(surface)),
            Key::Leave(_) => Some(None),
            _ => None,
        })?
    }
}

impl PopupWindow {
    pub fn close(self) {
        self.popup.destroy();
        self.xdg.destroy();
        self.surface.destroy();
    }
}

/// The size `toplevel` was last told to take.
fn told(seen: &Seen, toplevel: &ObjectId) -> Option<(i32, i32)> {
    seen.sizes
        .iter()
        .rev()
        .find(|(id, ..)| id == toplevel)
        .map(|(_, w, h)| (*w, *h))
}

fn count(configured: &[ObjectId], surface: &ObjectId) -> usize {
    configured.iter().filter(|id| *id == surface).count()
}

/// Binds the global of interface `I`, at `version` or the newest the compositor has below it.
fn bind<I>(registry: &WlRegistry, seen: &Seen, handle: &QueueHandle<Seen>, version: u32) -> I
where
    I: Proxy + 'static,
    Seen: Dispatch<I, ()>,
{
    let name = I::interface().name;
    let (global, _, offered) = seen
        .globals
        .iter()
        .find(|(_, interface, _)| interface == name)
        .unwrap_or_else(|| panic!("the compositor has no {name}"));
    registry.bind(*global, version.min(*offered), handle, ())
}

impl Dispatch<WlRegistry, ()> for Seen {
    fn event(
        seen: &mut Self,
        _: &WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            seen.globals.push((name, interface, version));
        }
    }
}

impl Dispatch<XdgWmBase, ()> for Seen {
    fn event(
        _: &mut Self,
        wm_base: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm_base.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for Seen {
    fn event(
        seen: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            seen.configured.push(surface.id());
        }
    }
}

impl Dispatch<XdgToplevel, ()> for Seen {
    fn event(
        seen: &mut Self,
        toplevel: &XdgToplevel,
        event: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            seen.sizes.push((toplevel.id(), width, height));
        }
    }
}

impl Dispatch<XdgPopup, ()> for Seen {
    fn event(
        seen: &mut Self,
        popup: &XdgPopup,
        event: xdg_popup::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => Popup::Configure {
                x,
                y,
                w: width,
                h: height,
            },
            xdg_popup::Event::PopupDone => Popup::Done,
            _ => return,
        };
        seen.popups.push((popup.id(), event));
    }
}

impl Dispatch<ZxdgToplevelDecorationV1, ()> for Seen {
    fn event(
        seen: &mut Self,
        _: &ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event {
            seen.decorations
                .push(mode == WEnum::Value(zxdg_toplevel_decoration_v1::Mode::ServerSide));
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Seen {
    fn event(
        seen: &mut Self,
        _: &WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter {
                serial, surface, ..
            } => {
                seen.serial = serial;
                seen.keys.push(Key::Enter(surface.id()));
            }
            wl_keyboard::Event::Leave { surface, .. } => seen.keys.push(Key::Leave(surface.id())),
            wl_keyboard::Event::Key { key, state, .. } => {
                seen.keys.push(match state {
                    WEnum::Value(KeyState::Pressed) => Key::Press(key),
                    _ => Key::Release(key),
                });
            }
            wl_keyboard::Event::Modifiers { mods_depressed, .. }
                if seen.keys.last() != Some(&Key::Modifiers(mods_depressed)) =>
            {
                seen.keys.push(Key::Modifiers(mods_depressed));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlPointer, ()> for Seen {
    fn event(
        seen: &mut Self,
        _: &WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Motion {
            time,
            surface_x,
            surface_y,
        } = event
        {
            seen.motions
                .push((time, surface_x.round() as i32, surface_y.round() as i32));
        }
    }
}

impl Dispatch<WlOutput, ()> for Seen {
    fn event(
        seen: &mut Self,
        _: &WlOutput,
        event: wl_output::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Mode {
            flags: WEnum::Value(flags),
            width,
            height,
            ..
        } = event
        {
            seen.modes.push(Mode {
                w: width,
                h: height,
                current: flags.contains(wl_output::Mode::Current),
                preferred: flags.contains(wl_output::Mode::Preferred),
            });
        }
    }
}

delegate_noop!(Seen: WlCompositor);
delegate_noop!(Seen: WlShmPool);
delegate_noop!(Seen: XdgPositioner);
delegate_noop!(Seen: ZxdgDecorationManagerV1);
delegate_noop!(Seen: ignore WlShm);
delegate_noop!(Seen: ignore WlBuffer);
delegate_noop!(Seen: ignore WlSurface);
delegate_noop!(Seen: ignore WlSeat);
