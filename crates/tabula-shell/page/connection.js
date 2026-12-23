/**
 * @typedef {import("./stage.js").Scene} Scene
 * @typedef {import("./stage.js").Op} Op
 * @typedef {import("./captions.js").Caption} Caption
 * @typedef {import("./surface.js").Bounds} Bounds
 * @typedef {import("./surface.js").Drawn} Drawn
 * @typedef {{type: "hello", text_mode: boolean, max_message_bytes: number, max_stage_side: number}
 *   | {type: "scene", epoch: string, scene: Scene}
 *   | {type: "ops", revision: number, ops: Op[]}
 *   | ({type: "caption"} & Caption)
 *   | {type: "standing", text: string | null}
 *   | {type: "highlight", by: "user" | "model", surface: string, bounds: Bounds}
 *   | {type: "text_mode_ended"}} ServerMessage
 * @typedef {{type: "text", line: string}
 *   | {type: "stage", width: number, height: number}
 *   | {type: "elements", epoch: string, revision: number, surface: string, elements: Drawn[]}
 *   | {type: "point", x: number, y: number}} ClientMessage
 * @typedef {"sent" | "offline" | "too_large"} Sent
 */

const FIRST_RETRY_MS = 250;
const LONGEST_RETRY_MS = 5000;

/** The WebSocket to the shell server, reopened whenever it is lost. */
export class Connection {
  /** @type {WebSocket | null} */
  #socket = null;
  #failures = 0;
  /** The largest message, in bytes, the server reads. It says so when it greets the page. */
  #limit = Infinity;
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
   * Sends a message, unless there is no connection or the message is larger than the server
   * reads, which would cost the connection.
   *
   * @param {ClientMessage} message
   * @returns {Sent}
   */
  send(message) {
    if (this.#socket?.readyState !== WebSocket.OPEN) return "offline";
    const text = JSON.stringify(message);
    if (new TextEncoder().encode(text).length > this.#limit) return "too_large";
    this.#socket.send(text);
    return "sent";
  }

  /** Gives up on the current connection and opens another, which begins with a scene. */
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
      if (socket !== this.#socket) return;
      /** @type {ServerMessage} */
      const message = JSON.parse(event.data);
      if (message.type === "hello") this.#limit = message.max_message_bytes;
      this.#receive(message);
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
