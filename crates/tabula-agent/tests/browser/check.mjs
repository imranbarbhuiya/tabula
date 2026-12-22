// The whole path in a real browser: a line typed into the shell page is answered by the agent
// runtime, with canned models in both roles, and the answer is seen as captions and as a
// document that is written onto the screen.
//
//   cargo build -p tabula-agent --example canned
//   node crates/tabula-agent/tests/browser/check.mjs [path/to/canned]
//
// The browser, the screenshots and the way checks are reported are the shell page's own
// harness, so TABULA_PLAYWRIGHT and TABULA_BROWSER_ARTIFACTS mean here what they mean there.
// Exits 0 when every check passed, 1 when one failed, and 2 when the browser or the example
// could not be started, in which case nothing was checked.
import { spawn } from "node:child_process";
import { existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import {
  artifactsDirectory,
  launch,
  loadPlaywright,
  PATIENCE_MS,
  Report,
} from "../../../tabula-shell/tests/browser/harness.mjs";
import {
  newContext,
  onlyFrame,
  openShell,
  opsFor,
  placed,
  rounded,
  sameRect,
  shownFrame,
  snapshot,
} from "../../../tabula-shell/tests/browser/shell.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));

/** What a finished guide must say ran, in the order a browser runs them. */
const FINISHED = "module script, DOMContentLoaded, load";

/** The example binary: the first argument, or where cargo puts it for this workspace. */
function exampleBinary() {
  const path = resolve(process.argv[2] ?? join(HERE, "../../../../target/debug/examples/canned"));
  if (!existsSync(path)) {
    throw new Error(`no example binary at ${path}: build it with "cargo build -p tabula-agent --example canned"`);
  }
  return path;
}

/** Starts the example and waits for the URL of its page. */
function startExample(binary) {
  const child = spawn(binary, [], { stdio: ["ignore", "pipe", "inherit"] });
  const exited = new Promise((resolved) => child.on("exit", resolved));
  const url = new Promise((resolved, rejected) => {
    const timer = setTimeout(
      () => rejected(new Error(`waited ${PATIENCE_MS} ms for the example to print "shell: <url>"`)),
      PATIENCE_MS,
    );
    let printed = "";
    child.stdout.on("data", (data) => {
      printed += data;
      const line = printed.split("\n").find((candidate) => candidate.startsWith("shell: "));
      if (!line) return;
      clearTimeout(timer);
      resolved(line.slice("shell: ".length));
    });
    child.on("exit", (code) => {
      clearTimeout(timer);
      rejected(new Error(`the example exited with code ${code} before it served a page`));
    });
  });
  return {
    url,
    exitCode: () => child.exitCode,
    async stop() {
      child.kill("SIGTERM");
      await exited;
    },
  };
}

/** Keeps every line the captions show, with the time, so a check need not catch it in passing. */
function logCaptions() {
  window.__captions = [];
  const root = document.getElementById("captions");
  new MutationObserver(() => {
    for (const line of root.querySelectorAll(".caption")) {
      const entry = { speaker: line.dataset.speaker, text: line.textContent, final: line.dataset.final };
      const last = window.__captions.findLast((seen) => seen.speaker === entry.speaker);
      if (last?.text === entry.text && last.final === entry.final) continue;
      window.__captions.push({ at: Date.now(), ...entry });
    }
  }).observe(root, { childList: true, subtree: true, characterData: true, attributes: true });
}

/** Waits until a speaker's line has read exactly `text` as its final wording. */
async function said(page, speaker, text) {
  await page.waitForFunction(
    ([who, words]) =>
      window.__captions.some((entry) => entry.speaker === who && entry.text === words && entry.final === "true"),
    [speaker, text],
  );
  return page.evaluate(
    ([who, words]) =>
      window.__captions.find((entry) => entry.speaker === who && entry.text === words && entry.final === "true"),
    [speaker, text],
  );
}

async function typeLine(page, line) {
  await page.click("#text-line");
  await page.keyboard.type(line);
  await page.keyboard.press("Enter");
}

/** Waits until a surface's document says its load event ran, and gives its frame. */
async function finishedFrame(page, id, finished) {
  const shown = await onlyFrame(page, id);
  await shown.frame.waitForFunction((want) => document.body?.dataset.finished === want, finished);
  return shown.frame;
}

/**
 * @param {import("playwright").BrowserContext} context
 * @param {Report} report
 * @param {string} url
 * @param {(page: import("playwright").Page, name: string) => Promise<void>} shot
 */
async function check(context, report, url, shot) {
  const page = await openShell(context, url);
  await page.evaluate(logCaptions);

  {
    const state = await snapshot(page);
    report.check("the screen starts blank, with the input to type into", {
      ok: state.surfaces.length === 0 && state.hasInput,
      expected: "no surfaces and the text input",
      seen: `${state.surfaces.length} surfaces, input present: ${state.hasInput}`,
    });
  }

  // --- a typed line, answered and written ----------------------------------------------------
  await typeLine(page, "show me how to make tea");
  await report.attempt(
    "the typed line and the model's answer appear as captions before the document is finished",
    "both captions, and the model's while the guide is still being written",
    async () => {
      const typed = await said(page, "user", "show me how to make tea");
      const answered = await said(page, "model", "Putting up a tea guide. It is being written now.");
      const writing = await shownFrame(page, "guide");
      await writing.frame.waitForFunction(() => document.querySelector(".lede") !== null);
      await shot(page, "agent-01-being-written");
      const frame = await finishedFrame(page, "guide", FINISHED);
      const finishedAt = (await opsFor(page, "guide")).find((op) => op.op === "finish_html")?.at;
      return {
        ok: typed.at <= answered.at && answered.at < finishedAt && frame !== null,
        seen: `typed line at ${typed.at}, answer at ${answered.at}, document finished at ${finishedAt}`,
      };
    },
  );

  await report.attempt(
    "the document arrives in pieces, grows on screen while it is written, and is then finished",
    "an empty streaming surface, several appends, one finish, and text that only ever grew before it",
    async () => {
      const frame = await finishedFrame(page, "guide", FINISHED);
      const ops = await opsFor(page, "guide");
      const opened = ops[0];
      const appends = ops.filter((op) => op.op === "append_html");
      const finishes = ops.filter((op) => op.op === "finish_html");
      const timeline = await frame.evaluate(() => window.__timeline);
      const lengths = timeline.filter((entry) => entry.at < finishes[0]?.at).map((entry) => entry.length);
      const distinct = new Set(lengths).size;
      const growing = lengths.every((length, index) => index === 0 || length >= lengths[index - 1]);
      const startedEmpty =
        opened?.op === "open" && opened.surface.content.streaming === true && opened.surface.content.html === "";
      return {
        ok:
          startedEmpty &&
          appends.length >= 5 &&
          finishes.length === 1 &&
          ops.at(-1).op === "finish_html" &&
          distinct >= 5 &&
          growing,
        seen: [
          `opened empty and streaming: ${startedEmpty}`,
          `${appends.length} appends and ${finishes.length} finish, the last op being ${ops.at(-1)?.op}`,
          `${distinct} distinct text lengths before the finish, never shrinking: ${growing}`,
        ].join("; "),
      };
    },
  );

  await report.attempt(
    "the finished guide fills the screen, complete and without the code fence it was sent in",
    "five steps, the load events run, no backticks, the surface at [0, 0, 1280, 720]",
    async () => {
      const frame = await finishedFrame(page, "guide", FINISHED);
      const document = await frame.evaluate(() => ({
        state: document.readyState,
        steps: document.querySelectorAll("li").length,
        text: document.body.innerText,
        background: getComputedStyle(document.body).backgroundColor,
      }));
      const state = await snapshot(page);
      const guide = state.surfaces.find((surface) => surface.id === "guide");
      return {
        ok:
          document.state === "complete" &&
          document.steps === 5 &&
          !document.text.includes("`") &&
          document.text.startsWith("A pot of tea") &&
          document.background === "rgb(13, 16, 20)" &&
          sameRect(guide.rect, placed([0, 0, 1, 1], state.viewport)),
        seen: `${document.state}, ${document.steps} steps, text starting ${JSON.stringify(document.text.slice(0, 24))}, background ${document.background}, surface at ${rounded(guide.rect)}`,
      };
    },
  );

  await report.attempt(
    "the model speaks again once the document is on screen, without being asked",
    "the follow-up caption after the document was finished",
    async () => {
      const followUp = await said(page, "model", "There it is.");
      const finishedAt = (await opsFor(page, "guide")).find((op) => op.op === "finish_html")?.at;
      await shot(page, "agent-02-guide-written");
      return {
        ok: followUp.at >= finishedAt,
        seen: `follow-up at ${followUp.at}, document finished at ${finishedAt}`,
      };
    },
  );

  // --- a second line: rearranged, and a second document ---------------------------------------
  await typeLine(page, "and a timer for the steeping");
  await report.attempt(
    "a second line moves the guide aside and writes a timer next to it, which runs by itself",
    "the guide on the left 60%, the timer on the right 40%, its clock counting down",
    async () => {
      await said(page, "model", "The timer is running.");
      const timer = await finishedFrame(page, "timer", "load");
      await timer.waitForFunction(() => Number(document.body.dataset.ticks) >= 2);
      // Read together, so that the clock is held against the ticks it has counted and not
      // against how long this check took to get here.
      const { clock, ticks } = await timer.evaluate(() => ({
        clock: document.getElementById("clock").textContent,
        ticks: Number(document.body.dataset.ticks),
      }));
      const left = 300 - ticks;
      const reading = [Math.floor(left / 60), left % 60].map((part) => String(part).padStart(2, "0")).join(":");
      const state = await snapshot(page);
      const rect = (id) => state.surfaces.find((surface) => surface.id === id)?.rect;
      await shot(page, "agent-03-guide-and-timer");
      return {
        ok:
          state.surfaces.length === 2 &&
          sameRect(rect("guide"), placed([0, 0, 0.6, 1], state.viewport)) &&
          sameRect(rect("timer"), placed([0.6, 0, 0.4, 1], state.viewport)) &&
          ticks >= 2 &&
          clock === reading,
        seen: `guide at ${rounded(rect("guide"))}, timer at ${rounded(rect("timer"))}, clock reading ${clock} after ${ticks} ticks`,
      };
    },
  );

  await report.attempt(
    "moving the guide did not write it again",
    "the guide still the same frame, with one open and one finish in all",
    async () => {
      const ops = await opsFor(page, "guide");
      const count = (name) => ops.filter((op) => op.op === name).length;
      const frame = await finishedFrame(page, "guide", FINISHED);
      const steps = await frame.evaluate(() => document.querySelectorAll("li").length);
      return {
        ok: count("open") === 1 && count("finish_html") === 1 && count("set_content") === 0 && count("place") === 1 && steps === 5,
        seen: `${count("open")} open, ${count("finish_html")} finish, ${count("set_content")} replacements, ${count("place")} move, ${steps} steps still shown`,
      };
    },
  );
}

let example;
let url;
let browser;
try {
  example = startExample(exampleBinary());
  // Waited for here, so that an example that exits instead of serving is caught as one that
  // could not be started.
  url = await example.url;
  const { chromium } = await loadPlaywright();
  browser = await launch(chromium);
} catch (error) {
  console.error(`Nothing was checked: ${error.message}`);
  await example?.stop();
  process.exit(2);
}

const artifacts = artifactsDirectory();
const report = new Report();
/** @type {string[]} */
const errors = [];
const shot = async (page, name) => {
  await page.screenshot({ path: join(artifacts, `${name}.png`) });
};

try {
  const context = await newContext(browser, errors);
  try {
    await check(context, report, url, shot);
  } catch (error) {
    report.check("the check ran to its end", {
      ok: false,
      expected: "every step to complete",
      seen: error.stack,
    });
    for (const [index, page] of context.pages().entries()) {
      await shot(page, `agent-failed-${index}`).catch(() => {});
    }
  } finally {
    await context.close();
  }
  report.check("the runtime was still running when the checks were done", {
    ok: example.exitCode() === null,
    expected: "the example still running",
    seen: example.exitCode() === null ? "still running" : `exited with code ${example.exitCode()}`,
  });
  report.check("no page or surface threw an error that nothing caught", {
    ok: errors.length === 0,
    expected: "no uncaught error",
    seen: errors.length === 0 ? "no uncaught error" : errors.join(" | "),
  });
} finally {
  await browser.close();
  await example.stop();
}

console.log(`\nscreenshots: ${artifacts}`);
process.exit(report.conclude() ? 0 : 1);
