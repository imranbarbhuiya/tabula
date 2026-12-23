// Walks through the demo's scene one step at a time, with the real server on the other end of
// the socket, and checks what the page shows at each step.
import { Demo } from "./demo.mjs";
import { until } from "./harness.mjs";
import {
  animationFrames,
  connected,
  documentState,
  frameAfter,
  framesOver,
  onlyFrame,
  openShell,
  opsFor,
  placed,
  realmOf,
  rounded,
  sameRect,
  settle,
  shownFrame,
  snapshot,
  stagePlacement,
  near,
} from "./shell.mjs";

/** What a finished guide must say ran, in the order a browser runs them. */
const FINISHED = "module script, DOMContentLoaded, load";

/** Where the guide's text ends when the demo stops writing in the middle of it. */
const LAST_BEFORE_THE_PAUSE = "Warm the pot, then pour that water away.";

/** Waits until a guide's frame has taken in everything that was written before the pause. */
function writtenUpToThePause(frame) {
  return frame.waitForFunction((text) => document.body?.innerText.includes(text), LAST_BEFORE_THE_PAUSE);
}

const FULL = [0, 0, 1, 1];
const TIMER_FIRST = [0.62, 0.08, 0.34, 0.4];
const TIMER_FINAL = [0.7, 0.5, 0.26, 0.38];

/** Keeps every state the captions go through, so a check need not catch them in passing. */
function logCaptions() {
  window.__captions = [];
  const root = document.getElementById("captions");
  new MutationObserver(() => {
    const lines = [...root.querySelectorAll(".caption")];
    const of = (speaker) => lines.filter((line) => line.dataset.speaker === speaker).map((line) => line.textContent);
    window.__captions.push({ user: of("user"), model: of("model") });
  }).observe(root, { childList: true, subtree: true, characterData: true });
}

/**
 * Closes a page's socket from the page's side and waits until it is connected again and has
 * been sent a scene, which is the first thing a new connection brings. Returns how many
 * messages of each type the new connection brought.
 */
async function reconnect(page, revision) {
  const before = await page.evaluate(() => {
    window.__sockets.at(-1).close();
    return window.__messages.length;
  });
  await page.waitForFunction(
    (count) => window.__messages.slice(count).some(({ message }) => message.type === "scene"),
    before,
  );
  await connected(page);
  await settle(page, revision);
  await animationFrames(page);
  return page.evaluate((count) => {
    const brought = {};
    for (const { message } of window.__messages.slice(count)) brought[message.type] = (brought[message.type] ?? 0) + 1;
    return brought;
  }, before);
}

