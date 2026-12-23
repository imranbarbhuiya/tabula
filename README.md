# Tabula

An operating system where the agent is the entire interface. You talk to it
with your camera on, it answers in voice, and it draws whatever the moment
needs on the screen. There are no apps and no desktop: the screen starts
blank and the agent writes on it.

Tabula runs on a Linux kernel and owns everything above it: the compositor,
the session, the task and permission model, storage and the system image.

Status: early. In text mode the agent runtime ties the contracts and the shell page together: a typed request is answered in captions and written onto the screen, and a click on the screen stands in for pointing at something on it. It is tested with scripted models in CI and has been run by hand against real ones. Voice, the camera and the compositor connection are next, and nothing boots yet.

## Layout

| Crate | What it is |
| --- | --- |
| `tabula-scene` | The scene document that describes the screen, the patches the agent sends to change it, and the layout view a compositor needs |
| `tabula-live` | The contract for a full-duplex voice and video model session, with a scripted provider for tests and text mode |
| `tabula-model` | The contract for a streaming text model with tool calls, with a scripted model and a Claude adapter |
| `tabula-shell` | The full-screen page that renders the scene's web surfaces, and the server that feeds it |
| `tabula-agent` | The agent runtime: a text-mode live session on top of a text model, the tools the agent changes the screen with, the writer that streams each surface's document, and the `tabula` binary |
| `tabula-compositor` | The Wayland compositor, built on Smithay, which places program windows by the scene's layout. Linux only |

## Roadmap

Two tracks meet at the contracts above. The experience track runs on any
machine; the system track needs Linux.

Experience

1. [x] Agent runtime in text mode: typed lines in, scene patches and tool calls out, driven by scripted models.
2. [x] Scene renderer: a web surface that renders the scene and reports what is on screen, so pointing resolves to known elements.
3. Live voice and camera through a hosted full-duplex model, with recorded sessions for replay.
4. A local open model as a second provider.

System

5. Compositor renders the scene: web surfaces, compositor-drawn elements and existing Linux programs side by side.
6. System daemon: starts at boot, supervises services, reacts to devices, network, audio and power.
7. Task sandbox: every sub-agent and generated program runs with explicit grants.
8. Storage with snapshots, so any action can be undone.
9. Bootable image that starts straight into the agent, tested in a VM.
10. On-device perception and audio: presence, identity, pointing, echo cancellation.

## Requirements for the embedded web engine

A surface's document is written by a model and may run scripts, so the shell page shuts it in
as far as a page can: a sandboxed frame with an origin of its own and a policy that refuses
every load and connection it governs. Two things are out of a page's reach, and the web engine
Tabula embeds has to provide them:

- **WebRTC must be disabled.** A peer connection sends packets to whatever address it is told
  to use as a STUN or TURN server, and no policy a page can set stops it. The page removes the
  constructors from the realm a surface's document runs in, but a frame nested in that document
  gets a fresh realm with them back. With WebRTC on, a surface can reach the network.
- **Each surface frame must have a process of its own.** A document whose script never yields
  stalls everything that shares its process: the other surfaces, and the shell page with its
  captions and input if it shares one with them. In its own process it stalls only itself.

A browser used for development meets neither, so show it only documents you trust.

## Run it

Text mode needs a browser and a Claude API key, which is read from `ANTHROPIC_API_KEY` and
nowhere else:

```sh
ANTHROPIC_API_KEY=... cargo run -p tabula-agent
```

It prints a URL. Open it and type a request: the answer appears as captions, and whatever the
agent decides to show is written onto the screen while you watch. `--listen <address:port>`
chooses where the page is served (a free loopback port by default), and `--front-model <id>`
and `--writer-model <id>` choose the models that talk and that write. Ctrl-C stops it.

Click something on the screen and it is marked for a moment: that stands in for pointing at
it. Then type what you want of it, such as "make this bigger", within half a minute, and the
agent knows what you mean. A click by itself asks for nothing.

A request to the model that talks is retried for about a minute when it fails. If it still
fails, the page says so in a message that stays, takes the input away and keeps showing the
last screen until you stop the process, and the terminal says why. A page opened or reloaded
after that is told the same. The conversation is sent whole with every request and nothing shortens it
yet, so a very long session ends this way too, once it outgrows what the model takes.

Without a key, the same runtime plays a short canned exchange:

```sh
cargo run -p tabula-agent --example canned
```

## Development

```sh
cargo test --workspace
```

The shell page can be seen on any machine. The demo prints a URL to open in a
browser and plays a scripted scene:

```sh
cargo run -p tabula-shell --example demo
```

The compositor builds and runs on Linux and needs `libxkbcommon-dev`. It runs
nested inside an existing Wayland or X11 session and shows only the windows a
layout names:

```sh
cargo run -p tabula-compositor -- --layout crates/tabula-compositor/examples/foot.json -- foot
```

On other platforms the workspace still builds; the compositor binary exits
with a message.

## License

MIT
