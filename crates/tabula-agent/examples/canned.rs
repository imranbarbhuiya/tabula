//! Runs the agent runtime with canned models in both roles, so the whole path from a typed
//! line to a written screen can be seen, and checked in a browser, without an API key.
//!
//! ```sh
//! cargo run -p tabula-agent --example canned
//! cargo run -p tabula-agent --example canned -- 127.0.0.1:4010
//! ```
//!
//! Open the printed URL and type anything. The first line is answered with a tea guide that is
//! written onto the screen as you watch, the second with a timer beside it. The guide is moved
//! aside for the timer, which changes its shape, so it is written again to fit. The script
//! holds no more than that, so a third line fails the session: the page says so in a message
//! that stays, takes the input away and keeps showing the screen. Ctrl-C stops the example.
//! The address defaults to a free port on the loopback interface.

use std::error::Error;
use std::net::SocketAddr;
use std::time::Duration;

use serde_json::{Value, json};
use tabula_agent::{Runtime, TextProvider, Writer, serve, session_config};
use tabula_live::Provider;
use tabula_model::{
    Block, Model, ModelFuture, Request, ResponseStream, ScriptedModel, StopReason, StreamItem,
    ToolCall, Usage,
};
use tabula_shell::{Shell, ShellConfig};
use tokio::sync::mpsc;
use tokio::time::sleep;

/// How many characters the canned writer sends at a time, and how long it waits in between.
/// Together they make the guide take two to three seconds, long enough to watch it grow.
const PIECE_CHARS: usize = 16;
const PIECE_INTERVAL: Duration = Duration::from_millis(30);

