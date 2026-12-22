//! The compositor as its users meet it: started for real on a virtual X display, shown real
//! programs, driven over its control socket and through the display's keyboard and pointer,
//! and judged by what is on the screen and what the programs are told.
//!
//! Nothing here runs unless `TABULA_HEADLESS=1`, which says that `Xvfb`, `xdotool` and `foot`
//! are installed:
//!
//! ```sh
//! TABULA_HEADLESS=1 cargo test -p tabula-compositor --test headless -- --test-threads=1
//! ```
//!
//! With `TABULA_HEADLESS_ARTIFACTS=<dir>` every test leaves its last screen and its logs there.

#![cfg(target_os = "linux")]

mod client;
mod screen;
mod session;

use std::fs;

use client::{Client, Key, Mode, Placement, Popup, Window};
use session::{Controller, HEIGHT, RawController, Session, WIDTH, enabled, eventually};
use tabula_compositor::{
    arrange::Rect,
    control::{Event, Request, WindowId},
};
use tabula_scene::{
    AppId, Layout, LayoutContent, LayoutSurface, Placement as Place, Region, SurfaceId,
};
use wayland_client::{Proxy, backend::ObjectId};

const RED: u32 = 0x80_20_20;
const BLUE: u32 = 0x20_40_80;
const GREEN: u32 = 0x20_60_20;

/// The key codes the compositor passes on, which are the kernel's.
const KEY_A: u32 = 30;
const KEY_B: u32 = 48;
const SHIFT: u32 = 1;

const WHOLE: Rect = rect(0, 0, WIDTH, HEIGHT);
const LEFT: Rect = rect(0, 0, 640, 800);
const RIGHT: Rect = rect(640, 0, 640, 800);

const fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect { x, y, w, h }
}

fn region(x: f64, y: f64, w: f64, h: f64) -> Place {
    Place::Region(Region::new(x, y, w, h).unwrap())
}

fn left() -> Place {
    region(0.0, 0.0, 0.5, 1.0)
}

fn right() -> Place {
    region(0.5, 0.0, 0.5, 1.0)
}

/// A layout of client surfaces, each named after the app id it shows, back to front.
fn layout(surfaces: &[(&str, Place)], focus: Option<&str>) -> Layout {
    let surfaces = surfaces
        .iter()
        .map(|(app_id, placement)| LayoutSurface {
            id: SurfaceId::new(*app_id).unwrap(),
            content: LayoutContent::Client {
                app_id: AppId::new(*app_id).unwrap(),
            },
            placement: *placement,
        })
        .collect();
    Layout::new(surfaces, focus.map(|id| SurfaceId::new(id).unwrap())).unwrap()
}

fn opened(window: u64, app_id: &str) -> Event {
    Event::WindowOpened {
        window: WindowId(window),
        app_id: app_id.to_owned(),
    }
}

fn closed(window: u64, app_id: &str) -> Event {
    Event::WindowClosed {
        window: WindowId(window),
        app_id: app_id.to_owned(),
    }
}

fn hello() -> Event {
    Event::Hello {
        protocol: 1,
        windows: Vec::new(),
    }
}

/// Two terminals, `term-a` in red and `term-b` in blue, each writing what is typed into it to
/// a file of its own, and a controller that has been told of both.
fn two_terminals(session: &mut Session) -> Controller {
    let controller = session.controller();
    assert_eq!(controller.event(), hello());

    for (app_id, colour) in [("term-a", RED), ("term-b", BLUE)] {
        let typed = session.file(app_id);
        session.terminal(
            app_id,
            colour,
            Some(&format!("exec cat > '{}'", typed.display())),
        );
        let number = if app_id == "term-a" { 1 } else { 2 };
        assert_eq!(controller.event(), opened(number, app_id));
    }
    controller
}

fn typed_into(session: &Session, app_id: &str) -> String {
    fs::read_to_string(session.file(app_id)).unwrap_or_default()
}

/// A client with one window of the given app id, shown in `colour` at `size` once the layout
/// gives it that.
fn window(session: &Session, app_id: &str, size: (i32, i32), colour: u32) -> (Client, Window) {
    let mut client = session.client();
    let window = client.window(app_id);
    client.show(&window, size, colour);
    (client, window)
}

