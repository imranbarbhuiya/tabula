import { WebSurface } from "./surface.js";

/**
 * @typedef {import("./surface.js").Placement} Placement
 * @typedef {import("./surface.js").Drawn} Drawn
 * @typedef {import("./surface.js").Bounds} Bounds
 * @typedef {{kind: "web", html: string, streaming?: boolean} | {kind: "client", app_id: string}} Content
 * @typedef {{id: string, title: string, content: Content, placement: Placement}} Surface
 * @typedef {{revision: number, surfaces: Surface[], focus: string | null}} Scene
 * @typedef {{op: "open", surface: Surface}
 *   | {op: "close", id: string}
 *   | {op: "set_content", id: string, content: Content}
 *   | {op: "append_html", id: string, chunk: string}
 *   | {op: "finish_html", id: string}
 *   | {op: "set_title", id: string, title: string}
 *   | {op: "place", id: string, placement: Placement}
 *   | {op: "raise", id: string}
 *   | {op: "focus", id: string | null}} Op
 */

/**
 * A surface of the scene. `view` is what the page draws for it: nothing for a client surface,
 * which the compositor draws.
 *
 * @typedef {object} Entry
 * @property {string} id
 * @property {string} title
 * @property {Placement} placement
 * @property {WebSurface | null} view
 */

/** The page's copy of the scene, kept in step with the frames that render it. */
export class Stage {
  /** @type {Entry[]} */
  #entries = [];
  /** @type {string | null} */
  #focus = null;
  /**
   * The epoch of the scene on screen, or null when the stage holds nothing it can build on:
   * before the first scene, and after a scene or ops it could not apply in full.
   *
   * @type {string | null}
   */
  #epoch = null;
  #root;
  #releaseFocus;
  #report;

  /** The revision of the scene on screen, or -1 before the first scene. */
  revision = -1;

  /**
   * @param {HTMLElement} root
   * @param {() => void} releaseFocus Called when the scene focuses nothing the page draws.
   * @param {(message: {epoch: string, revision: number, surface: string, elements: Drawn[]}) => boolean} report
   *   Tells the server what is drawn on a surface, and says whether it was told.
   */
  constructor(root, releaseFocus, report) {
    this.#root = root;
    this.#releaseFocus = releaseFocus;
    this.#report = report;
  }

