/**
 * @typedef {{kind: "fullscreen"} | {kind: "region", x: number, y: number, w: number, h: number}} Placement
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
 */

/**
 * How long a replacement that has been given html may stay unseen. Its document says when it
 * has painted, but the document's scripts can keep that from being said.
 */
const REVEAL_TIMEOUT_MS = 3000;

/** The least time between two loads of a document that leaves its frame as soon as it is in it. */
const RELOAD_INTERVAL_MS = 1000;

/** A web surface: a box on the stage that shows one model-written document. */
export class WebSurface {
  /** @type {Frame} */
  #live;
  /** @type {Frame} */
  #shown;
  #id;
  #title;

  /**
   * @param {HTMLElement} stage
   * @param {{id: string, title: string, html: string, streaming: boolean, placement: Placement}} surface
   */
  constructor(stage, { id, title, html, streaming, placement }) {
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
    const { style } = this.box;
    style.left = `${x * 100}%`;
    style.top = `${y * 100}%`;
    style.width = `${w * 100}%`;
    style.height = `${h * 100}%`;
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
      if (data === "painted") this.#reveal(frame);
      else if (data === "unloading") this.#lose(frame);
    };

    this.box.append(element);
    port1.postMessage(html);
    if (!streaming) port1.postMessage(null);
    return frame;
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
    if (hadFocus) this.focus();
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
