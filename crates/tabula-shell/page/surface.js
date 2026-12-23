/**
 * @typedef {{kind: "fullscreen"} | {kind: "region", x: number, y: number, w: number, h: number}} Placement
 */

/**
 * Something a document draws, with its box in shares of the stage.
 *
 * @typedef {{x: number, y: number, w: number, h: number}} Bounds
 * @typedef {{id: number, kind: string, label: string, color?: string, bounds: Bounds}} Drawn
 */

/**
 * One document of a surface, in a frame of its own.
 *
 * @typedef {object} Frame
 * @property {HTMLIFrameElement} element
 * @property {MessagePort} port Carries html into the frame, and the document's word back.
 * @property {string} html Everything written to the document so far.
 * @property {boolean} streaming Whether the document is still open, so it takes more html.
 * @property {number} loaded When the frame was created, on the clock of `performance.now()`.
 * @property {boolean} lost Whether the document has left the frame by navigating it.
 * @property {number} overdue The timer that shows the frame without its document's word, or 0.
 * @property {number} reloading The timer that loads the lost document again, or 0.
 * @property {unknown} drawn What the document last said it draws, as it said it.
 * @property {number} counted When the messages in `heard` began to be counted.
 * @property {number} heard How many messages the document has sent since then.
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
 * More messages than this in a second and a document is no longer listened to. One that leaves
 * its messages to the frame's own script sends a handful.
 */
const MOST_MESSAGES = 100;

/** The most of a report that is passed on, whatever the document says. */
const MOST_ELEMENTS = 64;
const LONGEST_LABEL = 80;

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
   * @returns {Frame}
   */
  #load(html, streaming) {
    const element = document.createElement("iframe");
    element.setAttribute("sandbox", "allow-scripts");
    element.title = this.#title;
    element.src = "/surface";

    const { port1, port2 } = new MessageChannel();
    /** @type {Frame} */
    const frame = {
      element,
      port: port1,
      html,
      streaming,
      loaded: performance.now(),
      lost: false,
      overdue: 0,
      reloading: 0,
      drawn: null,
      counted: performance.now(),
      heard: 0,
    };
    // The frame's origin is opaque, so no narrower target than "*" would deliver the port. Only
    // the first load is the frame's own page: the document that is then written into it fires
    // another when it is complete.
    element.addEventListener("load", () => element.contentWindow?.postMessage(null, "*", [port2]), {
      once: true,
    });
    // Whatever arrives here may have been sent by the document's scripts, so it is acted on
    // only where the document could have brought the same about by itself.
    port1.onmessage = ({ data }) => {
      const now = performance.now();
      if (now - frame.counted > 1000) {
        frame.counted = now;
        frame.heard = 0;
      }
      frame.heard += 1;
      if (frame.heard > MOST_MESSAGES) {
        port1.close();
        return;
      }
      if (data === "painted") {
        this.#reveal(frame);
      } else if (data === "unloading") {
        this.#lose(frame);
      } else if (Array.isArray(data?.elements)) {
        frame.drawn = data;
        this.#tell();
      }
    };

    this.box.append(element);
    port1.postMessage(html);
    if (!streaming) port1.postMessage(null);
    return frame;
  }

  /**
   * Reports what the document on screen draws, if that is news, at once or when the last report
   * is long enough ago. Nothing is said while a new document is on its way: the one on screen is
   * no longer the surface's, and the new one is not to be seen yet.
   */
  #tell() {
    const frame = this.#shown;
    if (!frame || frame !== this.#live || frame.lost || frame.drawn === null) return;
    const rest = this.#reportedAt + REPORT_INTERVAL_MS - performance.now();
    if (rest > 0 && !this.#asked) {
      this.#reporting ||= setTimeout(() => {
        this.#reporting = 0;
        this.#tell();
      }, rest);
      return;
    }
    const elements = this.#elements(frame);
    if (elements === null) return;
    const said = JSON.stringify(elements);
    if (said === this.#reported) return;
    this.#asked = false;
    if (!this.#report(elements)) return;
    this.#reported = said;
    this.#reportedAt = performance.now();
  }

  /**
   * What a document says it draws, as far as that can be so: a bounded number of things, each of
   * a known kind, with a short label and a box that lies on the surface. Null when it was
   * measured at a size the frame no longer has, since the document then measures again.
   *
   * @param {Frame} frame
   * @returns {Drawn[] | null}
   */
  #elements({ element: { clientWidth, clientHeight }, drawn }) {
    const { width, height, elements } = /** @type {any} */ (drawn);
    if (!(Math.abs(width - clientWidth) <= 1 && Math.abs(height - clientHeight) <= 1)) return null;
    const { x: left, y: top, w: across, h: down } = this.#area;
    const taken = new Set();
    const believed = [];
    for (const said of elements.slice(0, MOST_ELEMENTS)) {
      const { id, kind, label, color, x, y, w, h } = said ?? {};
      if (!Number.isSafeInteger(id) || id < 0 || taken.has(id)) continue;
      if (!KINDS.has(kind) || typeof label !== "string") continue;
      if (![x, y, w, h].every(Number.isFinite)) continue;
      const horizontal = share(x, w, clientWidth, left, across);
      const vertical = share(y, h, clientHeight, top, down);
      if (!horizontal || !vertical) continue;
      taken.add(id);
      believed.push({
        id,
        kind,
        label: line(label),
        ...(COLORS.has(color) && { color }),
        bounds: { x: horizontal[0], y: vertical[0], w: horizontal[1], h: vertical[1] },
      });
    }
    return believed;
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
   * given it.
   *
   * @param {Frame} frame
   */
  #reload(frame) {
    if (frame !== this.#live) return;
    const fresh = this.#load(frame.html, frame.streaming);
    this.#live = fresh;
    if (frame === this.#shown) {
      const hadFocus = document.activeElement === frame.element;
      this.#shown = fresh;
      if (hadFocus) this.focus();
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
  frame.element.remove();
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
  const plain = label
    .slice(0, 4 * LONGEST_LABEL)
    .replace(/\p{Surrogate}/gu, "")
    .replace(/[\s\p{Cc}]+/gu, " ")
    .trim();
  const letters = Array.from(plain);
  return letters.length > LONGEST_LABEL ? `${letters.slice(0, LONGEST_LABEL - 1).join("")}…` : plain;
}
