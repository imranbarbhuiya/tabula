// What every part of the browser check shares: where Playwright and the demo are found, where
// screenshots go, and how a check is recorded and reported.
import { existsSync, mkdirSync, mkdtempSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));

/** How long any single wait may take. Generous, so that only a real failure runs into it. */
export const PATIENCE_MS = 30_000;

export const VIEWPORT = { width: 1280, height: 720 };

/** A name that resolves to this machine without naming it, as a DNS-rebinding page's would. */
export const REBOUND_NAME = "rebind.test";

/**
 * Somewhere off this machine for a surface to try to go. The name resolves nowhere, so nothing
 * leaves the machine even if the attempt is not stopped where it should be.
 */
export const ELSEWHERE = "https://elsewhere.invalid/";

/**
 * Playwright, from the install that TABULA_PLAYWRIGHT names when it is set, and otherwise from
 * wherever Node resolves the package for this directory.
 */
export async function loadPlaywright() {
  const named = process.env.TABULA_PLAYWRIGHT;
  if (named) {
    if (!existsSync(named)) throw new Error(`TABULA_PLAYWRIGHT names ${named}, which does not exist`);
    return createRequire(import.meta.url)(resolve(named));
  }
  try {
    return await import("playwright");
  } catch (error) {
    throw new Error(
      "Playwright was not found. Install it next to this script, or set TABULA_PLAYWRIGHT to the " +
        "playwright directory of an existing install.",
      { cause: error },
    );
  }
}

/** The demo binary: the first argument, or where cargo puts it for this workspace. */
export function demoBinary() {
  const path = resolve(process.argv[2] ?? join(HERE, "../../../../target/debug/examples/demo"));
  if (!existsSync(path)) {
    throw new Error(`no demo binary at ${path}: build it with "cargo build -p tabula-shell --example demo"`);
  }
  return path;
}

/** The directory for screenshots: TABULA_BROWSER_ARTIFACTS, or a fresh temporary directory. */
export function artifactsDirectory() {
  const named = process.env.TABULA_BROWSER_ARTIFACTS;
  if (!named) return mkdtempSync(join(tmpdir(), "tabula-shell-browser-"));
  mkdirSync(named, { recursive: true });
  return resolve(named);
}

/**
 * Launches the one browser of a run: headless, sandboxed and silent. The names the checks use
 * are mapped here because a resolver rule is a launch option.
 */
export function launch(chromium) {
  const rules = `MAP ${REBOUND_NAME} 127.0.0.1, MAP *.invalid ~NOTFOUND`;
  return chromium.launch({
    headless: true,
    chromiumSandbox: true,
    args: ["--mute-audio", `--host-resolver-rules=${rules}`],
  });
}

/** @param {unknown} value */
function show(value) {
  return typeof value === "string" ? value : JSON.stringify(value);
}

/** The checks of a run, and what each of them found. */
export class Report {
  /** @type {{name: string, ok: boolean}[]} */
  #results = [];
  /** @type {string[]} */
  #notes = [];

  /**
   * Records one check.
   *
   * @param {string} name What must hold, as a sentence.
   * @param {object} outcome
   * @param {boolean} outcome.ok
   * @param {unknown} outcome.expected What would have made it hold.
   * @param {unknown} outcome.seen What was observed.
   */
  check(name, { ok, expected, seen }) {
    this.#results.push({ name, ok });
    if (ok) {
      console.log(`PASS  ${name}\n        ${show(seen)}`);
    } else {
      console.log(`FAIL  ${name}\n        expected: ${show(expected)}\n        seen:     ${show(seen)}`);
    }
  }

  /**
   * Records one check whose looking may itself give up, on a wait that never ends. Giving up
   * fails the check with the wait as what was seen, and the checks after it still run.
   *
   * @param {string} name
   * @param {unknown} expected
   * @param {() => Promise<{ok: boolean, seen: unknown}>} look
   */
  async attempt(name, expected, look) {
    try {
      this.check(name, { expected, ...(await look()) });
    } catch (error) {
      this.check(name, { ok: false, expected, seen: `gave up: ${reason(error)}` });
    }
  }

  /**
   * Records something worth knowing that is neither right nor wrong for the page, such as what
   * this engine lets through that only the engine can stop.
   *
   * @param {string} text
   */
  note(text) {
    this.#notes.push(text);
    console.log(`NOTE  ${text}`);
  }

  /** Prints the outcome and returns whether every check passed. */
  conclude() {
    const failed = this.#results.filter((result) => !result.ok);
    console.log("");
    for (const note of this.#notes) console.log(`note: ${note}`);
    for (const result of failed) console.log(`failed: ${result.name}`);
    console.log(`${this.#results.length - failed.length} of ${this.#results.length} checks passed`);
    return failed.length === 0;
  }
}

/**
 * Waits until `probe` returns something other than undefined, asking again every few
 * milliseconds, and fails with `what` when that takes too long.
 *
 * @template T
 * @param {string} what
 * @param {() => T | undefined | Promise<T | undefined>} probe
 * @returns {Promise<T>}
 */
export async function until(what, probe) {
  const deadline = Date.now() + PATIENCE_MS;
  for (;;) {
    const found = await probe();
    if (found !== undefined) return found;
    if (Date.now() > deadline) throw new Error(`waited ${PATIENCE_MS} ms for ${what}`);
    await new Promise((resolved) => setTimeout(resolved, 20));
  }
}

/** The first line of an error's message, which is all of it that a report needs. */
export function reason(error) {
  return String(error?.message ?? error).split("\n")[0];
}
