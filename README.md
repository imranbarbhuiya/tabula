# Tabula

An operating system where the agent is the entire interface. You talk to it
with your camera on, it answers in voice, and it draws whatever the moment
needs on the screen. There are no apps and no desktop: the screen starts
blank and the agent writes on it.

Tabula runs on a Linux kernel and owns everything above it: the compositor,
the session, the task and permission model, storage and the system image.

Status: early. The contracts and a first compositor exist; nothing boots yet.

## Layout

| Crate | What it is |
| --- | --- |
| `tabula-scene` | The scene document that describes the screen, and the patches the agent sends to change it |
| `tabula-live` | The contract for a full-duplex voice and video model session, with a scripted provider for tests and text mode |
| `tabula-compositor` | The Wayland compositor, built on Smithay. Linux only |

## Roadmap

Two tracks meet at the contracts above. The experience track runs on any
machine; the system track needs Linux.

Experience

1. Agent runtime in text mode: typed lines in, scene patches and tool calls out, driven by the scripted provider.
2. Scene renderer: a web surface that renders the scene and reports what is on screen, so pointing resolves to known elements.
3. Live voice and camera through a hosted full-duplex model, with recorded sessions for replay.
4. A local open model as a second provider.

System

5. Compositor renders the scene: web surfaces, compositor-drawn elements and existing Linux programs side by side.
6. System daemon: starts at boot, supervises services, reacts to devices, network, audio and power.
7. Task sandbox: every sub-agent and generated program runs with explicit grants.
8. Storage with snapshots, so any action can be undone.
9. Bootable image that starts straight into the agent, tested in a VM.
10. On-device perception and audio: presence, identity, pointing, echo cancellation.

## Development

```sh
cargo test --workspace
```

The compositor builds and runs on Linux and needs `libxkbcommon-dev`. It runs
nested inside an existing Wayland or X11 session:

```sh
cargo run -p tabula-compositor -- -- foot
```

On other platforms the workspace still builds; the compositor binary exits
with a message.

## License

MIT
