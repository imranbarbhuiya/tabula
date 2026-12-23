/**
 * Pointing at the stage with a click or a tap, which stands in for a hand in text mode. The
 * surfaces' documents take no mouse input then, so whatever is clicked reaches the stage.
 */
export class Pointer {
  /** Whether a click on the stage means anything. */
  enabled = false;

  /**
   * @param {HTMLElement} stage
   * @param {object} to
   * @param {(target: EventTarget | null) => void} to.aim Called when a button or a finger goes
   *   down on something, a moment before that becomes a click.
   * @param {(place: {x: number, y: number}) => void} to.point Called with the place that was
   *   clicked, in shares of the stage.
   */
  constructor(stage, { aim, point }) {
    stage.addEventListener("pointerdown", (event) => {
      if (this.enabled) aim(event.target);
    });
    // The browser would take the keyboard from whatever has it.
    stage.addEventListener("mousedown", (event) => {
      if (this.enabled) event.preventDefault();
    });
    stage.addEventListener("click", ({ clientX, clientY }) => {
      if (!this.enabled) return;
      const { left, top, width, height } = stage.getBoundingClientRect();
      const share = (/** @type {number} */ at) => Math.min(1, Math.max(0, at));
      const place = { x: share((clientX - left) / width), y: share((clientY - top) / height) };
      stage.append(dot(place));
      point(place);
    });
  }
}

/**
 * Shows at once that a click was taken, whether or not there is anything where it went.
 *
 * @param {{x: number, y: number}} place
 */
function dot({ x, y }) {
  const element = document.createElement("div");
  element.className = "pointed";
  element.style.left = `${x * 100}%`;
  element.style.top = `${y * 100}%`;
  element.addEventListener("animationend", () => element.remove());
  return element;
}
