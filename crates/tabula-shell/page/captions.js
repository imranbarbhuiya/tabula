/**
 * @typedef {"user" | "model"} Speaker
 * @typedef {{speaker: Speaker, text: string, is_final: boolean}} Caption
 * @typedef {{element: HTMLElement, fading: number}} Line
 */

const FINAL_LINGER_MS = 5000;
const UNFINISHED_LINGER_MS = 10000;

/** The one message that stays on screen until the server replaces it or takes it away. */
export class Standing {
  #element;

  /** @param {HTMLElement} element */
  constructor(element) {
    this.#element = element;
  }

  /** @param {string | null} text */
  show(text) {
    const shown = text?.trim() ?? "";
    this.#element.textContent = shown;
    this.#element.hidden = shown === "";
  }
}

/** Subtitles: one line per speaker, replaced by each caption from that speaker. */
export class Captions {
  /** @type {Map<Speaker, Line>} */
  #lines = new Map();
  #root;

  /** @param {HTMLElement} root */
  constructor(root) {
    this.#root = root;
  }

  /** @param {Caption} caption */
  show({ speaker, text, is_final }) {
    const line = this.#lines.get(speaker) ?? this.#add(speaker);
    clearTimeout(line.fading);
    if (text.trim() === "") {
      this.#drop(speaker, line);
      return;
    }

    line.element.textContent = text;
    line.element.dataset.final = String(is_final);
    line.element.classList.remove("fading");
    if (this.#root.lastElementChild !== line.element) this.#root.append(line.element);
    line.fading = setTimeout(
      () => line.element.classList.add("fading"),
      is_final ? FINAL_LINGER_MS : UNFINISHED_LINGER_MS,
    );
  }

  /**
   * @param {Speaker} speaker
   * @returns {Line}
   */
  #add(speaker) {
    const element = document.createElement("div");
    element.className = "caption";
    element.dataset.speaker = speaker;
    /** @type {Line} */
    const line = { element, fading: 0 };
    element.addEventListener("transitionend", () => {
      if (element.classList.contains("fading")) this.#drop(speaker, line);
    });
    this.#lines.set(speaker, line);
    return line;
  }

  /**
   * @param {Speaker} speaker
   * @param {Line} line
   */
  #drop(speaker, line) {
    line.element.remove();
    this.#lines.delete(speaker);
  }
}
