/** The single-line input of text mode. It exists only while the server asks for it. */
export class TextLine {
  /** @type {HTMLInputElement | null} */
  #input = null;
  #root;
  #submit;

  /**
   * @param {HTMLElement} root
   * @param {(line: string) => boolean} submit Returns whether the line was sent.
   */
  constructor(root, submit) {
    this.#root = root;
    this.#submit = submit;
  }

  /** @param {boolean} enabled */
  toggle(enabled) {
    if (enabled === (this.#input !== null)) return;
    if (!enabled) {
      this.#input?.remove();
      this.#input = null;
      return;
    }

    const input = document.createElement("input");
    input.id = "text-line";
    input.type = "text";
    input.autocomplete = "off";
    input.spellcheck = false;
    input.enterKeyHint = "send";
    input.placeholder = "Type to talk";
    input.setAttribute("aria-label", "Type to talk");
    input.addEventListener("keydown", (event) => {
      if (event.key !== "Enter" || event.isComposing) return;
      const line = input.value.trim();
      if (line !== "" && this.#submit(line)) input.value = "";
    });
    this.#input = input;
    this.#root.append(input);
    input.focus();
  }

  /** @returns {boolean} Whether there was an input to focus. */
  focus() {
    this.#input?.focus();
    return this.#input !== null;
  }
}