/// Waits until the keyboard is on `surface` of `client`.
fn has_keyboard(client: &mut Client, surface: &ObjectId, what: &str) {
    client.wait(what, |seen| {
        (seen.keyboard_on() == Some(surface)).then_some(())
    });
}

fn set_layout(layout: &Layout) -> String {
    serde_json::to_string(&Request::SetLayout {
        layout: layout.clone(),
    })
    .unwrap()
}

#[test]
fn windows_go_where_the_layout_puts_them() {
    if !enabled("windows_go_where_the_layout_puts_them") {
        return;
    }
    let mut session = Session::start("placement");
    let mut controller = two_terminals(&mut session);

    controller.set_layout(&layout(
        &[("term-a", left()), ("term-b", right())],
        Some("term-a"),
    ));
    session.see("the terminals side by side", |screen| {
        assert_eq!(screen.size(), (WIDTH as usize, HEIGHT as usize));
        screen.shows("term-a", RED, LEFT)?;
        screen.shows("term-b", BLUE, RIGHT)
    });

    // Overlapping regions: the surface named later is on top.
    let a = (region(0.1, 0.1, 0.5, 0.6), rect(128, 80, 640, 480));
    let b = (region(0.5, 0.4, 0.5, 0.6), rect(640, 320, 640, 480));
    controller.set_layout(&layout(&[("term-a", a.0), ("term-b", b.0)], Some("term-b")));
    session.see("the terminals overlapping, term-b on top", |screen| {
        screen.shows("term-a", RED, a.1)?;
        screen.shows("term-b", BLUE, b.1)?;
        screen.has("term-b", BLUE, 700, 500)
    });

    controller.set_layout(&layout(&[("term-b", b.0), ("term-a", a.0)], Some("term-b")));
    session.see("the same places with term-a on top", |screen| {
        screen.shows("term-a", RED, a.1)?;
        screen.shows("term-b", BLUE, b.1)?;
        screen.has("term-a", RED, 700, 500)
    });

    controller.set_layout(&layout(
        &[("term-b", b.0), ("term-a", Place::Fullscreen)],
        Some("term-a"),
    ));
    session.see("term-a fullscreen over term-b", |screen| {
        screen.shows("term-a", RED, WHOLE)?;
        screen.lacks("term-b", BLUE)
    });

    controller.set_layout(&layout(&[("term-a", left())], Some("term-a")));
    session.see("term-a alone once the layout drops term-b", |screen| {
        screen.shows("term-a", RED, LEFT)?;
        screen.lacks("term-b", BLUE)
    });

    controller.set_layout(&layout(
        &[("term-a", left()), ("term-b", right())],
        Some("term-a"),
    ));
    session.see("term-b back when the layout names it again", |screen| {
        screen.shows("term-a", RED, LEFT)?;
        screen.shows("term-b", BLUE, RIGHT)
    });

    session.close_program(1);
    assert_eq!(controller.event(), closed(2, "term-b"));
    session.see("term-b gone with its program", |screen| {
        screen.shows("term-a", RED, LEFT)?;
        screen.lacks("term-b", BLUE)
    });
    assert!(session.compositor_running());
}

#[test]
fn typing_reaches_the_focused_window_and_follows_the_focus() {
    if !enabled("typing_reaches_the_focused_window_and_follows_the_focus") {
        return;
    }
    let mut session = Session::start("typing");
    let mut controller = two_terminals(&mut session);

    controller.set_layout(&layout(
        &[("term-a", left()), ("term-b", right())],
        Some("term-a"),
    ));
    session.see("the terminals side by side", |screen| {
        screen.shows("term-a", RED, LEFT)?;
        screen.shows("term-b", BLUE, RIGHT)
    });

    // The pointer rests on the other terminal: the keyboard goes by the layout, not by it.
    session.xdotool(&["mousemove", "960", "400"]);
    session.type_line("one");
    eventually("the first line reaches term-a", || {
        match typed_into(&session, "term-a").as_str() {
            "one\n" => Ok(()),
            other => Err(format!("term-a has {other:?}")),
        }
    });
    assert_eq!(typed_into(&session, "term-b"), "");

    // The windows change sides with the focus. A window is given the keyboard in the same
    // step that tells it its new place, so once the places show the keyboard has moved.
    controller.set_layout(&layout(
        &[("term-a", right()), ("term-b", left())],
        Some("term-b"),
    ));
    session.see("the terminals with their sides exchanged", |screen| {
        screen.shows("term-a", RED, RIGHT)?;
        screen.shows("term-b", BLUE, LEFT)
    });

    session.type_line("two");
    eventually("the second line reaches term-b", || {
        match typed_into(&session, "term-b").as_str() {
            "two\n" => Ok(()),
            other => Err(format!("term-b has {other:?}")),
        }
    });
    assert_eq!(typed_into(&session, "term-a"), "one\n");
}

