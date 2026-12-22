//! Tabula's Wayland compositor: it shows the windows of existing programs where the scene says
//! they go.
//!
//! The compositor never decides anything about the screen itself. It is given a
//! [`Layout`](tabula_scene::Layout) over the [`control`] channel, or at start from a file, and
//! [`arrange`] turns that layout, the size of the output and the windows that exist into the
//! one arrangement they call for. Every change to any of the three goes through the same step,
//! so the order in which windows, layouts and resizes arrive does not matter.
//!
//! # What a program's window gets
//!
//! - A window named by a `client` surface is told to be exactly as large as the surface's
//!   placement, as a tiled or fullscreen window without decorations of its own, and is put at
//!   the placement's top-left corner. A program that draws at another size anyway is shown at
//!   that size from the same corner; it is not scaled or clipped.
//! - Windows stack in the order of their surfaces, and the window of the focused surface has
//!   the keyboard. Clicking a window does not move the focus or raise it: only the layout does.
//!   The pointer goes to whichever shown window is under it.
//! - A window no surface names stays off screen and gets neither keyboard nor pointer. Its
//!   program keeps running and is not told to redraw; when a layout names it, it appears with
//!   what it last drew. A window without an app id can not be named, so it is never shown.
//! - When windows share an app id, each surface naming it shows one of them, oldest first, and
//!   the rest wait. [`arrange`] has the exact rule. This includes a second window opened by a
//!   program that is already shown, such as a dialog.
//! - A popup, such as a menu, is kept inside its window's placement: it is moved or resized as
//!   its program allows until it fits. A popup that asks for the keyboard gets it only if its
//!   window has it, and is dismissed otherwise. The keyboard goes back to the window when the
//!   popup closes, and the popup is dismissed if the layout moves the keyboard away first.
//!
//! # Trying it
//!
//! Without a controller, start the compositor nested in a Wayland or X11 session with a layout
//! and a program the layout names:
//!
//! ```sh
//! cargo run -p tabula-compositor -- --layout crates/tabula-compositor/examples/foot.json -- foot
//! ```
//!
//! With one, `examples/controller.rs` sends the layouts typed into it and prints what the
//! compositor reports.
//!
//! `tests/headless` does all of this unattended: it starts the compositor on a virtual X
//! display with terminals and a client of its own, and checks the screen, the keyboard and the
//! control channel. It needs `Xvfb`, `xdotool` and `foot`, and runs only when told they are
//! there:
//!
//! ```sh
//! TABULA_HEADLESS=1 cargo test -p tabula-compositor --test headless -- --test-threads=1
//! ```
//!
//! # Platforms
//!
//! [`control`] and [`arrange`] build on any Unix. The compositor itself is behind the
//! `compositor` feature, on by default, and exists only on Linux. A program that only talks to
//! the compositor depends on this crate with `default-features = false`.

pub mod arrange;
pub mod cli;
pub mod control;

#[cfg(all(target_os = "linux", feature = "compositor"))]
pub mod compositor;
