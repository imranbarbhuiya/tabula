// Runs the demo in step mode: it names each step of its scene and waits to be told to take it,
// so the scene holds still for as long as a check needs to look at the page.
import { spawn } from "node:child_process";
import { PATIENCE_MS } from "./harness.mjs";

const ANNOUNCED = /^next: (.+) at revision (\d+)$/;
const TAKEN = /^cycle \d+: (.+)$/;

/** A running demo. */
export class Demo {
  /** @type {string[]} */
  lines = [];
  #child;
  #exited;
  /** @type {Set<() => void>} */
  #listeners = new Set();
  /** How many of `lines` have been looked at for the next announcement. */
  #read = 0;
  /**
   * The step the demo is waiting to take, once it has been seen announcing it.
   *
   * @type {{step: string, revision: number} | null}
   */
  #waitingAt = null;

  /**
   * @param {string} binary
   * @param {string} [address] The address to serve on. A free loopback port when left out.
   */
  constructor(binary, address) {
    this.#child = spawn(binary, address ? ["--step", address] : ["--step"], {
      stdio: ["pipe", "pipe", "inherit"],
    });
    this.#exited = new Promise((resolved) => this.#child.on("exit", resolved));
    let partial = "";
    this.#child.stdout.on("data", (data) => {
      partial += data;
      const lines = partial.split("\n");
      partial = lines.pop() ?? "";
      for (const line of lines) {
        this.lines.push(line);
        console.log(`      [demo] ${line}`);
      }
      for (const listener of this.#listeners) listener();
    });
  }

  /**
   * Waits for a line the demo prints after the `from`th that `match` accepts.
   *
   * @template T
   * @param {string} what
   * @param {number} from
   * @param {(line: string) => T | undefined} match
   * @returns {Promise<{found: T, index: number}>}
   */
  #line(what, from, match) {
    return new Promise((resolved, rejected) => {
      let next = from;
      const look = () => {
        for (; next < this.lines.length; next += 1) {
          const found = match(this.lines[next]);
          if (found === undefined) continue;
          clearTimeout(timer);
          this.#listeners.delete(look);
          resolved({ found, index: next });
          return;
        }
      };
      const timer = setTimeout(() => {
        this.#listeners.delete(look);
        rejected(new Error(`waited ${PATIENCE_MS} ms for the demo to print ${what}`));
      }, PATIENCE_MS);
      this.#listeners.add(look);
      look();
    });
  }

  /** The URL of the page, once the demo is serving it. */
  async url() {
    const { found } = await this.#line('"shell: <url>"', 0, (line) =>
      line.startsWith("shell: ") ? line.slice("shell: ".length) : undefined,
    );
    return found;
  }

  /** Whether the demo has printed a line containing `text`. */
  printed(text) {
    return this.lines.some((line) => line.includes(text));
  }

  /**
   * Waits until the demo has done everything before its next step and is waiting to take it.
   *
   * @returns {Promise<{step: string, revision: number}>}
   */
  async #announcement() {
    if (this.#waitingAt === null) {
      const { found, index } = await this.#line("its next step", this.#read, (line) => {
        const announced = ANNOUNCED.exec(line);
        return announced ? { step: announced[1], revision: Number(announced[2]) } : undefined;
      });
      this.#read = index + 1;
      this.#waitingAt = found;
    }
    return this.#waitingAt;
  }

  /**
   * Waits until the demo has done everything before `step`, which must be its next one, and is
   * waiting to take it.
   *
   * @param {string} step
   * @returns {Promise<number>} The revision the scene is at, which every page will reach.
   */
  async reach(step) {
    const next = await this.#announcement();
    if (next.step !== step) throw new Error(`the demo is at "${next.step}", not at "${step}"`);
    return next.revision;
  }

  /**
   * Lets the demo take `step`, which must be its next one.
   *
   * @param {string} step
   */
  async take(step) {
    await this.reach(step);
    this.#waitingAt = null;
    this.#child.stdin.write("\n");
    const { index } = await this.#line(`"${step}" as taken`, this.#read, (line) =>
      TAKEN.exec(line)?.[1] === step ? true : undefined,
    );
    this.#read = index + 1;
  }

  /**
   * Takes one step after another until the demo is waiting at `step`.
   *
   * @param {string} step
   * @returns {Promise<number>} The revision the scene is at.
   */
  async playUntil(step) {
    for (;;) {
      const next = await this.#announcement();
      if (next.step === step) return next.revision;
      await this.take(next.step);
    }
  }

  async stop() {
    this.#child.kill("SIGTERM");
    await this.#exited;
  }
}