/** @param {import("./check.mjs").Run} run */
export async function walk({ context, report, binary, shot }) {
  let demo = new Demo(binary);
  try {
    const url = await demo.url();
    const page = await openShell(context, url);
    const navigations = [];
    page.on("framenavigated", (frame) => navigations.push(frame));
    await page.evaluate(logCaptions);
    const pageRealm = await realmOf(page);
    // A second page from the start, which will lose its connection twice along the way.
    const companion = await openShell(context, url);

    // --- a blank start ---------------------------------------------------------------------
    {
      await demo.reach("clearing");
      const state = await snapshot(page);
      const background = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
      report.check("the page starts blank and dark, with the text input because the demo is in text mode", {
        ok: state.surfaces.length === 0 && state.hasInput && background === "rgb(8, 9, 11)",
        expected: "no surfaces, the input, background rgb(8, 9, 11)",
        seen: `${state.surfaces.length} surfaces, input present: ${state.hasInput}, background ${background}`,
      });
      report.check(
        "in text mode the stage starts at the top-left corner, spans the viewport and ends above the text input",
        stagePlacement(state),
      );
      await shot(page, "01-blank");
    }

    // --- captions --------------------------------------------------------------------------
    {
      await demo.take("clearing");
      await demo.reach("streaming the guide");
      const said = "Here is a short guide. I am writing it now.";
      await page.waitForFunction((text) => window.__captions.some((entry) => entry.model.includes(text)), said);
      await shot(page, "02-captions");
      const log = await page.evaluate(() => window.__captions);
      const userTexts = [...new Set(log.flatMap((entry) => entry.user))];
      const growing = userTexts.every((text, index) => index === 0 || text.startsWith(userTexts[index - 1]));
      const oneEach = log.every((entry) => entry.user.length <= 1 && entry.model.length <= 1);
      report.check("captions appear, and each fragment replaces the last from the same speaker", {
        ok: userTexts.length >= 4 && growing && oneEach && userTexts.at(-1) === "How do I make a proper pot of tea?",
        expected: "at least 4 successive user texts, each continuing the last, ending in the whole sentence, one line per speaker",
        seen: `${userTexts.length} successive user texts, each continuing the last: ${growing}, last "${userTexts.at(-1)}", one line per speaker at all times: ${oneEach}`,
      });
      const together = log.find((entry) => entry.user.length === 1 && entry.model.length === 1);
      report.check("both speakers' lines are on screen together", {
        ok: together !== undefined,
        expected: "a moment with one line of each speaker",
        seen: together ? `user: "${together.user[0]}" with model: "${together.model[0]}"` : "never both at once",
      });
    }

    // --- a document that is written while it is shown ---------------------------------------
    await demo.take("streaming the guide");
    const guide = await shownFrame(page, "guide");
    const guideRealm = await realmOf(guide.frame);
    await settle(page, await demo.reach("pausing mid-document"));
    await writtenUpToThePause(guide.frame);
    const paused = await documentState(guide.frame);
    await shot(page, "03-paused-mid-document");

    await demo.take("pausing mid-document");
    const resumingAt = await demo.reach("continuing the guide");
    const stillPaused = await documentState(guide.frame);
    // A page that joins while the model is silent mid-document.
    const late = await openShell(context, url);
    await settle(late, resumingAt);

    // --- losing the connection in the middle of a stream -------------------------------------
    {
      await settle(companion, resumingAt);
      const before = await shownFrame(companion, "guide");
      await writtenUpToThePause(before.frame);
      const realm = await realmOf(before.frame);
      const written = await documentState(before.frame);
      const framesBefore = (await framesOver(companion, "guide")).length;

      const brought = await reconnect(companion, resumingAt);
      const after = await shownFrame(companion, "guide");
      const framesAfter = (await framesOver(companion, "guide")).length;
      const same = {
        element: after.serial === before.serial,
        realm: (await realmOf(after.frame)) === realm,
        document: (await documentState(after.frame)).html === written.html,
        frames: framesAfter === framesBefore,
      };
      report.check("a page that reconnects in the middle of a stream keeps its frame, its document and its scripts", {
        ok: brought.scene === 1 && brought.ops > 0 && Object.values(same).every(Boolean),
        expected: "a scene and the ops since on the new connection, and the same element, realm and document, with no frame added or removed",
        seen: [
          `the new connection brought ${JSON.stringify(brought)}`,
          `same element: ${same.element}, same realm: ${same.realm}, same document: ${same.document}, no change of frames: ${same.frames}`,
        ].join("; "),
      });
    }

    await demo.take("continuing the guide");
    await settle(page, await demo.reach("guide streamed"));
    await demo.take("guide streamed");
    await demo.reach("finishing the guide");
    const idle = await documentState(guide.frame);
    await shot(page, "04-streamed-not-finished");

    await demo.take("finishing the guide");
    const finishedInTime = await guide.frame
      .waitForFunction((want) => document.body.dataset.finished === want, FINISHED)
      .then(() => true, () => false);
    const done = await documentState(guide.frame);
    await shot(page, "05-guide-finished");
    const timerAt = await demo.reach("opening the timer");
    await settle(page, timerAt);
    const settled = await documentState(guide.frame);

    {
      const guideOps = await opsFor(page, "guide");
      const appends = guideOps.filter((op) => op.op === "append_html");
      const finishes = guideOps.filter((op) => op.op === "finish_html");
      const finishAt = finishes[0]?.at ?? Infinity;
      const timeline = await guide.frame.evaluate(() => window.__timeline);
      const streamed = timeline.filter((entry) => entry.at < finishAt);
      const lengths = streamed.map((entry) => entry.length);
      const distinct = new Set(lengths).size;
      const growing = lengths.every((length, index) => index === 0 || length >= lengths[index - 1]);
      report.check("part of the document is visible before the stream finishes", {
        ok: distinct >= 8 && growing && lengths[0] < lengths.at(-1) && paused.items === 2,
        expected: "at least 8 distinct text lengths before finish_html, never shrinking, and 2 of the 5 steps on screen during the pause",
        seen: [
          `${distinct} distinct text lengths from ${lengths[0]} to ${lengths.at(-1)}, never shrinking: ${growing}`,
          `${paused.items} of 5 steps on screen during the pause`,
        ].join("; "),
      });

      let pause = 0;
      appends.forEach((op, index) => {
        if (index > 0) pause = Math.max(pause, op.at - appends[index - 1].at);
      });
      report.check("a three second pause mid-document leaves the document open, and it then continues", {
        ok:
          pause >= 2800 &&
          paused.state === "loading" &&
          paused.finished === null &&
          stillPaused.html === paused.html &&
          stillPaused.state === "loading" &&
          done.items === 5,
        expected: "no html for at least 2800 ms, the document open and unchanged across it, then all 5 steps",
        seen: [
          `no html for ${pause} ms`,
          `readyState ${paused.state} before and ${stillPaused.state} after, events run: ${stillPaused.finished ?? "none"}, unchanged across it: ${stillPaused.html === paused.html}`,
          `${done.items} steps at the end`,
        ].join("; "),
      });

      const now = await shownFrame(page, "guide");
      const frames = await framesOver(page, "guide");
      const held = frames.filter((entry) => entry.frames.length > 0);
      const loads = navigations.filter((frame) => frame === guide.frame).length;
      const sameRealm = (await realmOf(guide.frame)) === guideRealm;
      report.check("the whole stream, pause included, stays in one frame with no rebuild and no script restart", {
        ok: now.serial === guide.serial && sameRealm && loads === 1 && held.length === 1 && held[0].frames.length === 1,
        expected: "the same element and realm throughout, one load of the frame, and never a second frame in the surface",
        seen: `same element: ${now.serial === guide.serial}, same realm: ${sameRealm}, loads of the frame: ${loads}, changes to the surface's frames since it opened: ${held.length - 1}`,
      });
      const { sandbox } = (await snapshot(page)).surfaces[0];
      report.check("the surface frame is sandboxed to scripts only", {
        ok: sandbox === "allow-scripts",
        expected: 'sandbox="allow-scripts"',
        seen: `sandbox="${sandbox}"`,
      });

      const silence = finishAt - appends.at(-1).at;
      const early = streamed.filter((entry) => entry.state !== "loading" || entry.finished !== null);
      report.check("with no html arriving the document stays open until the scene finishes it", {
        ok: idle.state === "loading" && idle.finished === null && silence >= 2000 && early.length === 0,
        expected: "at least 2000 ms between the last chunk and finish_html, with the document loading and nothing run in them",
        seen: [
          `${silence} ms between the last chunk and finish_html`,
          `before finish_html: readyState ${idle.state}, events run: ${idle.finished ?? "none"}, states other than loading recorded: ${early.length}`,
        ].join("; "),
      });

      const ran = timeline.filter((entry) => entry.finished !== null);
      report.check("after finish_html the module script, DOMContentLoaded and load each run exactly once", {
        ok:
          finishedInTime &&
          finishes.length === 1 &&
          done.finished === FINISHED &&
          done.state === "complete" &&
          ran[0].at >= finishAt &&
          settled.finished === FINISHED &&
          settled.html === done.html,
        expected: `one finish_html, then "${FINISHED}" and readyState complete, unchanged by the time of the next step`,
        seen: [
          `${finishes.length} finish_html`,
          `ran, in order: ${done.finished}`,
          `readyState ${done.state}`,
          `first of them ${ran[0] ? ran[0].at - finishAt : "?"} ms after finish_html arrived`,
          `unchanged at the next step: ${settled.html === done.html}`,
        ].join("; "),
      });
    }

    // --- the page that joined mid-stream ------------------------------------------------------
    {
      await settle(late, timerAt);
      const lateGuide = await shownFrame(late, "guide");
      await lateGuide.frame
        .waitForFunction((want) => document.body?.dataset.finished === want, FINISHED)
        .catch(() => {});
      const lateDone = await documentState(lateGuide.frame);
      const start = await late.evaluate(() => {
        const { scene } = window.__messages.find(({ message }) => message.type === "scene").message;
        const ops = window.__messages.filter(({ message }) => message.type === "ops").flatMap(({ message }) => message.ops);
        const opened =
          scene.surfaces.find((surface) => surface.id === "guide") ??
          ops.find((op) => op.op === "open" && op.surface.id === "guide")?.surface;
        return {
          fromScene: scene.surfaces.some((surface) => surface.id === "guide"),
          streaming: opened?.content.streaming === true,
          appends: ops.filter((op) => op.op === "append_html" && op.id === "guide").length,
          finishes: ops.filter((op) => op.op === "finish_html" && op.id === "guide").length,
          frames: document.querySelectorAll('[data-surface="guide"] > iframe').length,
        };
      });
      report.check("a page that connects mid-stream ends with the same document as one connected from the start", {
        ok:
          start.streaming &&
          start.finishes === 1 &&
          start.frames === 1 &&
          lateDone.html === done.html &&
          lateDone.finished === FINISHED &&
          lateDone.state === "complete",
        expected: `the guide still streaming when it joined, one finish_html, one frame, and a document identical to the first page's, having run "${FINISHED}"`,
        seen: [
          `it was given the guide ${start.fromScene ? "in its first scene" : "as ops after an empty scene"}, streaming: ${start.streaming}, then ${start.appends} appends and ${start.finishes} finish_html`,
          `${start.frames} frame`,
          `identical to the first page's ${done.html.length} chars: ${lateDone.html === done.html}`,
          `ran: ${lateDone.finished}`,
        ].join("; "),
      });
      await late.close();
    }

    // --- losing the connection once the document is complete ---------------------------------
    {
      await settle(companion, timerAt);
      const before = await shownFrame(companion, "guide");
      await before.frame.waitForFunction((want) => document.body.dataset.finished === want, FINISHED).catch(() => {});
      const realm = await realmOf(before.frame);
      const brought = await reconnect(companion, timerAt);
      const after = await shownFrame(companion, "guide");
      const state = await documentState(after.frame);
      const sameRealm = (await realmOf(after.frame)) === realm;
      report.check("a page that reconnects after finish_html keeps the finished document, and nothing in it runs again", {
        ok: brought.scene === 1 && after.serial === before.serial && sameRealm && state.finished === FINISHED && state.html === done.html,
        expected: `a scene on the new connection, and the same element and realm, still saying "${FINISHED}", identical to the first page's document`,
        seen: [
          `the new connection brought ${JSON.stringify(brought)}`,
          `same element: ${after.serial === before.serial}, same realm: ${sameRealm}, ran: ${state.finished}, identical to the first page's: ${state.html === done.html}`,
        ].join("; "),
      });
      await companion.close();
    }

    // --- a second surface: geometry, a document given whole, scripts --------------------------
    await demo.take("opening the timer");
    const timer = await shownFrame(page, "timer");
    {
      const state = await snapshot(page);
      const [guideBox, timerBox] = state.surfaces;
      const wanted = placed(TIMER_FIRST, state.stage);
      report.check("at 1280x720 the frames sit where their placements say", {
        ok:
          guideBox.id === "guide" &&
          timerBox.id === "timer" &&
          sameRect(guideBox.rect, placed(FULL, state.stage)) &&
          sameRect(timerBox.rect, wanted) &&
          sameRect(timerBox.frameRect, wanted),
        expected: `guide ${rounded(placed(FULL, state.stage))}, timer box and frame ${rounded(wanted)}`,
        seen: `guide ${rounded(guideBox.rect)}, timer box ${rounded(timerBox.rect)}, frame ${rounded(timerBox.frameRect)}`,
      });
    }
    {
      await timer.frame.waitForFunction(() => document.body?.dataset.loaded !== undefined).catch(() => {});
      const whole = await timer.frame.evaluate(() => ({ state: document.readyState, loaded: document.body.dataset.loaded }));
      const timerOps = await opsFor(page, "timer");
      report.check("a document given whole is closed without waiting for anything more", {
        ok: whole.state === "complete" && whole.loaded !== undefined && timerOps.length === 1 && timerOps[0].surface.content.streaming === undefined,
        expected: "readyState complete and the load event fired, after a single open op with no streaming flag",
        seen: [
          `readyState ${whole.state}, load fired ${whole.loaded} ms after its frame was created`,
          `the page was sent ${timerOps.length} op for it, streaming: ${timerOps[0]?.surface?.content.streaming}`,
        ].join("; "),
      });
    }
    await timer.frame.waitForFunction(() => Number(document.body.dataset.ticks) >= 2);
    await shot(page, "06-timer-open");
    {
      const ticking = await timer.frame.evaluate(() => ({
        ticks: Number(document.body.dataset.ticks),
        clock: document.getElementById("clock").textContent,
      }));
      report.check("a script inside a surface runs", {
        ok: ticking.ticks >= 2 && ticking.clock !== "05:00",
        expected: "at least 2 ticks and a clock that has moved off 05:00",
        seen: `ticks=${ticking.ticks} clock=${ticking.clock}`,
      });

      await timer.frame.waitForFunction(() => document.body.dataset.socket !== "pending").catch(() => {});
      const own = await timer.frame.evaluate(() => ({ page: document.body.dataset.page, socket: document.body.dataset.socket }));
      report.check("the demo's own probe inside the timer finds the shell page and the socket out of reach", {
        ok: own.page === "blocked" && own.socket === "blocked",
        expected: { page: "blocked", socket: "blocked" },
        seen: own,
      });

      // Asked here, where the page's socket is the real one and so is a surface's attempt at it.
      const reached = await timer.frame.evaluate(async (socketUrl) => {
        const socket = await new Promise((resolved) => {
          try {
            const ws = new WebSocket(socketUrl);
            ws.onopen = () => resolved("reached");
            ws.onerror = () => resolved("error event");
          } catch (error) {
            resolved(error.name);
          }
        });
        return { socket, fetch: await fetch("/").then(() => "reached", (error) => error.name) };
      }, `ws://${new URL(url).host}/ws`);
      report.check("from inside a surface the shell's socket and its server are out of reach", {
        ok: reached.socket !== "reached" && reached.fetch !== "reached",
        expected: "neither the WebSocket nor fetch to get through",
        seen: `WebSocket: ${reached.socket}, fetch: ${reached.fetch}`,
      });
    }

    // --- place ---------------------------------------------------------------------------------
    await demo.take("moving the timer");
    await settle(page, await demo.reach("timer moved"));
    {
      const state = await snapshot(page);
      const timerBox = state.surfaces.find((surface) => surface.id === "timer");
      const wanted = placed(TIMER_FINAL, state.stage);
      report.check("place moves the frame without recreating it", {
        ok: sameRect(timerBox.rect, wanted) && timerBox.serial === timer.serial,
        expected: `timer at ${rounded(wanted)}, in the element it was opened in`,
        seen: `timer at ${rounded(timerBox.rect)}, same element: ${timerBox.serial === timer.serial}`,
      });
      await shot(page, "07-timer-moved");
    }

    // --- raise ---------------------------------------------------------------------------------
    {
      const topmostOverTimer = () =>
        page.evaluate(() => {
          const rect = document.querySelector('[data-surface="timer"]').getBoundingClientRect();
          const hit = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2);
          return hit?.closest("[data-surface]")?.dataset.surface ?? hit?.tagName;
        });
      const above = (upper, lower) =>
        page.waitForFunction(
          ([over, under]) => {
            const z = (id) => Number(getComputedStyle(document.querySelector(`[data-surface="${id}"]`)).zIndex);
            return z(over) > z(under);
          },
          [upper, lower],
        );
      await demo.take("timer moved");
      await demo.reach("raising the guide");
      const before = await topmostOverTimer();
      await demo.take("raising the guide");
      await above("guide", "timer");
      const raised = await topmostOverTimer();
      await shot(page, "08-guide-raised");
      await demo.take("raising the timer");
      await above("timer", "guide");
      const restored = await topmostOverTimer();
      await shot(page, "09-timer-raised");
      report.check("raise changes which surface is on top", {
        ok: before === "timer" && raised === "guide" && restored === "timer",
        expected: "topmost over the timer's box: timer → guide → timer",
        seen: `topmost over the timer's box: ${before} → ${raised} → ${restored}`,
      });

      const state = await snapshot(page);
      const serials = Object.fromEntries(state.surfaces.map((surface) => [surface.id, surface.serial]));
      const ticks = await timer.frame.evaluate(() => Number(document.body.dataset.ticks));
      report.check("raising keeps both frames and their scripts alive", {
        ok: serials.guide === guide.serial && serials.timer === timer.serial && ticks >= 8,
        expected: "both surfaces in the elements they were opened in, and a timer that has ticked at least 8 times",
        seen: [
          `guide in its first element: ${serials.guide === guide.serial}, timer in its first element: ${serials.timer === timer.serial}`,
          `timer ticks=${ticks}`,
        ].join("; "),
      });
    }

    // --- title, focus, a client surface ----------------------------------------------------------
    await demo.take("retitling and focusing the timer");
    await page.waitForFunction(() => document.querySelector('[data-surface="timer"] > iframe').title === "Tea timer");
    {
      const state = await snapshot(page);
      const { title } = state.surfaces.find((surface) => surface.id === "timer");
      report.check("set_title names the frame without drawing a title bar, and focus moves to the surface", {
        ok: title === "Tea timer" && state.active === "timer",
        expected: 'title "Tea timer", active element: timer',
        seen: `title "${title}", active element: ${state.active}`,
      });
    }
    await demo.take("opening a client surface");
    await page.waitForFunction(() => document.activeElement?.id === "text-line");
    {
      const state = await snapshot(page);
      const drawn = state.surfaces.map((surface) => surface.id).join(", ");
      report.check("a client surface draws nothing, and clearing focus returns it to the input", {
        ok: drawn === "guide, timer" && state.active === "text-line",
        expected: "surfaces drawn: guide, timer; active element: text-line",
        seen: `surfaces drawn: ${drawn}; active element: ${state.active}`,
      });
    }

    // --- set_content with a whole document -------------------------------------------------------
    await demo.take("replacing the guide");
    const summary = await frameAfter(page, "guide", guide.serial);
    await summary.frame.waitForFunction(
      () => document.getElementById("loaded")?.textContent === "This page has finished loading.",
    );
    {
      const held = (await framesOver(page, "guide")).filter((entry) => entry.frames.length > 0);
      const alwaysOne = held.every((entry) => entry.frames.filter((frame) => !frame.unseen).length === 1);
      const overlapped = held.some((entry) => entry.frames.length === 2);
      const whole = await summary.frame.evaluate(() => ({
        heading: document.querySelector("h1").textContent,
        state: document.readyState,
        loaded: document.body.dataset.loaded,
      }));
      report.check("set_content replaces the document in a fresh frame with no blank moment", {
        ok: whole.heading === "In short" && alwaysOne && overlapped,
        expected: 'heading "In short", exactly one frame visible at every moment, old and new both present during the swap',
        seen: [
          `heading "${whole.heading}"`,
          `across ${held.length} states of the surface exactly one frame was visible: ${alwaysOne}`,
          `old and new overlapped: ${overlapped}`,
        ].join("; "),
      });
      report.check("a replacement given whole is closed without waiting for anything more", {
        ok: whole.state === "complete" && whole.loaded !== undefined,
        expected: "readyState complete and DOMContentLoaded fired",
        seen: `readyState ${whole.state}, DOMContentLoaded fired ${whole.loaded} ms after its frame was created`,
      });
      await shot(page, "10-guide-replaced");
    }

    // --- html for a complete document is refused by the scene -------------------------------------
    {
      const before = await snapshot(page);
      await demo.take("appending to the finished guide");
      const restreamAt = await demo.reach("writing the guide again as a stream");
      await settle(page, restreamAt);
      await animationFrames(summary.frame);
      const refusal = demo.lines.find((line) => line.includes("refused: "))?.split("refused: ")[1];
      const after = await snapshot(page);
      const ops = await opsFor(page, "guide");
      const sinceReplaced = ops.slice(ops.findLastIndex((op) => op.op === "set_content") + 1);
      const afterthought = await summary.frame.evaluate(() => document.getElementById("afterthought") !== null);
      const guideBox = after.surfaces.find((surface) => surface.id === "guide");
      report.check("append_html after the document is complete is refused by the scene, so the page never sees it", {
        ok:
          refusal?.includes("surface `guide` is not streaming") === true &&
          after.revision === before.revision &&
          sinceReplaced.length === 0 &&
          !afterthought &&
          guideBox.serial === summary.serial &&
          guideBox.frames === 1,
        expected: "the scene to refuse it as not streaming, and the page to stay at its revision with no op for the guide, in the same frame, unchanged",
        seen: [
          `the demo's scene answered "${refusal}"`,
          `page revision ${before.revision} → ${after.revision}`,
          `ops for the guide since it was replaced: ${sinceReplaced.length}`,
          `same frame: ${guideBox.serial === summary.serial}`,
          `the html is in the document: ${afterthought}`,
        ].join("; "),
      });
      await shot(page, "11-append-refused");
    }

    // --- set_content can begin a stream ------------------------------------------------------------
    {
      await demo.take("writing the guide again as a stream");
      const restream = await frameAfter(page, "guide", summary.serial);
      const read = () =>
        restream.frame.evaluate(() => ({
          state: document.readyState,
          note: document.getElementById("loaded").textContent,
          afterthought: document.getElementById("afterthought") !== null,
          text: document.body.innerText,
        }));
      await restream.frame.waitForFunction(() => document.getElementById("loaded") !== null);
      await demo.reach("adding the afterthought");
      const open = await read();
      await shot(page, "12-restream-open");
      await demo.take("adding the afterthought");
      await restream.frame.waitForFunction(() => document.getElementById("afterthought") !== null);
      await demo.reach("finishing the guide again");
      const grown = await read();
      await demo.take("finishing the guide again");
      await restream.frame
        .waitForFunction(() => document.getElementById("loaded").textContent === "This page has finished loading.")
        .catch(() => {});
      const closed = await read();
      const guideBox = (await snapshot(page)).surfaces.find((surface) => surface.id === "guide");
      report.check("set_content can start a new stream: it stays open, takes html in the same frame and completes on finish_html", {
        ok:
          open.state === "loading" &&
          open.note.startsWith("waiting") &&
          !open.afterthought &&
          grown.state === "loading" &&
          grown.afterthought &&
          grown.note.startsWith("waiting") &&
          closed.state === "complete" &&
          closed.text.includes("In short") &&
          closed.text.includes("a biscuit does no harm") &&
          guideBox.serial === restream.serial &&
          guideBox.frames === 1,
        expected: "loading and waiting until finish_html, with the appended html arriving in between, then complete, all in one frame",
        seen: [
          `given whole html with streaming true: ${open.state} ("${open.note}")`,
          `after append_html: ${grown.state}, html arrived: ${grown.afterthought}`,
          `after finish_html: ${closed.state} ("${closed.note}")`,
          `one frame throughout: ${guideBox.serial === restream.serial && guideBox.frames === 1}`,
        ].join("; "),
      });
      await shot(page, "13-restream-finished");
    }

    // --- the scene at rest: typing, another viewport, other pages ------------------------------------
    await demo.take("closing the client surface");
    const heldAt = await demo.reach("holding");
    await settle(page, heldAt);
    {
      await page.click("#text-line");
      await page.keyboard.type("hello tabula");
      await page.keyboard.press("Enter");
      const received = await until("the demo to print the typed line", () => demo.printed("text: hello tabula") || undefined).catch(() => false);
      await page
        .waitForFunction(() => document.querySelector('#captions .caption[data-speaker="user"]')?.textContent === "hello tabula")
        .catch(() => {});
      const state = await snapshot(page);
      const value = await page.inputValue("#text-line");
      const echoed = state.captions.some((line) => line.speaker === "user" && line.text === "hello tabula");
      report.check("a typed line reaches the server in text mode", {
        ok: received && value === "" && echoed,
        expected: "the server to print the line, the input to be cleared, and the line to come back as a caption",
        seen: `server printed the line: ${received}; input now "${value}"; echoed as a caption: ${echoed}`,
      });
      await shot(page, "14-text-line");
    }
    {
      const sockets = await page.evaluate(() => window.__sockets.length);
      const long = "x".repeat(70_000);
      await page.fill("#text-line", long);
      await page.keyboard.press("Enter");
      await page.waitForFunction(() => {
        const input = document.getElementById("text-line");
        return input.value === "" || input.getAttribute("aria-invalid") === "true";
      });
      await animationFrames(page);
      const refused = await page.evaluate(() => {
        const input = document.getElementById("text-line");
        return {
          kept: input.value.length,
          invalid: input.getAttribute("aria-invalid"),
          connected: document.documentElement.dataset.connected,
          sockets: window.__sockets.length,
        };
      });
      await shot(page, "14b-line-too-long");
      await page.fill("#text-line", "after the long one");
      const cleared = await page.getAttribute("#text-line", "aria-invalid");
      await page.keyboard.press("Enter");
      const next = await until("the demo to print the next line", () => demo.printed("text: after the long one") || undefined).catch(() => false);
      report.check("a typed line over the server's message limit is refused in the page, which keeps the line and the connection", {
        ok:
          refused.kept === long.length &&
          refused.invalid === "true" &&
          refused.connected === "true" &&
          refused.sockets === sockets &&
          cleared === null &&
          next &&
          !demo.printed("text: xxxx"),
        expected: [
          `all ${long.length} characters still in the input, marked invalid, on the same socket`,
          `the mark gone on the next edit, and the next line delivered`,
        ].join("; "),
        seen: [
          `${refused.kept} characters kept, aria-invalid=${refused.invalid}, connected=${refused.connected}, sockets opened since: ${refused.sockets - sockets}`,
          `mark after editing: ${cleared}`,
          `next line reached the server: ${next}`,
          `the long line reached the server: ${demo.printed("text: xxxx")}`,
        ].join("; "),
      });
    }
    const atRest = await snapshot(page);
    {
      await page.setViewportSize({ width: 1000, height: 800 });
      await page
        .waitForFunction(
          (width) => Math.abs(document.querySelector('[data-surface="timer"]').getBoundingClientRect().width - width) <= 1,
          TIMER_FINAL[2] * 1000,
        )
        .catch(() => {});
      const state = await snapshot(page);
      const wanted = placed(TIMER_FINAL, state.stage);
      const guideBox = state.surfaces.find((surface) => surface.id === "guide");
      const timerBox = state.surfaces.find((surface) => surface.id === "timer");
      const inner = await timer.frame.evaluate(() => [innerWidth, innerHeight]);
      report.check("after resizing to 1000x800 the frames follow their placements", {
        ok:
          state.viewport.join("x") === "1000x800" &&
          sameRect(guideBox.rect, placed(FULL, state.stage)) &&
          sameRect(timerBox.rect, wanted) &&
          near(inner[0], wanted[2]) &&
          near(inner[1], wanted[3]) &&
          timerBox.serial === timer.serial,
        expected: `guide ${rounded(placed(FULL, state.stage))}, timer ${rounded(wanted)} with a document viewport of the same size, in the same element`,
        seen: `guide ${rounded(guideBox.rect)}, timer ${rounded(timerBox.rect)}, timer document viewport ${inner.join("x")}, same element: ${timerBox.serial === timer.serial}`,
      });
      report.check("after resizing the stage still ends above the text input", stagePlacement(state));
      await shot(page, "15-resized-1000x800");
      await page.setViewportSize({ width: 1280, height: 720 });
      await page.waitForFunction(() => innerWidth === 1280);
    }
    {
      const second = await openShell(context, url);
      await settle(second, heldAt);
      const secondGuide = await onlyFrame(second, "guide");
      await secondGuide.frame.waitForFunction(() => document.readyState === "complete").catch(() => {});
      const text = await secondGuide.frame.evaluate(() => document.body.innerText);
      const shape = (state) => JSON.stringify(state.surfaces.map(({ id, z, rect, title }) => ({ id, z, rect, title })));
      const [mirror, first] = [await snapshot(second), await snapshot(page)];
      report.check("a second page connected later mirrors the same scene", {
        ok: shape(mirror) === shape(first) && mirror.revision === first.revision && text.includes("a biscuit does no harm"),
        expected: `revision ${first.revision}, the same surfaces, order, boxes and titles, and the guide's last html`,
        seen: [
          `revision ${mirror.revision}`,
          `same surfaces, order, boxes and titles: ${shape(mirror) === shape(first)}`,
          `the guide's last html is there: ${text.includes("a biscuit does no harm")}`,
        ].join("; "),
      });
      await second.close();
    }
    {
      const faded = await page
        .waitForFunction(() => document.querySelectorAll("#captions .caption").length === 0)
        .then(() => true, () => false);
      report.check("captions fade away after a while", {
        ok: faded,
        expected: "no caption left on screen",
        seen: faded ? "no caption left on screen" : `still showing ${(await snapshot(page)).captions.length}`,
      });
      await shot(page, "16-captions-faded");
    }

    // --- a message that never arrives ----------------------------------------------------------------
    {
      const lossy = await context.newPage();
      const warnings = [];
      lossy.on("console", (message) => warnings.push(message.text()));
      // Routing puts the check between every socket of this page and the server, the one the
      // timer's own probe opens included, so that one counts as a connection here too.
      let connections = 0;
      let dropped = 0;
      await lossy.routeWebSocket(/\/ws$/, (socket) => {
        connections += 1;
        const first = connections === 1;
        const server = socket.connectToServer();
        socket.onMessage((message) => server.send(message));
        server.onMessage((message) => {
          if (first && dropped === 0 && JSON.parse(message).type === "ops") {
            dropped += 1;
            return;
          }
          socket.send(message);
        });
      });
      await lossy.goto(url);
      await settle(lossy, heldAt).catch(() => {});
      const ids = (state) => state.surfaces.map((surface) => surface.id).join(", ");
      const [lossyState, trueState] = [await snapshot(lossy), await snapshot(page)];
      const warned = warnings.some((line) => line.includes("Lost track of the scene"));
      report.check("a page that misses a message notices the revision gap, reconnects and shows the right scene", {
        ok: dropped === 1 && connections >= 2 && warned && ids(lossyState) === ids(trueState) && lossyState.revision === trueState.revision,
        expected: `one dropped message, a warning, a second connection, then "${ids(trueState)}" at revision ${trueState.revision}`,
        seen: `dropped ${dropped} ops message, connections: ${connections}, warned: ${warned}, showing "${ids(lossyState)}" at revision ${lossyState.revision}`,
      });
      await lossy.close();
    }

    // --- the server goes away and comes back -----------------------------------------------------------
    {
      const before = await snapshot(page);
      const attempts = await page.evaluate(() => window.__sockets.length);
      await demo.stop();
      await page.waitForFunction(() => document.documentElement.dataset.connected === "false");
      // The page has tried again and found nobody.
      await page.waitForFunction(
        (count) => window.__sockets.length > count && window.__sockets.at(-1).readyState === WebSocket.CLOSED,
        attempts,
      );
      const offline = await snapshot(page);
      const drawn = (state) => state.surfaces.map((surface) => `${surface.id}#${surface.serial}`).join(", ");
      report.check("when the server dies the page keeps what it was showing", {
        ok: offline.connected === "false" && drawn(offline) === drawn(before) && offline.revision === before.revision,
        expected: `connected=false, still ${drawn(before)} at revision ${before.revision}`,
        seen: `connected=${offline.connected}, showing ${drawn(offline)} at revision ${offline.revision}`,
      });
      await shot(page, "17-server-down");

      demo = new Demo(binary, new URL(url).host);
      const restartedUrl = await demo.url();
      const startsAt = await demo.reach("clearing");
      await connected(page);
      await page
        .waitForFunction((revision) => Number(document.documentElement.dataset.revision) === revision, startsAt)
        .catch(() => {});
      const fresh = await snapshot(page);
      const samePage = (await realmOf(page)) === pageRealm;
      report.check("after the restart the page reconnects by itself and drops the old server's scene", {
        ok: restartedUrl === url && fresh.connected === "true" && fresh.surfaces.length === 0 && fresh.revision === startsAt && samePage,
        expected: `connected to the new server's scene at revision ${startsAt} with no surfaces, without a reload`,
        seen: [
          `connected=${fresh.connected}`,
          `revision ${offline.revision} → ${fresh.revision}`,
          `surfaces drawn: [${fresh.surfaces.map((surface) => surface.id).join(", ")}]`,
          `without a reload: ${samePage}`,
        ].join("; "),
      });
      await shot(page, "18-reconnected");

      await settle(page, await demo.playUntil("holding"));
      const guideNow = await onlyFrame(page, "guide");
      const timerNow = await shownFrame(page, "timer");
      await timerNow.frame.waitForFunction(() => Number(document.body.dataset.ticks) >= 5);
      const guideText = await guideNow.frame.evaluate(() => document.body.innerText);
      const state = await snapshot(page);
      const shape = (surfaces) =>
        JSON.stringify(surfaces.map(({ id, z, rect, title }) => ({ id, z, rect: rect.map(Math.round), title })));
      report.check("following the restarted server ends on the same scene as before", {
        ok:
          shape(state.surfaces) === shape(atRest.surfaces) &&
          state.revision === atRest.revision &&
          guideText.includes("In short") &&
          guideText.includes("a biscuit does no harm"),
        expected: `revision ${atRest.revision} with the surfaces, order, boxes and titles of the first run, and the guide's last document`,
        seen: `revision ${state.revision}; surfaces ${state.surfaces.map((surface) => `${surface.id}@z${surface.z}`).join(", ")}; same as the first run: ${shape(state.surfaces) === shape(atRest.surfaces)}; the guide's last document: ${guideText.includes("a biscuit does no harm")}`,
      });
      await shot(page, "19-after-restart-final");
    }
  } finally {
    await demo.stop();
  }
}
