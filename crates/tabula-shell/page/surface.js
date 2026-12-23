/**
 * @typedef {{kind: "fullscreen"} | {kind: "region", x: number, y: number, w: number, h: number}} Placement
 */

/**
 * Something a document draws, with its box in shares of the stage.
 *
 * @typedef {{x: number, y: number, w: number, h: number}} Bounds
 * @typedef {{nth: number, of: number}} Alike Which one it is of those that read the same.
 * @typedef {{id: number, kind: string, label: string, color?: string, alike?: Alike, bounds: Bounds}} Drawn
 */

/**
 * What a document last said it draws, measured in a frame of this size, with every box in pixels
 * of it.
 *
 * @typedef {{id: number, kind: string, label: string, color?: string, alike?: Alike} & Bounds} Said
 * @typedef {{width: number, height: number, elements: Said[]}} Word
 */

/**
 * One document of a surface, in a frame of its own.
 *
 * @typedef {object} Frame
 * @property {HTMLIFrameElement} element
 * @property {MessagePort} port Carries html into the frame, and the document's word back.
 * @property {MessagePort} exit Carries nothing but that the document leaves the frame.
 * @property {string} html Everything written to the document so far.
 * @property {boolean} streaming Whether the document is still open, so it takes more html.
 * @property {number} loaded When the frame was created, on the clock of `performance.now()`.
 * @property {boolean} lost Whether the document has left the frame by navigating it.
 * @property {number} overdue The timer that shows the frame without its document's word, or 0.
 * @property {number} reloading The timer that loads the lost document again, or 0.
 * @property {Word | null} drawn What the document last said it draws.
 * @property {boolean} silenced Whether the document is no longer listened to.
 * @property {number} counted When `heard` and `reading` began to be counted.
 * @property {number} heard How many messages the document has sent since then.
 * @property {number} reading How long it has taken to read them, in milliseconds.
 */

/**
 * How long a replacement that has been given html may stay unseen. Its document says when it
 * has painted, but the document's scripts can keep that from being said.
 */
const REVEAL_TIMEOUT_MS = 3000;

/** The least time between two loads of a document that leaves its frame as soon as it is in it. */
const RELOAD_INTERVAL_MS = 1000;

/** The least time between two reports of what a document draws, unless one is asked for. */
const REPORT_INTERVAL_MS = 500;

/**
 * More messages than this in a second, or messages that take longer than this to read, and a
 * document is no longer listened to. One that leaves its messages to the frame's own script
 * sends a handful, which take a few milliseconds.
 */
const MOST_MESSAGES = 100;
const MOST_READING_MS = 100;

/** The most of a report that is passed on, whatever the document says. */
const MOST_ELEMENTS = 64;
const LONGEST_LABEL = 80;

/** The most things that can read the same, since no more of a document is looked through. */
const MOST_ALIKE = 3000;

const KINDS = new Set([
  "heading",
  "text",
  "list_item",
  "table_row",
  "table_cell",
  "image",
  "drawing",
  "shape",
  "card",
]);
const COLORS = new Set([
  "red",
  "orange",
  "yellow",
  "green",
  "teal",
  "blue",
  "purple",
  "pink",
  "brown",
  "black",
  "grey",
  "white",
]);

/** A web surface: a box on the stage that shows one model-written document. */
export class WebSurface {
  /** @type {Frame} */
  #live;
  /** @type {Frame} */
  #shown;
  #id;
  #title;
  /** Where the surface is, in shares of the stage. */
  #area = { x: 0, y: 0, w: 1, h: 1 };
  #report;
  /** What was last reported, or null when whatever the document draws is news. */
  #reported = null;
  #reportedAt = -Infinity;
  /** The timer of a report that waits for its time, or 0. */
  #reporting = 0;
  /** Whether what the document says next is reported at once. */
  #asked = false;

