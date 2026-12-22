//! A controller to drive the compositor by hand.
//!
//! ```sh
//! cargo run -p tabula-compositor --example controller -- "$XDG_RUNTIME_DIR/tabula-compositor-wayland-1.sock"
//! ```
//!
//! Each line read from standard input is a layout, sent to the compositor as `set_layout`.
//! Each event from the compositor is printed to standard output as one line of JSON.

use std::{
    env,
    io::{self, BufRead, Write},
    process::ExitCode,
    thread,
};

use tabula_compositor::control::{self, Request};
use tabula_scene::Layout;

fn main() -> ExitCode {
    let Some(path) = env::args_os().nth(1) else {
        eprintln!("usage: controller <control socket>");
        return ExitCode::from(2);
    };
    let (mut requests, events) = match control::connect(&path) {
        Ok(connection) => connection,
        Err(err) => {
            eprintln!("controller: failed to connect: {err}");
            return ExitCode::FAILURE;
        }
    };

    let printing = thread::spawn(move || {
        let mut out = io::stdout();
        for event in events {
            match event {
                Ok(event) => {
                    let line = serde_json::to_string(&event).expect("events serialise");
                    if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                        break;
                    }
                }
                Err(err) => {
                    eprintln!("controller: failed to read an event: {err}");
                    break;
                }
            }
        }
    });

    for line in io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let layout: Layout = match serde_json::from_str(&line) {
            Ok(layout) => layout,
            Err(err) => {
                eprintln!("controller: not a layout: {err}");
                continue;
            }
        };
        if let Err(err) = requests.send(&Request::SetLayout { layout }) {
            eprintln!("controller: failed to send: {err}");
            return ExitCode::FAILURE;
        }
    }

    // Standard input is done; keep printing events until the compositor hangs up.
    let _ = printing.join();
    ExitCode::SUCCESS
}
