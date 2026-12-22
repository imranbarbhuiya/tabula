// How the checks look at the shell page: what runs inside every document to record what
// happens there, how the page's state is read back, and how the server's side of the socket is
// played when a check needs a scene of its own.
import { PATIENCE_MS, VIEWPORT } from "./harness.mjs";

/**
 * Runs in every document of a context before anything of its own does.
 *
 * Every realm gets a mark, so a check can tell whether a document is still the one it saw. The
 * shell page records what its socket receives, when it reaches each revision and which frames
 * each surface holds, with the time, and a surface's document records how it grows. Recording
 * inside the page means a check can ask afterwards what happened and when, without having to
 * be looking at the right moment.
 *
 * A page whose socket is played by the check records no messages: routing the socket puts
 * another WebSocket in this one's place.
 */
function instrument() {
  window.__realm = `${Date.now()}-${Math.random()}`;

  if (window !== top) {
    window.__timeline = [];
    let last = "";
    // The timeline is of the document that is written into the frame, not of the page the
    // frame loads first, so it starts over when the document is opened for writing.
    const open = Document.prototype.open;
    Document.prototype.open = function (...parameters) {
      window.__timeline = [];
      last = "";
      return open.apply(this, parameters);
    };
    const sample = () => {
      const entry = {
        length: document.body ? document.body.innerText.length : 0,
        state: document.readyState,
        finished: document.body?.dataset.finished ?? null,
      };
      const key = JSON.stringify(entry);
      if (key !== last) {
        last = key;
        window.__timeline.push({ at: Date.now(), ...entry });
      }
      requestAnimationFrame(sample);
    };
    sample();
    return;
  }

  window.__sockets = [];
  window.__messages = [];
  const Native = WebSocket;
  window.WebSocket = class extends Native {
    constructor(...args) {
      super(...args);
      window.__sockets.push(this);
      // Registered before the page's own listener, so the time is before the page acted.
      this.addEventListener("message", (event) => {
        window.__messages.push({ at: Date.now(), message: JSON.parse(event.data) });
      });
    }
  };

  const serials = new WeakMap();
  let issued = 0;
  window.__serial = (element) => {
    if (!serials.has(element)) serials.set(element, (issued += 1));
    return serials.get(element);
  };
  window.__frames = [];
  let last = "";
  const record = () => {
    const surfaces = {};
    for (const box of document.querySelectorAll("#stage > .surface")) {
      surfaces[box.dataset.surface] = [...box.querySelectorAll("iframe")].map((frame) => ({
        serial: window.__serial(frame),
        unseen: frame.classList.contains("incoming") || frame.classList.contains("lost"),
      }));
    }
    const key = JSON.stringify(surfaces);
    if (key !== last) {
      last = key;
      window.__frames.push({ at: Date.now(), surfaces });
    }
  };
  window.__revisions = [];
  document.addEventListener("DOMContentLoaded", () => {
    const stage = document.getElementById("stage");
    if (!stage) return;
    new MutationObserver(record).observe(stage, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["class"],
    });
    // The page writes its revision here after every message it has dealt with.
    const state = document.documentElement;
    new MutationObserver(() => {
      window.__revisions.push({ at: Date.now(), revision: Number(state.dataset.revision) });
    }).observe(state, { attributes: true, attributeFilter: ["data-revision"] });
  });
}

/**
 * A context whose every document is instrumented, with its uncaught errors collected.
 *
 * @param {import("playwright").Browser} browser
 * @param {string[]} errors Receives a line for every uncaught error in any page of the context.
 */
export async function newContext(browser, errors) {
  const context = await browser.newContext({ viewport: VIEWPORT });
  context.setDefaultTimeout(PATIENCE_MS);
  await context.addInitScript(instrument);
  context.on("weberror", (webError) => errors.push(String(webError.error()?.stack ?? webError.error())));
  return context;
}

/** Opens the shell page and waits until its socket is connected. */
export async function openShell(context, url) {
  const page = await context.newPage();
  await page.goto(url);
  await connected(page);
  return page;
}

export function connected(page) {
  return page.waitForFunction(() => document.documentElement.dataset.connected === "true");
}

/** Waits until the page shows the scene at `revision` or a later one. */
export function settle(page, revision) {
  return page.waitForFunction(
    (wanted) => Number(document.documentElement.dataset.revision) >= wanted,
    revision,
  );
}

/**
 * Lets `count` animation frames pass in a page or frame. Everything that was already queued
 * for it when this was called has run by the time this returns.
 */
export function animationFrames(target, count = 3) {
  return target.evaluate(async (frames) => {
    for (let passed = 0; passed < frames; passed += 1) {
      await new Promise((resolved) => requestAnimationFrame(resolved));
    }
  }, count);
}

/** What the page shows, read from the DOM of the shell page. */
export function snapshot(page) {
  return page.evaluate(() => ({
    viewport: [innerWidth, innerHeight],
    stage: (({ width, height }) => [width, height])(document.querySelector("#stage").getBoundingClientRect()),
    revision: Number(document.documentElement.dataset.revision),
    connected: document.documentElement.dataset.connected,
    surfaces: [...document.querySelectorAll("#stage > .surface")]
      .map((box) => {
        const rect = box.getBoundingClientRect();
        const frames = [...box.querySelectorAll("iframe")];
        const shown = frames.find((frame) => !frame.matches(".incoming, .lost"));
        const inner = shown?.getBoundingClientRect();
        return {
          id: box.dataset.surface,
          z: Number(getComputedStyle(box).zIndex),
          rect: [rect.left, rect.top, rect.width, rect.height],
          frameRect: inner ? [inner.left, inner.top, inner.width, inner.height] : null,
          frames: frames.length,
          title: shown?.title,
          sandbox: shown?.getAttribute("sandbox"),
          serial: shown ? window.__serial(shown) : null,
        };
      })
      .sort((a, b) => a.z - b.z),
    captions: [...document.querySelectorAll("#captions .caption")].map((line) => ({
      speaker: line.dataset.speaker,
      text: line.textContent,
      final: line.dataset.final,
    })),
    active:
      document.activeElement?.id ||
      document.activeElement?.parentElement?.dataset.surface ||
      document.activeElement?.tagName,
    hasInput: document.getElementById("text-line") !== null,
  }));
}

