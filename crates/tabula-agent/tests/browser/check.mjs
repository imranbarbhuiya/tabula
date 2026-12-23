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
  until,
} from "../../../tabula-shell/tests/browser/harness.mjs";
import {
  frameAfter,
  framesOver,
  near,
  newContext,
  onlyFrame,
  openShell,
  opsFor,
  placed,
  rounded,
  sameRect,
  shownFrame,
  snapshot,
  stagePlacement,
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
  let printed = "";
  const url = new Promise((resolved, rejected) => {
    const timer = setTimeout(
      () => rejected(new Error(`waited ${PATIENCE_MS} ms for the example to print "shell: <url>"`)),
      PATIENCE_MS,
    );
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
    /** What each writer was told about where its surface sits, in the order they were asked. */
    placesTold: () =>
      printed
        .split("\n")
        .filter((line) => line.startsWith("writer: "))
        .map((line) => line.slice("writer: ".length)),
    /** What was new to the front model in each request, in the order they were made. */
    frontTold: () =>
      printed
        .split("\n")
        .filter((line) => line.startsWith("front: "))
        .map((line) => JSON.parse(line.slice("front: ".length))),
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
 * @param {ReturnType<typeof startExample>} example
 * @param {(page: import("playwright").Page, name: string) => Promise<void>} shot
 */
async function check(context, report, url, example, shot) {
  const page = await openShell(context, url);
  await page.evaluate(logCaptions);

  const blank = await snapshot(page);
  report.check("the screen starts blank, with the input to type into", {
    ok: blank.surfaces.length === 0 && blank.hasInput,
    expected: "no surfaces and the text input",
    seen: `${blank.surfaces.length} surfaces, input present: ${blank.hasInput}`,
  });
  report.check(
    "the stage starts at the top-left corner, spans the viewport and ends above the text input",
    stagePlacement(blank),
  );
  /** A shape as a writer is told it: by how much longer its longer side is. */
  const inWords = (aspect) =>
    aspect < 1
      ? `about ${(1 / aspect).toFixed(1)} times as tall as it is wide`
      : `about ${aspect.toFixed(1)} times as wide as it is tall`;
  /** The shape that a share of the stage has. */
  const shape = (w, h) => inWords((w * blank.stage[0]) / (h * blank.stage[1]));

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
    "five steps, the load events run, no backticks, the surface filling the stage",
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
          sameRect(guide.rect, placed([0, 0, 1, 1], state.stage)),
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

  // --- a second line: rearranged, a second document, and the first one fitted -------------------
  const firstGuide = await onlyFrame(page, "guide");
  const stepsHeight = (frame) => frame.evaluate(() => document.querySelector("ol").getBoundingClientRect().height);
  const heightBefore = await stepsHeight(firstGuide.frame);
  /** The guide as it was written again for its new shape, once that is finished. */
  const fittedGuide = async () => {
    const fitted = await frameAfter(page, "guide", firstGuide.serial);
    await fitted.frame.waitForFunction((want) => document.body?.dataset.finished === want, FINISHED);
    return fitted;
  };
  await typeLine(page, "and a timer for the steeping");
  await report.attempt(
    "a second line moves the guide aside and writes a timer next to it, which runs by itself",
    "the guide on the left 60%, the timer on the right 40%, its clock counting down",
    async () => {
      await said(page, "model", "The timer is running.");
      const timer = await finishedFrame(page, "timer", "load");
      await fittedGuide();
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
          sameRect(rect("guide"), placed([0, 0, 0.6, 1], state.stage)) &&
          sameRect(rect("timer"), placed([0.6, 0, 0.4, 1], state.stage)) &&
          ticks >= 2 &&
          clock === reading,
        seen: `guide at ${rounded(rect("guide"))}, timer at ${rounded(rect("timer"))}, clock reading ${clock} after ${ticks} ticks`,
      };
    },
  );

  await report.attempt(
    "each writer was told the shape its surface has on this page, not that of a 16:9 screen",
    `the guide ${shape(1, 1)} and then ${shape(0.6, 1)}, the timer ${shape(0.4, 1)}`,
    async () => {
      const told = await until("all three writers to be asked", () =>
        example.placesTold().length >= 3 ? example.placesTold() : undefined,
      );
      const says = (place, wanted) => place.includes(wanted);
      // The guide's second writer and the timer's are asked in the same turn.
      const afterwards = told.slice(1);
      return {
        ok:
          told.length === 3 &&
          says(told[0], shape(1, 1)) &&
          afterwards.some((place) => place.includes("60% of the screen's width") && says(place, shape(0.6, 1))) &&
          afterwards.some((place) => place.includes("40% of the screen's width") && says(place, shape(0.4, 1))) &&
          told.every((place) => !place.includes("16:9")) &&
          shape(1, 1) !== inWords(16 / 9),
        seen: told.join(" | "),
      };
    },
  );

  await report.attempt(
    "the guide, given a new shape by the move, is written again in place to fit it",
    "one move, then one replacement that arrives with its first html and is finished, in a fresh frame, with one frame visible at every moment and the same five steps, spread further down",
    async () => {
      const fitted = await fittedGuide();
      const ops = await opsFor(page, "guide");
      const count = (name) => ops.filter((op) => op.op === name).length;
      const moved = ops.findIndex((op) => op.op === "place");
      const replaced = ops.findIndex((op) => op.op === "set_content");
      // Until the replacement the surface was told nothing after the move, so it kept
      // showing the document it had, and the replacement came with something to show.
      const keptUntilReplaced = moved !== -1 && replaced === moved + 1;
      const arrivedWritten =
        ops[replaced]?.content.streaming === true && ops[replaced]?.content.html.length > 0;
      const held = (await framesOver(page, "guide")).filter((entry) => entry.frames.length > 0);
      const alwaysOne = held.every((entry) => entry.frames.filter((frame) => !frame.unseen).length === 1);
      const overlapped = held.some((entry) => entry.frames.length === 2);
      const document = await fitted.frame.evaluate(() => ({
        state: document.readyState,
        fitted: document.body.dataset.fitted ?? null,
        steps: document.querySelectorAll("li").length,
        width: innerWidth,
      }));
      const heightAfter = await stepsHeight(fitted.frame);
      const state = await snapshot(page);
      const guide = state.surfaces.find((surface) => surface.id === "guide");
      return {
        ok:
          count("open") === 1 &&
          count("place") === 1 &&
          count("set_content") === 1 &&
          count("finish_html") === 2 &&
          ops.at(-1).op === "finish_html" &&
          keptUntilReplaced &&
          arrivedWritten &&
          fitted.serial !== firstGuide.serial &&
          guide.frames === 1 &&
          alwaysOne &&
          overlapped &&
          document.state === "complete" &&
          document.fitted === "true" &&
          document.steps === 5 &&
          heightAfter > heightBefore &&
          near(document.width, 0.6 * state.stage[0]),
        seen: [
          `${count("open")} open, ${count("place")} move, ${count("set_content")} replacement, ${count("finish_html")} finishes, the last op being ${ops.at(-1)?.op}`,
          `the replacement followed the move directly: ${keptUntilReplaced}, with html and still open: ${arrivedWritten}`,
          `a fresh frame: ${fitted.serial !== firstGuide.serial}, the only one left: ${guide.frames === 1}`,
          `across ${held.length} states of the surface exactly one frame was visible: ${alwaysOne}, old and new overlapped: ${overlapped}`,
          `${document.state}, marked as fitted: ${document.fitted}, ${document.steps} steps, ${Math.round(heightBefore)} px tall before and ${Math.round(heightAfter)} px now, viewport ${document.width} wide`,
        ].join("; "),
      };
    },
  );

  // --- pointing at a step, and a line about it -------------------------------------------------
  const STEP = "Warm the pot, then pour that water away.";
  const fitted = await fittedGuide();
  /** Where the step's words are on the page. */
  const stepOnPage = async (frame) => {
    const [left, top, width, height] = await frame.evaluate((step) => {
      const item = [...document.querySelectorAll("li")].find((candidate) => candidate.textContent === step);
      const range = document.createRange();
      range.selectNodeContents(item);
      const rect = range.getBoundingClientRect();
      return [rect.left, rect.top, rect.width, rect.height];
    }, STEP);
    const [x, y] = (await snapshot(page)).surfaces.find((surface) => surface.id === "guide").rect;
    return [x + left, y + top, width, height];
  };
  /** The highlight on the page once it is fully drawn, with its edge taken off. */
  const marked = async (by) => {
    const drawn = await page.waitForFunction((who) => {
      const mark = document.querySelector(`.highlight[data-by="${who}"]`);
      return mark && Number(getComputedStyle(mark).opacity) > 0.95 ? mark : null;
    }, by);
    return drawn.evaluate((mark) => {
      const reach = Number.parseFloat(getComputedStyle(mark).paddingLeft);
      const parent = mark.parentElement.getBoundingClientRect();
      return {
        surface: mark.parentElement.dataset.surface,
        rect: [
          parent.left + mark.offsetLeft + reach,
          parent.top + mark.offsetTop + reach,
          mark.offsetWidth - 2 * reach,
          mark.offsetHeight - 2 * reach,
        ],
      };
    });
  };
  /** Whether a mark is around the step: its words, and the number that stands before them. */
  const isAround = (mark, [left, top, width, height]) =>
    mark.surface === "guide" &&
    near(mark.rect[1], top, 1.5) &&
    near(mark.rect[3], height, 1.5) &&
    mark.rect[0] < left &&
    mark.rect[0] > left - 60 &&
    near(mark.rect[0] + mark.rect[2], left + width, 1.5);

  await said(page, "model", "The timer is running.");
  const requestsBefore = example.frontTold().length;
  await report.attempt(
    "a click on a step marks it, and the front model is not asked anything for it",
    "a highlight around the step, and no request in the second and a half after the click",
    async () => {
      const step = await stepOnPage(fitted.frame);
      await page.mouse.click(step[0] + step[2] / 2, step[1] + step[3] / 2);
      const mark = await marked("user");
      await shot(page, "agent-03b-pointed-at-a-step");
      await new Promise((resolved) => setTimeout(resolved, 1500));
      const asked = example.frontTold().length - requestsBefore;
      return {
        ok: isAround(mark, step) && asked === 0,
        seen: `the step at ${rounded(step)}, the highlight at ${rounded(mark.rect)}; requests since: ${asked}`,
      };
    },
  );

  await report.attempt(
    "the line typed next, without a click on the input, reaches the front model together with what was clicked",
    "one request that names the step and then says the line, and a caption of the line alone",
    async () => {
      await page.keyboard.type("make this one green");
      await page.keyboard.press("Enter");
      await said(page, "user", "make this one green");
      const told = await until("the front model to be asked", () => example.frontTold()[requestsBefore]);
      const pattern =
        /^<pointing>Just before saying this, the person pointed at list item "(.+)" \(element \d+ on surface `guide`\), at x 0\.\d\d, y 0\.\d\d of the screen\.<\/pointing>\nmake this one green$/;
      return { ok: pattern.exec(told)?.[1] === STEP, seen: JSON.stringify(told) };
    },
  );

  await report.attempt(
    "the model points the same step out by its number, and the writer changes that step and no other",
    "the model's highlight around the step, then a new guide in which only that step is green, still fitted and with five steps",
    async () => {
      const step = await stepOnPage(fitted.frame);
      const mark = await marked("model");
      await shot(page, "agent-03c-this-one");
      await said(page, "model", "Green now.");
      const changed = await frameAfter(page, "guide", fitted.serial);
      await changed.frame.waitForFunction((want) => document.body?.dataset.finished === want, FINISHED);
      const steps = await changed.frame.evaluate(() =>
        [...document.querySelectorAll("li")].map((item) => [item.textContent, getComputedStyle(item).color]),
      );
      const kept = await changed.frame.evaluate(() => document.body.dataset.fitted ?? null);
      const green = steps.filter(([, color]) => color === "rgb(110, 231, 183)").map(([text]) => text);
      await shot(page, "agent-03d-green-step");
      return {
        ok: isAround(mark, step) && steps.length === 5 && green.length === 1 && green[0] === STEP && kept === "true",
        seen: `the model's highlight at ${rounded(mark.rect)} for the step at ${rounded(step)}; of ${steps.length} steps in green: ${green.join(" | ")}; still the fitted guide: ${kept}`,
      };
    },
  );

  // --- a third line, which the canned model has no answer to: the session fails ---------------
  const LOST = "I can't reach the model I think with, so I can't answer. Start me again once that is fixed.";
  await typeLine(page, "and one thing more");
  await report.attempt(
    "when the session fails the page says so, takes the input away and keeps the screen",
    "the message standing, no input, the stage the whole viewport, and both surfaces still shown",
    async () => {
      await page.waitForFunction(() => !document.getElementById("standing").hidden);
      await page.waitForFunction(() => document.getElementById("text-line") === null);
      const state = await snapshot(page);
      const placement = stagePlacement(state);
      await shot(page, "agent-04-session-lost");
      return {
        ok: state.standing === LOST && !state.hasInput && placement.ok && state.surfaces.length === 2,
        seen: `standing: ${JSON.stringify(state.standing)}; input present: ${state.hasInput}; ${placement.seen}; ${state.surfaces.length} surfaces`,
      };
    },
  );

  await report.attempt(
    "the page still says so when every caption has faded and gone",
    "the same message at full opacity, with no caption left on screen",
    async () => {
      await page.waitForFunction(() => document.querySelectorAll("#captions .caption").length === 0);
      const state = await snapshot(page);
      const opacity = await page.evaluate(() => getComputedStyle(document.getElementById("standing")).opacity);
      return {
        ok: state.standing === LOST && opacity === "1" && state.captions.length === 0,
        seen: `standing: ${JSON.stringify(state.standing)} at opacity ${opacity}, ${state.captions.length} captions`,
      };
    },
  );

  await report.attempt(
    "a page opened after the session failed is told as well, and is offered no input",
    "the message standing, no input, and both surfaces, the guide as it was fitted",
    async () => {
      const late = await openShell(context, url);
      await late.waitForFunction(() => !document.getElementById("standing").hidden);
      const guide = await finishedFrame(late, "guide", FINISHED);
      const fitted = await guide.evaluate(() => document.body.dataset.fitted ?? null);
      const state = await snapshot(late);
      const placement = stagePlacement(state);
      await shot(late, "agent-05-opened-afterwards");
      await late.close();
      return {
        ok: state.standing === LOST && !state.hasInput && placement.ok && state.surfaces.length === 2 && fitted === "true",
        seen: `standing: ${JSON.stringify(state.standing)}; input present: ${state.hasInput}; ${placement.seen}; ${state.surfaces.length} surfaces; the guide marked as fitted: ${fitted}`,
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
    await check(context, report, url, example, shot);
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
