/**
 * @typedef {{kind: "fullscreen"} | {kind: "region", x: number, y: number, w: number, h: number}} Placement
 */

/**
 * One document of a surface, in a frame of its own.
 *
 * @typedef {object} Frame
 * @property {HTMLIFrameElement} element
 * @property {MessagePort} port Carries html into the frame.
 * @property {string} html Everything written to the document so far.
 * @property {boolean} streaming Whether the document is still open, so it takes more html.
 */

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
  }

  /**
   * Completes the streaming document: the frame closes it, so its load events fire and its
   * module scripts run. Throws when the document is already complete.
   */
  finish() {
    const frame = this.#streaming();
    frame.streaming = false;
    frame.port.postMessage(null);
  }

  /**
   * Starts a new document in a fresh frame, so nothing of the old document's scripts survives.
   * The old frame stays visible until the new one has painted.
   *
   * @param {string} html
   * @param {boolean} streaming Whether more of the document is to come.
   */
  replace(html, streaming) {
    if (this.#live !== this.#shown) discard(this.#live);
    this.#live = this.#load(html, streaming);
    this.#live.element.classList.add("incoming");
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
    const frame = { element, port: port1, html, streaming };
    // The frame's origin is opaque, so no narrower target than "*" would deliver the port.
    element.addEventListener("load", () => element.contentWindow?.postMessage(null, "*", [port2]), {
      once: true,
    });
    port1.onmessage = () => this.#reveal(frame);

    this.box.append(element);
    port1.postMessage(html);
    if (!streaming) port1.postMessage(null);
    return frame;
  }

  /** @param {Frame} frame A frame that has painted its first html. */
  #reveal(frame) {
    if (frame !== this.#live || frame === this.#shown) return;
    const hadFocus = document.activeElement === this.#shown.element;
    frame.element.classList.remove("incoming");
    discard(this.#shown);
    this.#shown = frame;
    if (hadFocus) this.focus();
  }
}

/** @param {Frame} frame */
function discard(frame) {
  frame.port.close();
  frame.element.remove();
}
