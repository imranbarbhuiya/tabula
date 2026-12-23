//! Plays a scripted scene through the shell, over and over, so the page can be checked by eye.
//!
//! ```sh
//! cargo run -p tabula-shell --example demo
//! cargo run -p tabula-shell --example demo -- 127.0.0.1:4010
//! cargo run -p tabula-shell --example demo -- --step
//! ```
//!
//! Open the printed URL in a browser. The address defaults to a free port on the loopback
//! interface. Lines typed into the page are printed here and echoed back as a caption, and what
//! is clicked on is printed too, as `pointed: <kind> "<label>" on <surface>`.
//!
//! With `--step` the demo names each step before taking it, as `next: <step> at revision <n>`,
//! and takes it once a line arrives on standard input. A script that checks the page holds the
//! scene still that way for as long as it needs to look, and knows which revision the page
//! must have reached. The demo ends when its input does.

use std::error::Error;
use std::net::SocketAddr;
use std::time::Duration;

use tabula_scene::{
    AppId, Content, Op, Patch, PatchError, Placement, Region, Scene, Surface, SurfaceId,
};
use tabula_shell::{Caption, PersonInput, Shell, ShellConfig, ShellHandle, Speaker};
use tokio::sync::mpsc;
use tokio::time::sleep;

/// The guide as far as it is written before the writer stops to think.
const GUIDE_OPENING: &str = r#"<!doctype html>
<html lang="en">
<head>
<title>A pot of tea</title>
<style>
  body { margin: 0; padding: 6vh 7vw; background: #101418; color: #e9edf1; font: 400 1.9vw/1.45 system-ui, sans-serif; }
  main { max-width: 52vw; }
  h1 { margin: 0; font-size: 2.4em; line-height: 1.2; letter-spacing: -0.02em; }
  #status { margin: 0.3em 0 1.4em; color: #6ee7b7; font-size: 0.75em; }
  .lede { color: #9fb0c0; }
  ol { padding-left: 1.2em; }
  li { margin: 0.45em 0; }
  li::marker { color: #6ee7b7; font-weight: 700; }
</style>
</head>
<body>
<main>
<h1>A pot of tea</h1>
<p id="status">Still writing&hellip;</p>
<script>
  const finished = [];
  const note = (what) => {
    finished.push(what);
    document.body.dataset.finished = finished.join(", ");
    document.getElementById("status").textContent = `Complete: ${finished.join(", ")}.`;
  };
  document.addEventListener("DOMContentLoaded", () => note("DOMContentLoaded"));
  addEventListener("load", () => note("load"));
</script>
<p class="lede">Five unhurried minutes, start to finish. This page is being written while you read it.</p>
<ol>
  <li>Boil fresh water.</li>
  <li>Warm the pot, then pour that water away.</li>
"#;

const GUIDE_REST: &str = r#"  <li>Add a teaspoon of leaves for each cup, and one for the pot.</li>
  <li>Pour the water over the leaves and put the lid on.</li>
  <li>Wait five minutes, then pour through a strainer.</li>
</ol>
</main>
<script type="module">
  note("module script");
</script>
</body>
</html>
"#;

const TIMER: &str = r#"<!doctype html>
<html lang="en">
<head>
<title>Timer</title>
<style>
  body { margin: 0; height: 100vh; display: grid; place-content: center; gap: 1.5vh; text-align: center; background: #1d1233; color: #f5f0ff; font-family: system-ui, sans-serif; }
  #clock { font-size: 26vh; font-weight: 700; font-variant-numeric: tabular-nums; line-height: 1; }
  #probe { font-size: 5.5vh; color: #b9a6e8; }
</style>
</head>
<body>
<div id="clock">05:00</div>
<div id="probe">checking isolation&hellip;</div>
<script>
  addEventListener("load", () => {
    document.body.dataset.loaded = String(Math.round(performance.now()));
  });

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

  const probe = document.getElementById("probe");
  const outcome = { page: "pending", socket: "pending" };
  const report = () => {
    Object.assign(document.body.dataset, outcome);
    probe.textContent = `shell page: ${outcome.page} · socket: ${outcome.socket}`;
  };
  try {
    outcome.page = parent.document.title === undefined ? "blocked" : "reached";
  } catch {
    outcome.page = "blocked";
  }
  try {
    const socket = new WebSocket(`ws://${location.host}/ws`);
    socket.onopen = () => { outcome.socket = "reached"; report(); };
    socket.onerror = () => { outcome.socket = "blocked"; report(); };
  } catch {
    outcome.socket = "blocked";
  }
  report();
</script>
</body>
</html>
"#;

const SUMMARY: &str = r#"<!doctype html>
<html lang="en">
<head>
<title>Tea, in short</title>
<style>
  body { margin: 0; padding: 9vh 8vw; background: #14110c; color: #f3ead9; font: 400 2.1vw/1.5 system-ui, sans-serif; }
  h1 { margin: 0 0 0.4em; font-size: 2.4em; color: #f6c177; }
  p { max-width: 24em; }
  #loaded { color: #9c8f78; font-size: 0.8em; }
</style>
</head>
<body>
<h1>In short</h1>
<p>Boiling water, warm pot, five minutes, no stirring.</p>
<p id="loaded">waiting for the page to finish loading&hellip;</p>
<script>
  addEventListener("DOMContentLoaded", () => {
    document.body.dataset.loaded = String(Math.round(performance.now()));
    document.getElementById("loaded").textContent = "This page has finished loading.";
  });
</script>
"#;

const AFTERTHOUGHT: &str = "<p id=\"afterthought\">Added later: a biscuit does no harm.</p>";

const STREAM_CHUNK_CHARS: usize = 8;
const STREAM_INTERVAL: Duration = Duration::from_millis(35);

/// The runtime's part in miniature: it owns the scene and tells the shell about every patch.
struct Runtime {
    scene: Scene,
    shell: ShellHandle,
    cycle: u32,
    /// With `--step`, yields once for every line on standard input.
    go: Option<mpsc::UnboundedReceiver<()>>,
}

impl Runtime {
    /// Says which step of the scene is played next, and with `--step` first waits to be told
    /// to play it.
    async fn step(&mut self, name: &str) -> Result<(), Box<dyn Error>> {
        if let Some(go) = &mut self.go {
            println!("next: {name} at revision {}", self.scene.revision());
            go.recv().await.ok_or("standard input ended")?;
        }
        self.note(name);
        Ok(())
    }

    fn note(&self, what: &str) {
        println!("cycle {}: {what}", self.cycle);
    }

    fn apply(&mut self, ops: Vec<Op>) -> Result<(), PatchError> {
        let patch = Patch {
            base: self.scene.revision(),
            ops,
        };
        self.scene.apply(&patch)?;
        self.shell.applied(&patch.ops, &self.scene);
        Ok(())
    }

    async fn say(&self, speaker: Speaker, sentence: &str) {
        let mut spoken = String::new();
        for word in sentence.split_inclusive(' ') {
            spoken.push_str(word);
            self.shell.caption(Caption {
                speaker,
                text: spoken.clone(),
                is_final: spoken.len() == sentence.len(),
            });
            sleep(Duration::from_millis(140)).await;
        }
    }

    /// Writes `html` to a streaming document a few characters at a time.
    async fn stream(&mut self, id: &SurfaceId, html: &str) -> Result<(), PatchError> {
        let chars: Vec<char> = html.chars().collect();
        for chunk in chars.chunks(STREAM_CHUNK_CHARS) {
            self.apply(vec![Op::AppendHtml {
                id: id.clone(),
                chunk: chunk.iter().collect(),
            }])?;
            sleep(STREAM_INTERVAL).await;
        }
        Ok(())
    }
}

fn lines_of_standard_input() -> mpsc::UnboundedReceiver<()> {
    let (arrived, lines) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines() {
            if line.is_err() || arrived.send(()).is_err() {
                break;
            }
        }
    });
    lines
}

/// A document given whole.
fn web(html: &str) -> Content {
    Content::Web {
        html: html.to_owned(),
        streaming: false,
    }
}

/// The start of a document that is written piece by piece and then finished.
fn streaming(html: &str) -> Content {
    Content::Web {
        html: html.to_owned(),
        streaming: true,
    }
}

fn region(x: f64, y: f64, w: f64, h: f64) -> Result<Placement, Box<dyn Error>> {
    Ok(Placement::Region(Region::new(x, y, w, h)?))
}

async fn pause(millis: u64) {
    sleep(Duration::from_millis(millis)).await;
}

async fn play(runtime: &mut Runtime) -> Result<(), Box<dyn Error>> {
    let guide = SurfaceId::new("guide")?;
    let timer = SurfaceId::new("timer")?;
    let terminal = SurfaceId::new("terminal")?;

    runtime.step("clearing").await?;
    let leftovers: Vec<Op> = runtime
        .scene
        .surfaces()
        .iter()
        .map(|surface| Op::Close {
            id: surface.id.clone(),
        })
        .collect();
    if !leftovers.is_empty() {
        runtime.apply(leftovers)?;
    }
    pause(1500).await;

    runtime
        .say(Speaker::User, "How do I make a proper pot of tea?")
        .await;
    runtime
        .say(
            Speaker::Model,
            "Here is a short guide. I am writing it now.",
        )
        .await;

    runtime.step("streaming the guide").await?;
    runtime.apply(vec![Op::Open {
        surface: Surface {
            id: guide.clone(),
            title: "Guide".to_owned(),
            content: streaming(""),
            placement: Placement::Fullscreen,
        },
    }])?;
    runtime.stream(&guide, GUIDE_OPENING).await?;
    runtime.step("pausing mid-document").await?;
    pause(3000).await;
    runtime.step("continuing the guide").await?;
    runtime.stream(&guide, GUIDE_REST).await?;
    runtime.step("guide streamed").await?;
    pause(2500).await;
    runtime.step("finishing the guide").await?;
    runtime.apply(vec![Op::FinishHtml { id: guide.clone() }])?;
    pause(2500).await;

    runtime
        .say(Speaker::Model, "And a timer for the steeping.")
        .await;
    runtime.step("opening the timer").await?;
    runtime.apply(vec![Op::Open {
        surface: Surface {
            id: timer.clone(),
            title: "Timer".to_owned(),
            content: web(TIMER),
            placement: region(0.62, 0.08, 0.34, 0.4)?,
        },
    }])?;
    pause(6000).await;

    runtime.step("moving the timer").await?;
    for (x, y, w, h) in [
        (0.64, 0.2, 0.32, 0.4),
        (0.66, 0.32, 0.3, 0.39),
        (0.68, 0.42, 0.28, 0.38),
        (0.7, 0.5, 0.26, 0.38),
    ] {
        runtime.apply(vec![Op::Place {
            id: timer.clone(),
            placement: region(x, y, w, h)?,
        }])?;
        pause(350).await;
    }
    runtime.step("timer moved").await?;
    pause(2500).await;

    runtime.step("raising the guide").await?;
    runtime.apply(vec![Op::Raise { id: guide.clone() }])?;
    pause(2500).await;
    runtime.step("raising the timer").await?;
    runtime.apply(vec![Op::Raise { id: timer.clone() }])?;
    pause(2000).await;

    runtime.step("retitling and focusing the timer").await?;
    runtime.apply(vec![
        Op::SetTitle {
            id: timer.clone(),
            title: "Tea timer".to_owned(),
        },
        Op::Focus {
            id: Some(timer.clone()),
        },
    ])?;
    pause(2000).await;

    runtime.step("opening a client surface").await?;
    runtime.apply(vec![
        Op::Focus { id: None },
        Op::Open {
            surface: Surface {
                id: terminal.clone(),
                title: "Terminal".to_owned(),
                content: Content::Client {
                    app_id: AppId::new("org.example.Terminal")?,
                },
                placement: region(0.5, 0.5, 0.5, 0.5)?,
            },
        },
    ])?;
    pause(2000).await;

    runtime
        .say(Speaker::Model, "Let me shorten that guide.")
        .await;
    runtime.step("replacing the guide").await?;
    runtime.apply(vec![Op::SetContent {
        id: guide.clone(),
        content: web(SUMMARY),
    }])?;
    pause(3000).await;

    runtime.step("appending to the finished guide").await?;
    let afterthought = Op::AppendHtml {
        id: guide.clone(),
        chunk: AFTERTHOUGHT.to_owned(),
    };
    match runtime.apply(vec![afterthought.clone()]) {
        Err(refusal) => runtime.note(&format!("refused: {refusal}")),
        Ok(()) => return Err("a complete document took more html".into()),
    }
    pause(2500).await;

    runtime.say(Speaker::Model, "One more thing.").await;
    runtime.step("writing the guide again as a stream").await?;
    runtime.apply(vec![Op::SetContent {
        id: guide.clone(),
        content: streaming(SUMMARY),
    }])?;
    pause(3000).await;
    runtime.step("adding the afterthought").await?;
    runtime.apply(vec![afterthought])?;
    pause(2500).await;
    runtime.step("finishing the guide again").await?;
    runtime.apply(vec![Op::FinishHtml { id: guide.clone() }])?;
    pause(2500).await;

    runtime.step("closing the client surface").await?;
    runtime.apply(vec![Op::Close { id: terminal }])?;
    runtime.say(Speaker::Model, "Enjoy your tea.").await;
    runtime.step("holding").await?;
    pause(15_000).await;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut addr = SocketAddr::from(([127, 0, 0, 1], 0));
    let mut go = None;
    for argument in std::env::args().skip(1) {
        if argument == "--step" {
            go = Some(lines_of_standard_input());
        } else {
            addr = argument.parse()?;
        }
    }
    let mut shell = Shell::bind(addr, ShellConfig { text_mode: true }).await?;
    println!("shell: {}", shell.url());

    let mut inputs = shell.input.take().ok_or("text mode is on")?;
    let echo = shell.handle.clone();
    tokio::spawn(async move {
        while let Some(input) = inputs.recv().await {
            match input {
                PersonInput::Line(line) => {
                    println!("text: {line}");
                    echo.caption(Caption {
                        speaker: Speaker::User,
                        text: line,
                        is_final: true,
                    });
                }
                PersonInput::Pointing(pointing) => {
                    match pointing.found.first().filter(|found| found.hit) {
                        Some(found) => println!(
                            "pointed: {} {:?} on {}",
                            found.element.kind, found.element.label, found.surface
                        ),
                        None => println!("pointed: nothing"),
                    }
                }
            }
        }
    });

    let mut runtime = Runtime {
        scene: Scene::default(),
        shell: shell.handle.clone(),
        cycle: 0,
        go,
    };
    loop {
        runtime.cycle += 1;
        play(&mut runtime).await?;
    }
}