const GUIDE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>A pot of tea</title>
<style>
  html, body { height: 100%; margin: 0; overflow: hidden; }
  body { box-sizing: border-box; padding: 6vmin 7vmin; background: #0d1014; color: #e9edf1; font: 400 3.4vmin/1.4 system-ui, sans-serif; }
  h1 { margin: 0 0 0.2em; font-size: 2.3em; line-height: 1.1; letter-spacing: -0.02em; }
  .lede { margin: 0 0 1em; color: #9fb0c0; }
  ol { margin: 0; padding-left: 1.3em; }
  li { margin: 0.4em 0; }
  li::marker { color: #6ee7b7; font-weight: 700; }
</style>
</head>
<body>
<h1>A pot of tea</h1>
<p class="lede">Five unhurried minutes, start to finish.</p>
<script>
  const finished = [];
  const note = (what) => {
    finished.push(what);
    document.body.dataset.finished = finished.join(", ");
  };
  document.addEventListener("DOMContentLoaded", () => note("DOMContentLoaded"));
  addEventListener("load", () => note("load"));
</script>
<ol>
  <li>Boil fresh water.</li>
  <li>Warm the pot, then pour that water away.</li>
  <li>Add a teaspoon of leaves for each cup, and one for the pot.</li>
  <li>Pour the water over the leaves and put the lid on.</li>
  <li>Wait five minutes, then pour through a strainer.</li>
</ol>
<script type="module">
  note("module script");
</script>
</body>
</html>"#;

const TIMER: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>Steeping timer</title>
<style>
  html, body { height: 100%; margin: 0; overflow: hidden; }
  body { display: grid; place-content: center; gap: 2vmin; text-align: center; background: #1d1233; color: #f5f0ff; font-family: system-ui, sans-serif; }
  #clock { font-size: 24vmin; font-weight: 700; font-variant-numeric: tabular-nums; line-height: 1; }
  #label { font-size: 5vmin; color: #b9a6e8; }
</style>
</head>
<body>
<div id="clock">05:00</div>
<div id="label">Steeping</div>
<script>
  addEventListener("load", () => { document.body.dataset.finished = "load"; });
  const clock = document.getElementById("clock");
  let remaining = 300;
  let ticks = 0;
  setInterval(() => {
    remaining = Math.max(0, remaining - 1);
    ticks += 1;
    const minutes = String(Math.floor(remaining / 60)).padStart(2, "0");
    const seconds = String(remaining % 60).padStart(2, "0");
    clock.textContent = `${minutes}:${seconds}`;
    document.body.dataset.ticks = String(ticks);
  }, 1000);
</script>
</body>
</html>"#;

/// The guide as it is written again for a surface that was made narrower: the same document
/// with its steps spread further down the column, and with a mark on its body for whoever
/// checks which of the two is on screen.
fn fitted_guide() -> String {
    GUIDE
        .replacen("<body>", "<body data-fitted=\"true\">", 1)
        .replacen("li { margin: 0.4em 0; }", "li { margin: 1.1em 0; }", 1)
}

/// A writer that knows two documents, and sends the one its request asks for a few characters
/// at a time.
struct CannedWriter;

impl Model for CannedWriter {
    fn stream(&self, request: Request) -> ModelFuture<'_> {
        let asked: Vec<&str> = request
            .messages
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                Block::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let asks_for_a_timer = asked.iter().any(|text| text.contains("timer"));
        // What each writer is told of its surface's place and shape, for whoever checks that
        // it is the shape of the page that is open.
        for line in asked.iter().flat_map(|text| text.lines()) {
            if let Some(place) = line.strip_prefix("Where it sits: ") {
                println!("writer: {place}");
            }
        }
        let amends = asked.iter().any(|text| text.contains("<current_document>"));
        // The guide first comes in a code fence, as a model's document sometimes does although
        // it was asked not to.
        let reply = if asks_for_a_timer {
            TIMER.to_owned()
        } else if amends {
            fitted_guide()
        } else {
            format!("```html\n{GUIDE}\n```\n")
        };

        let (sender, items) = mpsc::channel(8);
        tokio::spawn(async move {
            let characters: Vec<char> = reply.chars().collect();
            for piece in characters.chunks(PIECE_CHARS) {
                let delta = StreamItem::TextDelta(piece.iter().collect());
                if sender.send(Ok(delta)).await.is_err() {
                    return;
                }
                sleep(PIECE_INTERVAL).await;
            }
            let _ = sender.send(Ok(finish(StopReason::EndTurn))).await;
        });
        Box::pin(async move { Ok(ResponseStream { items }) })
    }
}

fn finish(stop_reason: StopReason) -> StreamItem {
    StreamItem::Finish {
        stop_reason,
        usage: Usage::default(),
    }
}

fn says(words: &str) -> Vec<StreamItem> {
    vec![
        StreamItem::TextDelta(words.to_owned()),
        finish(StopReason::EndTurn),
    ]
}

fn calls(words: &str, calls: Vec<(&str, Value)>) -> Vec<StreamItem> {
    let mut items = vec![StreamItem::TextDelta(words.to_owned())];
    for (index, (name, arguments)) in calls.into_iter().enumerate() {
        items.push(StreamItem::ToolCall(ToolCall {
            id: format!("{name}_{index}"),
            name: name.to_owned(),
            arguments,
        }));
    }
    items.push(finish(StopReason::ToolUse));
    items
}

/// What the front model says and does: one answer to each of two lines, each followed by a
/// word once its document is on screen. The guide is written a second time because the
/// arrangement gave it a new shape, and that ends without a word.
fn front() -> ScriptedModel {
    ScriptedModel::new([
        calls(
            "Putting up a tea guide.",
            vec![(
                "open_surface",
                json!({
                    "id": "guide",
                    "title": "Tea guide",
                    "brief": "Five numbered steps for making a pot of tea, with a one-line introduction.",
                    "placement": { "kind": "fullscreen" }
                }),
            )],
        ),
        says("It is being written now."),
        says("There it is."),
        calls(
            "Adding a timer beside it.",
            vec![
                (
                    "arrange",
                    json!({ "ops": [{
                        "op": "place",
                        "id": "guide",
                        "placement": { "kind": "region", "x": 0, "y": 0, "w": 0.6, "h": 1 }
                    }] }),
                ),
                (
                    "open_surface",
                    json!({
                        "id": "timer",
                        "title": "Steeping timer",
                        "brief": "A five minute countdown timer for steeping tea, counting down by itself.",
                        "placement": { "kind": "region", "x": 0.6, "y": 0, "w": 0.4, "h": 1 }
                    }),
                ),
            ],
        ),
        says("Five minutes, counting down."),
        // The timer is the shorter document, so it is the first of the two to be finished.
        says("The timer is running."),
        vec![finish(StopReason::EndTurn)],
    ])
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let addr = match std::env::args().nth(1) {
        Some(argument) => argument.parse()?,
        None => SocketAddr::from(([127, 0, 0, 1], 0)),
    };
    let mut shell = Shell::bind(addr, ShellConfig { text_mode: true }).await?;
    let lines = shell.lines.take().ok_or("text mode is on")?;
    let session = TextProvider::new(front()).connect(session_config()).await?;
    let runtime = Runtime::new(
        session,
        shell.handle.clone(),
        lines,
        Writer::new(CannedWriter),
    )
    .on_trouble(|trouble| eprintln!("canned: {trouble}"));
    println!("shell: {}", shell.url());

    serve(runtime, shell, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    Ok(())
}