  /**
   * Takes a whole scene. Revisions only grow within an epoch, so a scene of the stage's own
   * epoch that is no newer than the stage holds nothing new, and nothing changes. Any other
   * replaces the scene on screen, keeping the frame of every surface whose document is
   * unchanged, or was streaming and has only grown or been finished. Throws when the scene
   * cannot be shown, which leaves the stage in need of another.
   *
   * @param {string} epoch
   * @param {Scene} scene
   */
  reset(epoch, scene) {
    if (epoch === this.#epoch && scene.revision <= this.revision) return;
    // Without an epoch nothing is skipped, so a reset that fails part-way leaves the stage
    // in need of a scene instead of trusting a half-built one.
    this.#epoch = null;
    const previous = new Map(this.#entries.map((entry) => [entry.id, entry]));
    const entries = scene.surfaces.map((surface) => {
      const entry = previous.get(surface.id);
      if (!entry) {
        const opened = this.#open(surface);
        // Held from now on, so that the scene after one that fails part-way finds it.
        this.#entries.push(opened);
        return opened;
      }
      previous.delete(surface.id);
      entry.title = surface.title;
      entry.placement = surface.placement;
      entry.view?.retitle(surface.title);
      entry.view?.place(surface.placement);
      this.#show(entry, surface.content);
      return entry;
    });
    this.#entries = entries;
    for (const entry of previous.values()) entry.view?.remove();
    this.#restack();
    this.#setFocus(scene.focus);
    this.revision = scene.revision;
    this.#epoch = epoch;
  }

  /**
   * Applies the ops of one patch, unless the stage is already at their revision or past it and
   * so has applied them before. Throws when they do not follow the scene on screen, or when
   * there is none they could follow, which leaves the stage in need of a scene.
   *
   * @param {number} revision The revision the ops lead to.
   * @param {Op[]} ops
   */
  apply(revision, ops) {
    if (this.#epoch === null) throw new Error("the stage holds no scene for ops to follow");
    if (revision <= this.revision) return;
    if (revision !== this.revision + 1) {
      throw new Error(`ops lead to revision ${revision} but the stage is at ${this.revision}`);
    }
    try {
      for (const op of ops) this.#applyOp(op);
    } catch (error) {
      // Some of the patch may have been applied, so the next scene has to be taken whole.
      this.#epoch = null;
      throw error;
    }
    this.revision = revision;
  }

  /** Reports what every surface draws, for a server that may not have been told. */
  reportAgain() {
    for (const entry of this.#entries) entry.view?.reportAgain();
  }

  /**
   * Has the topmost surface at a place on the page say what it draws at this moment.
   *
   * @param {EventTarget | null} target What the place belongs to.
   */
  refresh(target) {
    const box = target instanceof Element ? target.closest(".surface") : null;
    this.#entries.find((entry) => entry.view?.box === box)?.view?.refresh();
  }

  /** Reports what any surface draws that is news and waits for its time to be reported. */
  reportHeld() {
    for (const entry of this.#entries) entry.view?.reportHeld();
  }

  /**
   * Marks a part of a surface, unless the surface has gone.
   *
   * @param {string} id
   * @param {"user" | "model"} by
   * @param {Bounds} bounds
   */
  highlight(id, by, bounds) {
    this.#entries.find((entry) => entry.id === id)?.view?.highlight(by, bounds);
  }

  /** @param {Op} op */
  #applyOp(op) {
    switch (op.op) {
      case "open":
        if (this.#entries.some((entry) => entry.id === op.surface.id)) {
          throw new Error(`surface ${op.surface.id} is already open`);
        }
        this.#entries.push(this.#open(op.surface));
        this.#restack();
        break;
      case "close": {
        const entry = this.#entry(op.id);
        entry.view?.remove();
        this.#entries.splice(this.#entries.indexOf(entry), 1);
        this.#restack();
        if (this.#focus === op.id) this.#setFocus(null);
        break;
      }
      case "set_content":
        this.#show(this.#entry(op.id), op.content, true);
        this.#restack();
        // The surface may have gained or lost the frame that its focus belongs in.
        if (this.#focus === op.id) this.#setFocus(op.id);
        break;
      case "append_html":
        this.#view(op.id).append(op.chunk);
        break;
      case "finish_html":
        this.#view(op.id).finish();
        break;
      case "set_title": {
        const entry = this.#entry(op.id);
        entry.title = op.title;
        entry.view?.retitle(op.title);
        break;
      }
      case "place": {
        const entry = this.#entry(op.id);
        entry.placement = op.placement;
        entry.view?.place(op.placement);
        break;
      }
      case "raise": {
        const entry = this.#entry(op.id);
        this.#entries.splice(this.#entries.indexOf(entry), 1);
        this.#entries.push(entry);
        this.#restack();
        break;
      }
      case "focus":
        if (op.id !== null) this.#entry(op.id);
        this.#setFocus(op.id);
        break;
      default:
        throw new Error(`unknown op ${JSON.stringify(op)}`);
    }
  }

  /**
   * @param {Surface} surface
   * @returns {Entry}
   */
  #open({ id, title, placement, content }) {
    /** @type {Entry} */
    const entry = { id, title, placement, view: null };
    this.#show(entry, content);
    return entry;
  }

  /**
   * Makes `entry` show `content`.
   *
   * @param {Entry} entry
   * @param {Content} content
   * @param {boolean} [fresh] Whether html starts a new document even if it continues the old one.
   */
  #show(entry, content, fresh = false) {
    if (content.kind !== "web") {
      entry.view?.remove();
      entry.view = null;
      return;
    }
    const { html, streaming = false } = content;
    if (!entry.view) {
      const report = (/** @type {Drawn[]} */ elements) =>
        this.#epoch !== null &&
        this.#report({ epoch: this.#epoch, revision: this.revision, surface: entry.id, elements });
      entry.view = new WebSurface(this.#root, { ...entry, html, streaming }, report);
    } else if (fresh) {
      entry.view.replace(html, streaming);
    } else {
      entry.view.sync(html, streaming);
    }
  }

  /**
   * @param {string} id
   * @returns {Entry}
   */
  #entry(id) {
    const entry = this.#entries.find((candidate) => candidate.id === id);
    if (!entry) throw new Error(`no surface ${id}`);
    return entry;
  }

  /**
   * @param {string} id
   * @returns {WebSurface}
   */
  #view(id) {
    const { view } = this.#entry(id);
    if (!view) throw new Error(`surface ${id} has no document`);
    return view;
  }

  // Frames are never reordered in the document, because moving a frame reloads it.
  #restack() {
    this.#entries.forEach((entry, index) => entry.view?.stack(index));
  }

  /** @param {string | null} id */
  #setFocus(id) {
    this.#focus = id;
    const view = id === null ? null : this.#entry(id).view;
    if (view) view.focus();
    else this.#releaseFocus();
  }
}