  /**
   * @param {HTMLElement} stage
   * @param {{id: string, title: string, html: string, streaming: boolean, placement: Placement}} surface
   * @param {(elements: Drawn[]) => boolean} report Passes on what the document draws, and
   *   says whether that could be done.
   */
  constructor(stage, { id, title, html, streaming, placement }, report) {
    this.#report = report;
    this.box = document.createElement("div");
    this.box.className = "surface";
    this.box.dataset.surface = id;
    this.#id = id;
    this.#title = title;
    this.place(placement);
    stage.append(this.box);

    this.#live = this.#shown = this.#load(html, streaming);
  }

  /** @param {Placement} placement */
  place(placement) {
    const { x, y, w, h } = placement.kind === "region" ? placement : { x: 0, y: 0, w: 1, h: 1 };
    const was = this.#area;
    // The server drops a report of a place the surface has left, so even one that reads just
    // like the last is news once the surface has been elsewhere.
    if (x !== was.x || y !== was.y || w !== was.w || h !== was.h) this.#reported = null;
    this.#area = { x, y, w, h };
    const { style } = this.box;
    style.left = `${x * 100}%`;
    style.top = `${y * 100}%`;
    style.width = `${w * 100}%`;
    style.height = `${h * 100}%`;
    // By then the stage has taken in the whole patch, which the report has to be of.
    queueMicrotask(() => this.#tell());
  }

  /**
   * Marks a part of the surface for a moment. The mark lies over the document, and goes with
   * the surface and when another document takes this one's place.
   *
   * @param {"user" | "model"} by Who is pointing, which decides how long it stays.
   * @param {Bounds} bounds In shares of the stage.
   */
  highlight(by, bounds) {
    const mark = document.createElement("div");
    mark.className = "highlight";
    mark.dataset.by = by;
    const { x, y, w, h } = this.#area;
    mark.style.left = `${((bounds.x - x) / w) * 100}%`;
    mark.style.top = `${((bounds.y - y) / h) * 100}%`;
    mark.style.width = `${(bounds.w / w) * 100}%`;
    mark.style.height = `${(bounds.h / h) * 100}%`;
    mark.addEventListener("animationend", ({ animationName }) => {
      if (animationName === "highlight-fades") mark.remove();
    });
    this.box.append(mark);
  }

  /**
   * Asks the document what it draws at this moment, which is then reported at once if it has
   * changed.
   */
  refresh() {
    this.#asked = true;
    this.#shown.port.postMessage(true);
  }

  /** Reports at once what waits for its time to be reported. */
  reportHeld() {
    if (this.#reporting !== 0) this.#tell(true);
  }

  /** Reports what the document draws although it may have been reported before. */
  reportAgain() {
    this.#reported = null;
    this.#asked = true;
    this.#tell();
  }

  /** @param {number} index The surface's position in the scene, back to front. */
  stack(index) {
    this.box.style.zIndex = String(index);
  }

  /** @param {string} title */
  retitle(title) {
    this.#title = title;
    this.#live.element.title = title;
    this.#shown.element.title = title;
  }

  /**
   * Continues the streaming document. The frame parses the chunk as part of the same stream, so
   * the document grows in place. Throws when the document is complete.
   *
   * @param {string} chunk
   */
  append(chunk) {
    const frame = this.#streaming();
    if (chunk === "") return;
    frame.html += chunk;
    frame.port.postMessage(chunk);
    this.#expectReport(frame);
  }

  /**
   * Completes the streaming document: the frame closes it, so its load events fire and its
   * module scripts run. Throws when the document is already complete.
   */
  finish() {
    const frame = this.#streaming();
    frame.streaming = false;
    frame.port.postMessage(null);
    this.#expectReport(frame);
  }

  /**
   * Starts a new document in a fresh frame, so nothing of the old document's scripts survives.
   * The old frame stays visible until the new one has something to show and has painted it.
   *
   * @param {string} html
   * @param {boolean} streaming Whether more of the document is to come.
   */
  replace(html, streaming) {
    if (this.#live !== this.#shown) discard(this.#live);
    // The server forgets what the surface draws when its document is replaced.
    this.#reported = null;
    this.#live = this.#load(html, streaming);
    this.#live.element.classList.add("incoming");
    if (this.#shown.lost) this.#reveal(this.#live);
    else this.#expectReport(this.#live);
  }

  /**
   * Brings the surface to the document of a whole scene with the least disturbance: a streaming
   * document that has only grown, or has been finished, carries on in its frame.
   *
   * @param {string} html
   * @param {boolean} streaming
   */
  sync(html, streaming) {
    const live = this.#live;
    if (html === live.html && streaming === live.streaming) return;
    if (!live.streaming || !html.startsWith(live.html)) {
      this.replace(html, streaming);
      return;
    }
    this.append(html.slice(live.html.length));
    if (!streaming) this.finish();
  }

  focus() {
    this.#shown.element.focus({ preventScroll: true });
  }

  remove() {
    clearTimeout(this.#reporting);
    discard(this.#live);
    discard(this.#shown);
    this.box.remove();
  }

  /** @returns {Frame} The frame of the document being written. */
  #streaming() {
    if (!this.#live.streaming) {
      throw new Error(`the document of surface ${this.#id} is complete and takes no more html`);
    }
    return this.#live;
  }

  /**
   * @param {string} html
   * @param {boolean} streaming
   * @param {boolean} [silenced] Whether the document is not listened to from the start.
   * @returns {Frame}
   */
  #load(html, streaming, silenced = false) {
    const element = document.createElement("iframe");
    element.setAttribute("sandbox", "allow-scripts");
    element.title = this.#title;
    element.src = "/surface";

    const { port1, port2 } = new MessageChannel();
    const exit = new MessageChannel();
    /** @type {Frame} */
    const frame = {
      element,
      port: port1,
      exit: exit.port1,
      html,
      streaming,
      loaded: performance.now(),
      lost: false,
      overdue: 0,
      reloading: 0,
      drawn: null,
      silenced,
      counted: performance.now(),
      heard: 0,
      reading: 0,
    };
    // The frame's origin is opaque, so no narrower target than "*" would deliver the ports. Only
    // the first load is the frame's own page: the document that is then written into it fires
    // another when it is complete.
    element.addEventListener(
      "load",
      () => element.contentWindow?.postMessage(null, "*", [port2, exit.port2]),
      { once: true },
    );
    // Whatever arrives here may have been sent by the document's scripts, so it is acted on
    // only where the document could have brought the same about by itself.
    const listen = (/** @type {MessageEvent} */ event) => {
      const started = performance.now();
      if (started - frame.counted > 1000) {
        frame.counted = started;
        frame.heard = 0;
        frame.reading = 0;
      }
      frame.heard += 1;
      // The browser takes a message apart when its data is first asked for, and what is no
      // longer listened to costs it nothing more.
      this.#hear(frame, event.data);
      frame.reading += performance.now() - started;
      // The port stays open, because the document may still be on its way into the frame.
      if (frame.heard > MOST_MESSAGES || frame.reading > MOST_READING_MS) {
        frame.silenced = true;
        port1.onmessage = null;
      }
    };
    // What arrives on a port that was never started is kept, and on one that was it is dropped.
    if (silenced) port1.start();
    else port1.onmessage = listen;
    exit.port1.onmessage = () => {
      exit.port1.close();
      this.#lose(frame);
    };

    this.box.append(element);
    port1.postMessage(html);
    if (!streaming) port1.postMessage(null);
    return frame;
  }

  /**
   * @param {Frame} frame
   * @param {unknown} said
   */
  #hear(frame, said) {
    if (said === "painted") {
      this.#reveal(frame);
      return;
    }
    const drawn = word(said);
    if (!drawn) return;
    frame.drawn = drawn;
    this.#tell();
  }

  /**
   * Reports what the document on screen draws, if that is news, at once or when the last report
   * is long enough ago. Nothing is said while a new document is on its way: the one on screen is
   * no longer the surface's, and the new one is not to be seen yet. One that is not listened to
   * from the start is said to draw nothing, in place of what it said before it was loaded again.
   *
   * @param {boolean} [now] Whether it is reported whenever the last report was.
   */
  #tell(now = false) {
    const frame = this.#shown;
    if (!frame || frame !== this.#live || frame.lost) return;
    const { drawn, silenced } = frame;
    if (drawn === null && !silenced) return;
    const rest = this.#reportedAt + REPORT_INTERVAL_MS - performance.now();
    if (rest > 0 && !this.#asked && !now) {
      this.#reporting ||= setTimeout(() => {
        this.#reporting = 0;
        this.#tell();
      }, rest);
      return;
    }
    const elements = drawn === null ? [] : this.#placed(frame.element, drawn);
    if (elements === null) return;
    const said = JSON.stringify(elements);
    if (said === this.#reported) return;
    this.#asked = false;
    if (!this.#report(elements)) return;
    this.#reported = said;
    this.#reportedAt = performance.now();
  }

  /**
   * What a document said it draws, each of it once and with the part of its box that lies on the
   * surface. Null when it was measured at a size the frame no longer has, since the document then
   * measures again.
   *
   * @param {HTMLIFrameElement} frame
   * @param {Word} said
   * @returns {Drawn[] | null}
   */
  #placed({ clientWidth, clientHeight }, { width, height, elements }) {
    if (Math.abs(width - clientWidth) > 1 || Math.abs(height - clientHeight) > 1) return null;
    const { x: left, y: top, w: across, h: down } = this.#area;
    const taken = new Set();
    const placed = [];
    for (const { x, y, w, h, ...element } of elements) {
      const horizontal = share(x, w, clientWidth, left, across);
      const vertical = share(y, h, clientHeight, top, down);
      if (!horizontal || !vertical || taken.has(element.id)) continue;
      taken.add(element.id);
      const bounds = { x: horizontal[0], y: vertical[0], w: horizontal[1], h: vertical[1] };
      placed.push({ ...element, bounds });
    }
    return placed;
  }

  /**
   * Bounds the wait of an unseen frame for its document's word, once the document has been
   * given something it could show.
   *
   * @param {Frame} frame
   */
  #expectReport(frame) {
    if (frame === this.#shown || frame.overdue !== 0) return;
    if (frame.html === "" && frame.streaming) return;
    frame.overdue = setTimeout(() => this.#reveal(frame), REVEAL_TIMEOUT_MS);
  }

  /** @param {Frame} frame A frame that is to take the place of the one on screen. */
  #reveal(frame) {
    if (frame !== this.#live || frame === this.#shown) return;
    const hadFocus = document.activeElement === this.#shown.element;
    clearTimeout(frame.overdue);
    frame.overdue = 0;
    frame.element.classList.remove("incoming");
    discard(this.#shown);
    this.#shown = frame;
    for (const mark of this.box.querySelectorAll(".highlight")) mark.remove();
    if (hadFocus) this.focus();
    this.#tell();
  }

  /**
   * Takes a frame out of sight whose document has left it, and has that document loaded again
   * unless another is already on its way.
   *
   * @param {Frame} frame
   */
  #lose(frame) {
    if (frame.lost || (frame !== this.#live && frame !== this.#shown)) return;
    frame.lost = true;
    frame.element.classList.add("lost");
    if (frame !== this.#live) {
      this.#reveal(this.#live);
      return;
    }
    const rest = frame.loaded + RELOAD_INTERVAL_MS - performance.now();
    if (rest > 0) frame.reloading = setTimeout(() => this.#reload(frame), rest);
    else this.#reload(frame);
  }

  /**
   * Loads the document of a lost frame again, in a fresh frame, from all the html the scene has
   * given it. One that is no longer listened to stays so, or it would be given the time to hold
   * the page up anew each time it leaves its frame.
   *
   * @param {Frame} frame
   */
  #reload(frame) {
    if (frame !== this.#live) return;
    const fresh = this.#load(frame.html, frame.streaming, frame.silenced);
    this.#live = fresh;
    if (frame === this.#shown) {
      const hadFocus = document.activeElement === frame.element;
      this.#shown = fresh;
      if (hadFocus) this.focus();
      this.#tell();
    } else {
      fresh.element.classList.add("incoming");
      this.#expectReport(fresh);
    }
    discard(frame);
  }
}

/** @param {Frame} frame */
function discard(frame) {
  clearTimeout(frame.overdue);
  clearTimeout(frame.reloading);
  frame.port.close();
  frame.exit.close();
  frame.element.remove();
}

/**
 * What a document says it draws, as far as that can be so: a bounded number of things, each of a
 * known kind, with a short label and a box. Nothing else of what was said is held on to, however
 * large it is. Null when it is no such word at all.
 *
 * @param {any} said
 * @returns {Word | null}
 */
function word(said) {
  if (!Array.isArray(said?.elements)) return null;
  const { width, height } = said;
  if (!Number.isFinite(width) || !Number.isFinite(height)) return null;
  const elements = [];
  for (const claim of said.elements.slice(0, MOST_ELEMENTS)) {
    const { id, kind, label, color, alike, x, y, w, h } = claim ?? {};
    if (!Number.isSafeInteger(id) || id < 0) continue;
    if (!KINDS.has(kind) || typeof label !== "string") continue;
    if (![x, y, w, h].every(Number.isFinite)) continue;
    const place = among(alike);
    elements.push({
      id,
      kind,
      label: line(label),
      ...(COLORS.has(color) && { color }),
      ...(place && { alike: place }),
      x,
      y,
      w,
      h,
    });
  }
  return { width, height, elements };
}

/**
 * A place among things that read the same, or null when it cannot be one.
 *
 * @param {any} alike
 * @returns {Alike | null}
 */
function among(alike) {
  const { nth, of } = alike ?? {};
  if (!Number.isInteger(nth) || !Number.isInteger(of)) return null;
  return nth >= 1 && nth <= of && of <= MOST_ALIKE ? { nth, of } : null;
}

/**
 * One side of a box that is `from` a frame's edge and `length` long, in pixels of the frame, as
 * its start and length in shares of the stage. What lies outside the frame is cut off, and
 * nothing is left of a side that lies outside altogether.
 *
 * @param {number} from
 * @param {number} length
 * @param {number} frame How long the frame is on this side.
 * @param {number} start Where the surface starts, in shares of the stage.
 * @param {number} size How long the surface is, in shares of the stage.
 * @returns {[number, number] | null}
 */
function share(from, length, frame, start, size) {
  const first = Math.max(0, from);
  const last = Math.min(frame, from + length);
  if (!(last > first)) return null;
  const rounded = (/** @type {number} */ pixels) => Math.round((start + (pixels / frame) * size) * 1e4) / 1e4;
  const [begin, end] = [Math.max(0, rounded(first)), Math.min(1, rounded(last))];
  return end > begin ? [begin, end - begin] : null;
}

/**
 * A label as one line within its limit, without halves of characters, which no message can
 * carry.
 *
 * @param {string} label
 */
function line(label) {
  // A mere part of a string keeps the whole of it in memory, so what is used is put together anew.
  const start = Array.from(label.slice(0, 4 * LONGEST_LABEL)).join("");
  const plain = start
    .replace(/\p{Surrogate}/gu, "")
    .replace(/[\s\p{Cc}]+/gu, " ")
    .trim();
  const letters = Array.from(plain);
  return letters.length > LONGEST_LABEL ? `${letters.slice(0, LONGEST_LABEL - 1).join("")}…` : plain;
}