/**
 * The frame a surface shows, with the serial number of its element, which stays the same for
 * as long as the element does.
 */
export async function shownFrame(page, id) {
  const handle = await page.waitForSelector(`[data-surface="${id}"] > iframe:not(.incoming, .lost)`, {
    state: "attached",
  });
  return {
    handle,
    frame: await handle.contentFrame(),
    serial: await handle.evaluate((element) => window.__serial(element)),
  };
}

/** The frame of a surface once it is the only one the surface holds. */
export async function onlyFrame(page, id) {
  await page.waitForFunction((surface) => {
    const frames = document.querySelectorAll(`[data-surface="${surface}"] > iframe`);
    return frames.length === 1 && !frames[0].matches(".incoming, .lost");
  }, id);
  return shownFrame(page, id);
}

/**
 * The frame a surface shows once that is no longer the element with `serial`: the frame that
 * took its place.
 */
export async function frameAfter(page, id, serial) {
  await page.waitForFunction(
    ([surface, old]) => {
      const frames = document.querySelectorAll(`[data-surface="${surface}"] > iframe`);
      return (
        frames.length === 1 && !frames[0].matches(".incoming, .lost") && window.__serial(frames[0]) !== old
      );
    },
    [id, serial],
  );
  return shownFrame(page, id);
}

/** The mark of the realm a frame's document runs in. */
export function realmOf(frame) {
  return frame.evaluate(() => window.__realm);
}

/** When the page first showed the scene at `revision` or a later one, on the page's clock. */
export function reachedAt(page, revision) {
  return page.evaluate((wanted) => window.__revisions.find((entry) => entry.revision >= wanted)?.at, revision);
}

/** Which frames a surface held over time, as the page recorded it. */
export function framesOver(page, id) {
  return page.evaluate(
    (surface) => window.__frames.map(({ at, surfaces }) => ({ at, frames: surfaces[surface] ?? [] })),
    id,
  );
}

/** The ops a page received that touch one surface, in order, each with its arrival time. */
export function opsFor(page, id) {
  return page.evaluate(
    (surface) =>
      window.__messages.flatMap(({ at, message }) =>
        message.type === "ops"
          ? message.ops
              .filter((op) => (op.surface?.id ?? op.id) === surface)
              .map((op) => ({ at, revision: message.revision, ...op }))
          : [],
      ),
    id,
  );
}

/** How a surface's document stands. */
export function documentState(frame) {
  return frame.evaluate(() => ({
    state: document.readyState,
    finished: document.body?.dataset.finished ?? null,
    items: document.querySelectorAll("li").length,
    html: document.documentElement.outerHTML,
  }));
}

export function near(a, b, tolerance = 1) {
  return Math.abs(a - b) <= tolerance;
}

/** The pixels a placement in fractions comes to on a stage of the given size. */
export function placed([x, y, w, h], [width, height]) {
  return [x * width, y * height, w * width, h * height];
}

export function sameRect(actual, expected) {
  return actual.every((value, index) => near(value, expected[index]));
}

export function rounded(rect) {
  return `[${rect.map((value) => Math.round(value * 10) / 10).join(", ")}]`;
}

/** A web surface as the scene describes it. */
export function web(id, html, { streaming = false, placement = { kind: "fullscreen" } } = {}) {
  const content = streaming ? { kind: "web", html, streaming: true } : { kind: "web", html };
  return { id, title: id, content, placement };
}

/**
 * A shell page whose socket ends in this script instead of the server, so that a check decides
 * what the page is told and when. The page and its frames still come from the real server.
 */
export class Scripted {
  /** The revision the page was last brought to. */
  revision = 0;
  #socket = null;

  /**
   * @param {import("playwright").BrowserContext} context
   * @param {string} url
   * @param {{textMode?: boolean, prepare?: (page: import("playwright").Page) => Promise<void>}} [options]
   */
  static async open(context, url, { textMode = false, prepare } = {}) {
    const scripted = new Scripted();
    const page = await context.newPage();
    await prepare?.(page);
    await page.routeWebSocket(/\/ws$/, (socket) => {
      scripted.#socket = socket;
      socket.send(JSON.stringify({ type: "hello", text_mode: textMode, max_message_bytes: 65536 }));
    });
    await page.goto(url);
    await connected(page);
    scripted.page = page;
    return scripted;
  }

  #say(message) {
    this.#socket.send(JSON.stringify(message));
  }

  /** Sends a whole scene and waits until the page shows it. */
  async scene(revision, surfaces, focus = null) {
    this.revision = revision;
    this.#say({ type: "scene", epoch: "scripted", scene: { revision, surfaces, focus } });
    await settle(this.page, revision);
  }

  /** Sends the ops of one patch and waits until the page has applied them. */
  async ops(...ops) {
    this.revision += 1;
    this.#say({ type: "ops", revision: this.revision, ops });
    await settle(this.page, this.revision);
  }
}