#[test]
fn a_second_controller_is_refused_and_the_first_stays() {
    if !enabled("a_second_controller_is_refused_and_the_first_stays") {
        return;
    }
    let mut session = Session::start("second-controller");
    let mut controller = session.controller();
    assert_eq!(controller.event(), hello());

    // Whether the refusal or this request comes first is a race, and it must not matter.
    let mut second = RawController::connect(&session.control_socket());
    let _ = second.offer(&set_layout(&layout(&[("term-b", Place::Fullscreen)], None)));
    assert_eq!(
        second.line().as_deref(),
        Some(r#"{"type":"error","message":"a controller is already connected"}"#)
    );
    assert_eq!(second.line(), None, "the refused connection is closed");

    // The first controller is still told of windows and still obeyed, and what the refused
    // one asked for did not happen.
    session.terminal("term-a", RED, None);
    assert_eq!(controller.event(), opened(1, "term-a"));
    session.terminal("term-b", BLUE, None);
    assert_eq!(controller.event(), opened(2, "term-b"));
    controller.set_layout(&layout(&[("term-a", Place::Fullscreen)], Some("term-a")));
    session.see("the first controller's layout", |screen| {
        screen.shows("term-a", RED, WHOLE)?;
        screen.lacks("term-b", BLUE)
    });

    // Once the controller has gone its place is free.
    drop(controller);
    let mut third = eventually("a controller is accepted after the first left", || {
        let mut raw = RawController::connect(&session.control_socket());
        match raw.line() {
            Some(line) if line.starts_with(r#"{"type":"hello","protocol":1,"#) => Ok(raw),
            other => Err(format!("it was told {other:?}")),
        }
    });
    third.send(&set_layout(&layout(
        &[("term-b", Place::Fullscreen)],
        Some("term-b"),
    )));
    session.see("the next controller's layout", |screen| {
        screen.shows("term-b", BLUE, WHOLE)?;
        screen.lacks("term-a", RED)
    });
}

#[test]
fn a_second_compositor_on_the_same_socket_gives_up_and_the_controller_stays() {
    if !enabled("a_second_compositor_on_the_same_socket_gives_up_and_the_controller_stays") {
        return;
    }
    let mut session = Session::start("second-compositor");
    let mut controller = session.controller();
    assert_eq!(controller.event(), hello());

    let (status, said) = session.rival_compositor();
    assert!(!status.success(), "{status}");
    assert!(
        said.contains("failed to listen for the controller")
            && said.contains("has a compositor listening on it"),
        "the second compositor said: {said}"
    );

    // The first compositor never saw a connection from the second, so its controller is
    // still the one it reports to and obeys.
    session.terminal("term-a", RED, None);
    assert_eq!(controller.event(), opened(1, "term-a"));
    controller.set_layout(&layout(&[("term-a", Place::Fullscreen)], Some("term-a")));
    session.see("the controller's layout", |screen| {
        screen.shows("term-a", RED, WHOLE)
    });
    assert!(session.compositor_running());
}

#[test]
fn a_malformed_message_is_answered_and_the_compositor_carries_on() {
    if !enabled("a_malformed_message_is_answered_and_the_compositor_carries_on") {
        return;
    }
    let mut session = Session::start("malformed");
    let mut raw = RawController::connect(&session.control_socket());
    assert_eq!(
        raw.line().as_deref(),
        Some(r#"{"type":"hello","protocol":1,"windows":[]}"#)
    );

    session.terminal("term-a", RED, None);
    assert_eq!(
        raw.line().as_deref(),
        Some(r#"{"type":"window_opened","window":1,"app_id":"term-a"}"#)
    );

    let replies = [
        ("this is not json", "invalid message: expected ident"),
        (
            r#"{"type":"raise","id":"term-a"}"#,
            "invalid message: unknown variant `raise`",
        ),
        (
            r#"{"type":"set_layout","layout":{"surfaces":[],"focus":"nobody"}}"#,
            "invalid message: layout focus names `nobody`",
        ),
        (
            r#"{"type":"set_layout","layout":{"surfaces":[{"id":"a","content":{"kind":"client","app_id":""},"placement":{"kind":"fullscreen"}}],"focus":null}}"#,
            "invalid message: app id must not be empty",
        ),
    ];
    for (line, reply) in replies {
        raw.send(line);
        let answer = raw.line().expect("the connection stays open");
        let answer: Event = serde_json::from_str(&answer).unwrap();
        assert!(
            matches!(&answer, Event::Error { message } if message.starts_with(reply)),
            "{line} was answered with {answer:?}"
        );
    }

    raw.send(&set_layout(&layout(
        &[("term-a", Place::Fullscreen)],
        Some("term-a"),
    )));
    session.see("the layout sent after the malformed lines", |screen| {
        screen.shows("term-a", RED, WHOLE)
    });
    assert!(session.compositor_running());
}

#[test]
fn a_window_without_the_focus_is_denied_a_popup_grab() {
    if !enabled("a_window_without_the_focus_is_denied_a_popup_grab") {
        return;
    }
    let session = Session::start("grab-denied");
    let mut controller = session.controller();
    controller.set_layout(&layout(
        &[("terminal", left()), ("editor", right())],
        Some("terminal"),
    ));
    let (mut terminal, terminal_window) = window(&session, "terminal", (640, 800), RED);
    let (mut editor, editor_window) = window(&session, "editor", (640, 800), BLUE);
    has_keyboard(
        &mut terminal,
        &terminal_window.surface.id(),
        "the terminal has the keyboard",
    );

    let menu = editor.popup(
        &editor_window.xdg,
        &Placement {
            size: (200, 150),
            anchor: (100, 100, 10, 10),
        },
        Some(0),
    );
    let menu_id = menu.popup.id();
    editor.wait("the editor's menu is dismissed", |seen| {
        seen.popups
            .contains(&(menu_id.clone(), Popup::Done))
            .then_some(())
    });
    menu.close();
    editor.sync();

    session.xdotool(&["key", "a"]);
    terminal.wait("the key reaches the terminal", |seen| {
        seen.keys.contains(&Key::Release(KEY_A)).then_some(())
    });
    editor.sync();
    assert_eq!(
        terminal.seen.keyboard_on(),
        Some(&terminal_window.surface.id()),
        "{:?}",
        terminal.seen.keys
    );
    assert!(
        editor.seen.keys.is_empty(),
        "the editor was given the keyboard: {:?}",
        editor.seen.keys
    );
}

#[test]
fn a_layout_that_moves_the_focus_ends_a_popup_grab() {
    if !enabled("a_layout_that_moves_the_focus_ends_a_popup_grab") {
        return;
    }
    let session = Session::start("grab-ended");
    let mut controller = session.controller();
    controller.set_layout(&layout(
        &[("terminal", left()), ("editor", right())],
        Some("terminal"),
    ));
    let (mut terminal, terminal_window) = window(&session, "terminal", (640, 800), RED);
    let (mut editor, editor_window) = window(&session, "editor", (640, 800), BLUE);
    has_keyboard(
        &mut terminal,
        &terminal_window.surface.id(),
        "the terminal has the keyboard",
    );

    let serial = terminal.seen.serial;
    let menu = terminal.popup(
        &terminal_window.xdg,
        &Placement {
            size: (200, 150),
            anchor: (100, 100, 10, 10),
        },
        Some(serial),
    );
    terminal.fill(&menu.surface, 200, 150, GREEN);
    has_keyboard(
        &mut terminal,
        &menu.surface.id(),
        "the terminal's menu has the keyboard",
    );
    session.see("the menu on the terminal", |screen| {
        screen.shows("the menu", GREEN, rect(110, 110, 200, 150))
    });

    // The layout drops the terminal while its menu is open.
    controller.set_layout(&layout(&[("editor", Place::Fullscreen)], Some("editor")));
    let menu_id = menu.popup.id();
    terminal.wait("the menu is dismissed", |seen| {
        seen.popups
            .contains(&(menu_id.clone(), Popup::Done))
            .then_some(())
    });
    has_keyboard(
        &mut editor,
        &editor_window.surface.id(),
        "the editor has the keyboard",
    );
    assert_eq!(
        terminal.seen.keyboard_on(),
        None,
        "{:?}",
        terminal.seen.keys
    );

    // Neither a key nor the menu going away gives the hidden terminal the keyboard back.
    session.xdotool(&["key", "a"]);
    editor.wait("the first key reaches the editor", |seen| {
        seen.keys.contains(&Key::Release(KEY_A)).then_some(())
    });
    menu.close();
    terminal.sync();
    session.xdotool(&["key", "b"]);
    editor.wait("the second key reaches the editor", |seen| {
        seen.keys.contains(&Key::Release(KEY_B)).then_some(())
    });
    terminal.sync();
    assert!(
        !terminal
            .seen
            .keys
            .iter()
            .any(|key| matches!(key, Key::Press(_))),
        "{:?}",
        terminal.seen.keys
    );
    assert_eq!(
        terminal.seen.keyboard_on(),
        None,
        "{:?}",
        terminal.seen.keys
    );
    assert_eq!(editor.seen.keyboard_on(), Some(&editor_window.surface.id()));
}

#[test]
fn a_popup_that_closes_gives_the_keyboard_back_to_its_window() {
    if !enabled("a_popup_that_closes_gives_the_keyboard_back_to_its_window") {
        return;
    }
    let session = Session::start("grab-returned");
    let mut controller = session.controller();
    controller.set_layout(&layout(
        &[("terminal", Place::Fullscreen)],
        Some("terminal"),
    ));
    let (mut terminal, terminal_window) = window(&session, "terminal", (WIDTH, HEIGHT), RED);
    has_keyboard(
        &mut terminal,
        &terminal_window.surface.id(),
        "the terminal has the keyboard",
    );

    let serial = terminal.seen.serial;
    let menu = terminal.popup(
        &terminal_window.xdg,
        &Placement {
            size: (200, 150),
            anchor: (100, 100, 10, 10),
        },
        Some(serial),
    );
    terminal.fill(&menu.surface, 200, 150, GREEN);
    has_keyboard(
        &mut terminal,
        &menu.surface.id(),
        "the menu has the keyboard",
    );
    session.xdotool(&["key", "a"]);
    terminal.wait("a key reaches the menu", |seen| {
        seen.keys.contains(&Key::Release(KEY_A)).then_some(())
    });

    // No key or pointer event follows: the keyboard comes back because the menu is gone.
    menu.close();
    has_keyboard(
        &mut terminal,
        &terminal_window.surface.id(),
        "the terminal has the keyboard again",
    );
    session.xdotool(&["key", "b"]);
    terminal.wait("a key reaches the terminal", |seen| {
        seen.keys.contains(&Key::Release(KEY_B)).then_some(())
    });
}

#[test]
fn a_popup_stays_inside_the_rectangle_of_its_window() {
    if !enabled("a_popup_stays_inside_the_rectangle_of_its_window") {
        return;
    }
    let session = Session::start("popup-constrained");
    let mut controller = session.controller();
    controller.set_layout(&layout(
        &[("terminal", left()), ("editor", right())],
        Some("terminal"),
    ));
    let (mut terminal, terminal_window) = window(&session, "terminal", (640, 800), RED);
    let (_editor, _editor_window) = window(&session, "editor", (640, 800), BLUE);

    // Hung from a point near the window's right edge the menu would reach 180 pixels into
    // the editor, and from near the bottom 50 pixels off the screen.
    let menu = terminal.popup(
        &terminal_window.xdg,
        &Placement {
            size: (200, 150),
            anchor: (610, 690, 10, 10),
        },
        None,
    );
    let menu_id = menu.popup.id();
    let placed = terminal.wait("the menu is placed", |seen| {
        seen.popups
            .iter()
            .find(|(id, _)| *id == menu_id)
            .map(|(_, event)| event.clone())
    });
    assert_eq!(
        placed,
        Popup::Configure {
            x: 440,
            y: 650,
            w: 200,
            h: 150
        }
    );

    terminal.fill(&menu.surface, 200, 150, GREEN);
    session.see("the menu inside the terminal", |screen| {
        screen.shows("the menu", GREEN, rect(440, 650, 200, 150))?;
        screen.shows("the editor", BLUE, RIGHT)
    });
}

#[test]
fn keys_held_when_the_host_window_loses_the_keyboard_are_released() {
    if !enabled("keys_held_when_the_host_window_loses_the_keyboard_are_released") {
        return;
    }
    let session = Session::start("held-keys");
    let mut controller = session.controller();
    controller.set_layout(&layout(
        &[("terminal", Place::Fullscreen)],
        Some("terminal"),
    ));
    let (mut terminal, terminal_window) = window(&session, "terminal", (WIDTH, HEIGHT), RED);
    has_keyboard(
        &mut terminal,
        &terminal_window.surface.id(),
        "the terminal has the keyboard",
    );

    session.xdotool(&["keydown", "shift"]);
    session.xdotool(&["keydown", "a"]);
    terminal.wait("shift and a are down", |seen| {
        (seen.keys.contains(&Key::Press(KEY_A)) && seen.keys.contains(&Key::Modifiers(SHIFT)))
            .then_some(())
    });
    assert!(!terminal.seen.keys.contains(&Key::Release(KEY_A)));

    session.hide_host();
    terminal.wait("both are released for the client", |seen| {
        let held = seen.keys.iter().position(|key| *key == Key::Press(KEY_A))?;
        let after = &seen.keys[held..];
        (after.contains(&Key::Release(KEY_A)) && after.contains(&Key::Modifiers(0))).then_some(())
    });

    // The real releases come to nothing, and the keyboard works as before afterwards.
    session.xdotool(&["keyup", "a"]);
    session.xdotool(&["keyup", "shift"]);
    session.show_host();
    session.xdotool(&["key", "b"]);
    terminal.wait("a later key arrives", |seen| {
        seen.keys.contains(&Key::Release(KEY_B)).then_some(())
    });
    let count = |wanted: Key| {
        terminal
            .seen
            .keys
            .iter()
            .filter(|key| **key == wanted)
            .count()
    };
    assert_eq!(count(Key::Press(KEY_A)), 1, "{:?}", terminal.seen.keys);
    assert_eq!(count(Key::Release(KEY_A)), 1, "{:?}", terminal.seen.keys);
    assert_eq!(
        terminal.seen.keys.iter().rev().find_map(|key| match key {
            Key::Modifiers(held) => Some(*held),
            _ => None,
        }),
        Some(0),
        "{:?}",
        terminal.seen.keys
    );
}

#[test]
fn the_output_has_one_mode_after_the_host_window_was_resized() {
    if !enabled("the_output_has_one_mode_after_the_host_window_was_resized") {
        return;
    }
    let session = Session::start("output-modes");
    let mut controller = session.controller();
    controller.set_layout(&layout(
        &[("terminal", Place::Fullscreen)],
        Some("terminal"),
    ));
    let (mut terminal, terminal_window) = window(&session, "terminal", (WIDTH, HEIGHT), RED);

    for size in [(1000, 600), (1280, 800), (900, 500)] {
        session.resize_host(size.0, size.1);
        terminal.show(&terminal_window, size, RED);
    }
    session.see("the terminal at the last size", |screen| {
        screen.shows("terminal", RED, rect(0, 0, 900, 500))
    });

    let mut newcomer = session.client();
    assert_eq!(
        newcomer.output_modes(),
        [Mode {
            w: 900,
            h: 500,
            current: true,
            preferred: true
        }]
    );
}

#[test]
fn a_window_that_unmaps_is_hidden_and_configured_afresh() {
    if !enabled("a_window_that_unmaps_is_hidden_and_configured_afresh") {
        return;
    }
    let session = Session::start("unmap");
    let mut controller = session.controller();
    controller.set_layout(&layout(
        &[("terminal", Place::Fullscreen)],
        Some("terminal"),
    ));
    let (mut terminal, terminal_window) = window(&session, "terminal", (WIDTH, HEIGHT), RED);
    has_keyboard(
        &mut terminal,
        &terminal_window.surface.id(),
        "the terminal has the keyboard",
    );
    session.see("the terminal", |screen| {
        screen.shows("terminal", RED, WHOLE)
    });

    terminal_window.surface.attach(None, 0, 0);
    terminal_window.surface.commit();
    terminal.wait("the keyboard leaves the unmapped window", |seen| {
        seen.keyboard_on().is_none().then_some(())
    });
    session.see("nothing of the unmapped window", |screen| {
        screen.lacks("terminal", RED)
    });

    // Its next commit is a first commit again, and is owed a configure.
    let surface = terminal_window.xdg.id();
    let before = terminal.configures(&surface);
    terminal_window.surface.commit();
    terminal.wait("the window is configured again", |seen| {
        (seen.configured.iter().filter(|id| **id == surface).count() > before).then_some(())
    });
    terminal.show(&terminal_window, (WIDTH, HEIGHT), BLUE);
    session.see("the window mapped again", |screen| {
        screen.shows("terminal", BLUE, WHOLE)
    });
    has_keyboard(
        &mut terminal,
        &terminal_window.surface.id(),
        "the terminal has the keyboard again",
    );
}

#[test]
fn a_decoration_made_anew_is_told_the_mode() {
    if !enabled("a_decoration_made_anew_is_told_the_mode") {
        return;
    }
    let session = Session::start("decoration");
    let mut controller = session.controller();
    controller.set_layout(&layout(
        &[("terminal", Place::Fullscreen)],
        Some("terminal"),
    ));

    let mut terminal = session.client();
    let (terminal_window, decoration) = terminal.decorated_window("terminal");
    terminal.show(&terminal_window, (WIDTH, HEIGHT), RED);
    assert_eq!(
        terminal.seen.decorations,
        [true],
        "the compositor says once that it sees to the decorations"
    );

    decoration.destroy();
    let _again = terminal.decorate(&terminal_window);
    terminal.wait("the new decoration is told the mode", |seen| {
        (seen.decorations == [true, true]).then_some(())
    });
}

#[test]
fn the_pointer_keeps_one_clock_when_a_window_moves_under_it() {
    if !enabled("the_pointer_keeps_one_clock_when_a_window_moves_under_it") {
        return;
    }
    let session = Session::start("pointer-clock");
    let mut controller = session.controller();
    controller.set_layout(&layout(
        &[("terminal", Place::Fullscreen)],
        Some("terminal"),
    ));
    let (mut terminal, _terminal_window) = window(&session, "terminal", (WIDTH, HEIGHT), RED);
    session.see("the terminal", |screen| {
        screen.shows("terminal", RED, WHOLE)
    });

    // The pointer is moved until the window has been told of a motion at the place it is left.
    let mut at = (600, 380);
    let real = eventually("the pointer moves over the window", || {
        at = if at == (600, 380) {
            (640, 400)
        } else {
            (600, 380)
        };
        session.xdotool(&["mousemove", &at.0.to_string(), &at.1.to_string()]);
        terminal.sync();
        match terminal.seen.motions.last() {
            Some((time, x, y)) if (*x, *y) == at => Ok(*time),
            other => Err(format!("the last motion seen is {other:?}")),
        }
    });

    // The window moves and the pointer does not, which the compositor reports as a motion
    // to where the pointer now is on the window.
    controller.set_layout(&layout(
        &[("terminal", region(0.25, 0.25, 0.5, 0.5))],
        Some("terminal"),
    ));
    let on_window = (at.0 - 320, at.1 - 200);
    let made_up = terminal.wait("the move is reported as a motion", |seen| {
        seen.motions
            .iter()
            .find(|(_, x, y)| (*x, *y) == on_window)
            .map(|(time, ..)| *time)
    });
    let later = made_up.wrapping_sub(real);
    assert!(
        later < 60_000,
        "the motion at {real} ms was followed by one at {made_up} ms"
    );
}

#[test]
fn the_compositor_stops_when_its_host_goes_away() {
    if !enabled("the_compositor_stops_when_its_host_goes_away") {
        return;
    }
    let mut session = Session::start("host-gone");
    let controller = session.controller();
    assert_eq!(controller.event(), hello());

    session.end_host();
    let status = session.compositor_exit();
    assert!(!status.success(), "{status}");
}
