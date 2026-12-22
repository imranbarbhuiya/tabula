/**
 * @typedef {{kind: "fullscreen"} | {kind: "region", x: number, y: number, w: number, h: number}} Placement
 */

/**
 * One document of a surface, in a frame of its own.
 *
 * @typedef {object} Frame
 * @property {HTMLIFrameElement} element
 * @property {MessagePort} port Carries html into the frame.
 * @property {boolean} finished Whether the document has been closed, so it takes no more html.
 * @property {number} settling The timer that will finish the document.
 */

/**
 * A document that has received nothing for this long is taken to be complete and is closed, so
 * that its deferred scripts run and its load events fire.
 */
const SETTLE_MS = 1000;

/** A web surface: a box on the stage that shows one model-written document. */
export class WebSurface {
  /** @type {Frame} */
  #live;
  /** @type {Frame} */
  #shown;
  #html = "";
  #title;

  /**
   * @param {HTMLElement} stage
   * @param {{id: string, title: string, html: string, placement: Placement}} surface
   */
  constructor(stage, { id, title, html, placement }) {
    this.box = document.createElement("div");
    this.box.className = "surface";
    this.box.dataset.surface = id;
    this.#title = title;
    this.place(placement);
    stage.append(this.box);

    this.#live = this.#shown = this.#load(html);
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
   * Continues the document. The frame parses the chunk as part of the same stream, so the
   * document grows in place.
   *
   * @param {string} chunk
   */
  append(chunk) {
    if (chunk === "") return;
    if (this.#live.finished) {
      this.replace(this.#html + chunk);
      return;
    }
    this.#html += chunk;
    this.#write(this.#live, chunk);
  }

  /**
   * Starts a new document in a fresh frame, so nothing of the old document's scripts survives.
   * The old frame stays visible until the new one has painted.
   *
   * @param {string} html
   */
  replace(html) {
    if (this.#live !== this.#shown) discard(this.#live);
    this.#live = this.#load(html);
    this.#live.element.classList.add("incoming");
  }

  /**
   * Brings the surface to `html` with the least disturbance.
   *
   * @param {string} html
   */
  sync(html) {
    if (html === this.#html) return;
    if (html.startsWith(this.#html)) this.append(html.slice(this.#html.length));
    else this.replace(html);
  }

  focus() {
    this.#shown.element.focus({ preventScroll: true });
  }

  remove() {
    discard(this.#live);
    discard(this.#shown);
    this.box.remove();
  }

  /**
   * @param {string} html
   * @returns {Frame}
   */
  #load(html) {
    const element = document.createElement("iframe");
    element.setAttribute("sandbox", "allow-scripts");
    element.title = this.#title;
    element.src = "/surface";

    const { port1, port2 } = new MessageChannel();
    /** @type {Frame} */
    const frame = { element, port: port1, finished: false, settling: 0 };
    // The frame's origin is opaque, so no narrower target than "*" would deliver the port.
    element.addEventListener("load", () => element.contentWindow?.postMessage(null, "*", [port2]), {
      once: true,
    });
    port1.onmessage = () => this.#reveal(frame);

    this.#html = html;
    this.box.append(element);
    this.#write(frame, html);
    return frame;
  }

  /**
   * @param {Frame} frame
   * @param {string} html
   */
  #write(frame, html) {
    frame.port.postMessage(html);
    if (html === "") return;
    clearTimeout(frame.settling);
    frame.settling = setTimeout(() => {
      frame.finished = true;
      frame.port.postMessage(null);
    }, SETTLE_MS);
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
  clearTimeout(frame.settling);
  frame.port.close();
  frame.element.remove();
}
