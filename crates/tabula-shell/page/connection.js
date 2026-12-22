/**
 * @typedef {import("./stage.js").Scene} Scene
 * @typedef {import("./stage.js").Op} Op
 * @typedef {import("./captions.js").Caption} Caption
 * @typedef {{type: "hello", text_mode: boolean}
 *   | {type: "scene", scene: Scene}
 *   | {type: "ops", revision: number, ops: Op[]}
 *   | ({type: "caption"} & Caption)} ServerMessage
 * @typedef {{type: "text", line: string}} ClientMessage
 */

const FIRST_RETRY_MS = 250;
const LONGEST_RETRY_MS = 5000;

/** The WebSocket to the shell server, reopened whenever it is lost. */
export class Connection {
  /** @type {WebSocket | null} */
  #socket = null;
  #failures = 0;
  #url;
  #receive;
  #report;

  /**
   * @param {string} url
   * @param {(message: ServerMessage) => void} receive
   * @param {(connected: boolean) => void} report
   */
  constructor(url, receive, report) {
    this.#url = url;
    this.#receive = receive;
    this.#report = report;
    this.#open();
  }

  /**
   * @param {ClientMessage} message
   * @returns {boolean} Whether there was a connection to send it on.
   */
  send(message) {
    if (this.#socket?.readyState !== WebSocket.OPEN) return false;
    this.#socket.send(JSON.stringify(message));
    return true;
  }

  /** Gives up on the current connection and opens another, which begins with a full scene. */
  resync() {
    const socket = this.#socket;
    if (!socket) return;
    this.#lose();
    socket.close();
  }

  /** Marks the connection as working, so the next loss is retried quickly. */
  settled() {
    this.#failures = 0;
  }

  #open() {
    const socket = new WebSocket(this.#url);
    this.#socket = socket;
    socket.addEventListener("open", () => {
      if (socket === this.#socket) this.#report(true);
    });
    socket.addEventListener("message", (event) => {
      if (socket === this.#socket) this.#receive(JSON.parse(event.data));
    });
    socket.addEventListener("close", () => {
      if (socket === this.#socket) this.#lose();
    });
  }

  #lose() {
    this.#socket = null;
    this.#report(false);
    const ceiling = Math.min(LONGEST_RETRY_MS, FIRST_RETRY_MS * 2 ** this.#failures);
    this.#failures += 1;
    // Jitter keeps several pages from retrying a restarted server in step.
    setTimeout(() => this.#open(), ceiling * (0.5 + Math.random() / 2));
  }
}
