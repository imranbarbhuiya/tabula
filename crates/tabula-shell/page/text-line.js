/**
 * The single-line input of text mode. It exists only while the server asks for it, and says
 * so on the root element, where the stage's rule finds it.
 */
export class TextLine {
  /** @type {HTMLInputElement | null} */
  #input = null;
  #root;
  #submit;

  /**
   * @param {HTMLElement} root
   * @param {(line: string) => import("./connection.js").Sent} submit
   */
  constructor(root, submit) {
    this.#root = root;
    this.#submit = submit;
  }

  /** @param {boolean} enabled */
  toggle(enabled) {
    if (enabled === (this.#input !== null)) return;
    document.documentElement.dataset.textLine = String(enabled);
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
      if (line === "") return;
      // A line that was not sent stays in the input, to be sent again or cut down.
      const sent = this.#submit(line);
      if (sent === "sent") {
        input.value = "";
      } else if (sent === "too_large") {
        input.setAttribute("aria-invalid", "true");
        input.title = "This line is too long to send.";
      }
    });
    input.addEventListener("input", () => {
      input.removeAttribute("aria-invalid");
      input.removeAttribute("title");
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
