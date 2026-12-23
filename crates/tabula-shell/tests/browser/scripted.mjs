// Checks whose scene is played by this script: the page and its frames come from the real
// server, and the socket ends here, so each check says exactly what the page is told and when.
import { Demo } from "./demo.mjs";
import { ELSEWHERE, until } from "./harness.mjs";
import {
  animationFrames,
  documentState,
  frameAfter,
  framesOver,
  reachedAt,
  realmOf,
  Scripted,
  shownFrame,
  snapshot,
  stagePlacement,
  tapped,
  web,
} from "./shell.mjs";

const FINISHED = "module script, DOMContentLoaded, load";

/** A document that says what ran in it once it was complete, and has places to be cut at. */
const STEPS = `<!doctype html>
<html lang="en">
<head>
<title>Steps</title>
<style>
  body { margin: 0; padding: 6vh 7vw; background: #101418; color: #e9edf1; font: 400 1.9vw/1.45 system-ui, sans-serif; }
  li::marker { color: #6ee7b7; }
</style>
</head>
<body>
<h1>Steps</h1>
<script>
  const finished = [];
  const note = (what) => {
    finished.push(what);
    document.body.dataset.finished = finished.join(", ");
  };
  document.addEventListener("DOMContentLoaded", () => note("DOMContentLoaded"));
  addEventListener("load", () => note("load"));
</script>
<ol>
  <li>One.</li>
  <li>Two.</li>
  <li>Three.</li>
</ol>
<script type="module">
  note("module script");
</script>
</body>
</html>
`;
const IN_STYLE = STEPS.indexOf("li::marker");
const AFTER_ONE = STEPS.indexOf("  <li>Two.");
const AFTER_TWO = STEPS.indexOf("  <li>Three.");

/** A document that can be told from a fresh copy of itself, with ways to leave it. */
const LINKED = `<h1 id="doc">A document with links</h1>
<p><a id="relative" href="page2.html">another page</a> <a id="elsewhere" href="${ELSEWHERE}">another site</a></p>
<script>window.__state = "as written";</script>`;

const OLD = '<h1 id="old">the document before</h1>';

/**
 * When the page applied the ops it was last sent, and when the frame with `serial` left its
 * surface, both on the page's clock.
 */
async function replacementTimes(s, id, serial) {
  const applied = await reachedAt(s.page, s.revision);
  const log = await framesOver(s.page, id);
  const gone = log.find((entry) => entry.frames.length > 0 && !entry.frames.some((frame) => frame.serial === serial));
  return { applied, gone: gone?.at };
}

/** @param {import("./check.mjs").Run} run */
export async function scripted({ context, report, binary, shot }) {
  // The demo is never told to take a step: it only serves the page.
  const demo = new Demo(binary);
  try {
    const url = await demo.url();
    const open = (options) => Scripted.open(context, url, options);

    // --- documents ---------------------------------------------------------------------------
    {
      const quiet = await open();
      await quiet.scene(4, [
        web("note", "<h1>no input here</h1>", { placement: { kind: "region", x: 0.25, y: 0.25, w: 0.5, h: 0.5 } }),
        { id: "terminal", title: "Terminal", content: { kind: "client", app_id: "org.example.Terminal" }, placement: { kind: "fullscreen" } },
      ]);
      const note = await shownFrame(quiet.page, "note");
      await note.frame.waitForFunction(() => document.querySelector("h1") !== null);
      const state = await snapshot(quiet.page);
      const drawn = state.surfaces.map((surface) => surface.id).join(", ");
      report.check("with text mode off the input does not exist", {
        ok: !state.hasInput && drawn === "note" && state.revision === 4,
        expected: "no input, and only the web surface drawn, at revision 4",
        seen: `input present: ${state.hasInput}; surfaces drawn: ${drawn}; revision ${state.revision}`,
      });
      const style = await note.frame.evaluate(() => ({
        color: getComputedStyle(document.querySelector("h1")).color,
        mode: document.compatMode,
      }));
      report.check("with text mode off the stage is the whole viewport", stagePlacement(state));
      report.check("a bare html fragment is readable on the dark stage and renders in standards mode", {
        ok: style.color === "rgb(255, 255, 255)" && style.mode === "CSS1Compat",
        expected: { color: "rgb(255, 255, 255)", mode: "CSS1Compat" },
        seen: style,
      });
      await shot(quiet.page, "20-text-mode-off");
      await quiet.page.close();
    }

    // --- what stands beside the scene ---------------------------------------------------------
    {
      const s = await open({ textMode: true });
      await s.scene(1, [web("note", "<h1>a note</h1>")]);
      const sized = (state) => state.stage.map(Math.round).join("x");
      const before = await snapshot(s.page);
      await report.attempt(
        "the page tells the server the size of its stage once it is greeted",
        `a stage message of ${sized(before)}, less tall than the viewport because of the input`,
        async () => {
          const told = await until("the page to say how large its stage is", () => s.toldStage() ?? undefined);
          return {
            ok: told === sized(before) && before.stage[1] < before.viewport[1] && stagePlacement(before).ok,
            seen: `told ${told}, with the stage at ${sized(before)} in a viewport of ${before.viewport.join("x")}`,
          };
        },
      );

      const said = "Nobody is listening.";
      s.tell({ type: "caption", speaker: "model", text: "This will fade.", is_final: true });
      s.tell({ type: "standing", text: said });
      s.tell({ type: "text_mode_ended" });
      await report.attempt(
        "when text mode ends the input goes, the stage takes the whole viewport, and the server is told its new size",
        "no input, the stage at the viewport's size, and a stage message of that size",
        async () => {
          await s.page.waitForFunction(() => document.getElementById("text-line") === null);
          const state = await snapshot(s.page);
          const placement = stagePlacement(state);
          const told = await until("the page to say that its stage has grown", () =>
            s.toldStage() === sized(before) ? undefined : s.toldStage(),
          );
          return {
            ok: !state.hasInput && placement.ok && told === state.viewport.join("x"),
            seen: `input present: ${state.hasInput}; ${placement.seen}; told ${told}`,
          };
        },
      );
      await report.attempt(
        "a standing message is still there, unfaded, when a caption shown with it has faded and gone",
        `"${said}" at full opacity with no caption left`,
        async () => {
          const together = await snapshot(s.page);
          await shot(s.page, "20b-standing-message");
          await s.page.waitForFunction(() => document.querySelectorAll("#captions .caption").length === 0);
          const state = await snapshot(s.page);
          const opacity = await s.page.evaluate(() => getComputedStyle(document.getElementById("standing")).opacity);
          return {
            ok:
              together.standing === said &&
              together.captions.length === 1 &&
              state.standing === said &&
              state.captions.length === 0 &&
              opacity === "1",
            seen: `with the caption: "${together.standing}" beside ${together.captions.length} caption; after it faded: "${state.standing}" at opacity ${opacity} beside ${state.captions.length} captions`,
          };
        },
      );
      s.tell({ type: "standing", text: null });
      await report.attempt("a standing message of null takes the message away", "no standing message", async () => {
        await s.page.waitForFunction(() => document.getElementById("standing").hidden);
        const state = await snapshot(s.page);
        return { ok: state.standing === null, seen: `standing message: ${JSON.stringify(state.standing)}` };
      });
      await s.page.close();
    }

    // A server that believes less than this page's stage is wide. Reporting that stage would
    // cost the page its connection, each time it connected again.
    {
      const longest = 640;
      const s = await open({ maxStageSide: longest });
      await s.scene(1, [web("note", "<h1>a note</h1>")]);
      await report.attempt(
        "a stage with a side longer than the server believes is not reported, and one within that is",
        `no stage message until the viewport is ${longest}x${longest}, and then one of that size`,
        async () => {
          const before = await snapshot(s.page);
          await s.page.setViewportSize({ width: longest, height: longest });
          await until("the page to report the stage it has now", () =>
            s.toldStage() === `${longest}x${longest}` ? true : undefined,
          );
          const reports = s.received.filter((message) => message.type === "stage");
          return {
            ok: before.stage[0] > longest && reports.every(({ width, height }) => Math.max(width, height) <= longest),
            seen: `a stage of ${before.stage.map(Math.round).join("x")} at first; reported ${reports.map(({ width, height }) => `${width}x${height}`).join(", ")}`,
          };
        },
      );
      await s.page.close();
    }

    // What the document comes to when it is given whole, to compare the piecewise ones with.
    const whole = await open();
    await whole.scene(1, [web("guide", STEPS)]);
    const control = await shownFrame(whole.page, "guide");
    await control.frame.waitForFunction((want) => document.body?.dataset.finished === want, FINISHED);
    const wanted = await documentState(control.frame);
    await whole.page.close();

    await report.attempt(
      "a page whose first scene holds a still-streaming surface continues it in place to the same document",
      `loading with nothing run until finish_html, then "${FINISHED}" in the same frame and realm, identical to the document given whole`,
      async () => {
        const s = await open();
        await s.scene(40, [web("guide", STEPS.slice(0, AFTER_ONE), { streaming: true })]);
        const guide = await shownFrame(s.page, "guide");
        await guide.frame.waitForFunction(() => document.querySelectorAll("li").length === 1);
        const realm = await realmOf(guide.frame);
        await animationFrames(guide.frame, 5);
        const atStart = await documentState(guide.frame);
        await shot(s.page, "21-mid-stream-scene");
        await s.ops({ op: "append_html", id: "guide", chunk: STEPS.slice(AFTER_ONE, AFTER_TWO) });
        await guide.frame.waitForFunction(() => document.querySelectorAll("li").length === 2);
        const grown = await documentState(guide.frame);
        await s.ops({ op: "append_html", id: "guide", chunk: STEPS.slice(AFTER_TWO) }, { op: "finish_html", id: "guide" });
        await guide.frame.waitForFunction((want) => document.body.dataset.finished === want, FINISHED);
        const ended = await documentState(guide.frame);
        const now = await shownFrame(s.page, "guide");
        const sameRealm = (await realmOf(now.frame)) === realm;
        await s.page.close();
        return {
          ok:
            atStart.state === "loading" &&
            atStart.finished === null &&
            grown.state === "loading" &&
            grown.finished === null &&
            ended.state === "complete" &&
            ended.finished === FINISHED &&
            ended.html === wanted.html &&
            now.serial === guide.serial &&
            sameRealm,
          seen: [
            `given the first ${AFTER_ONE} of ${STEPS.length} chars as streaming: ${atStart.state}, ${atStart.items} step, ran: ${atStart.finished ?? "nothing"}`,
            `after an append: ${grown.state}, ${grown.items} steps`,
            `after the rest and finish_html: ${ended.state}, ran: ${ended.finished}`,
            `identical to the document given whole: ${ended.html === wanted.html}`,
            `same frame: ${now.serial === guide.serial}, same realm: ${sameRealm}`,
          ].join("; "),
        };
      },
    );

    await report.attempt(
      "whole scenes mid-connection grow and finish a streaming document in its frame, and leave a complete one alone",
      `the streaming surface loading until a scene has it complete, then "${FINISHED}" and identical to the document given whole, both surfaces in the frames and realms they began in`,
      async () => {
        const s = await open();
        await s.scene(50, [web("guide", STEPS), web("copy", STEPS.slice(0, IN_STYLE), { streaming: true })]);
        const guide = await shownFrame(s.page, "guide");
        await guide.frame.waitForFunction((want) => document.body?.dataset.finished === want, FINISHED);
        const copy = await shownFrame(s.page, "copy");
        await copy.frame.waitForFunction(() => document.title === "Steps");
        const realms = [await realmOf(guide.frame), await realmOf(copy.frame)];
        await s.scene(51, [web("guide", STEPS), web("copy", STEPS.slice(0, AFTER_TWO), { streaming: true })]);
        await copy.frame.waitForFunction(() => document.querySelectorAll("li").length === 2);
        const open51 = await documentState(copy.frame);
        await s.scene(52, [web("guide", STEPS), web("copy", STEPS)]);
        await copy.frame.waitForFunction((want) => document.body.dataset.finished === want, FINISHED);
        const done = await documentState(copy.frame);
        const after = await snapshot(s.page);
        const serialOf = (id) => after.surfaces.find((surface) => surface.id === id).serial;
        const kept =
          serialOf("guide") === guide.serial &&
          serialOf("copy") === copy.serial &&
          (await realmOf(guide.frame)) === realms[0] &&
          (await realmOf(copy.frame)) === realms[1];
        const guideRan = (await documentState(guide.frame)).finished;
        await s.page.close();
        return {
          ok:
            open51.state === "loading" &&
            open51.finished === null &&
            done.state === "complete" &&
            done.finished === FINISHED &&
            done.html === wanted.html &&
            kept &&
            guideRan === FINISHED &&
            after.revision === 52,
          seen: [
            `begun mid-stylesheet, after a scene with more html: ${open51.state}, ran: ${open51.finished ?? "nothing"}`,
            `after a scene with it complete: ${done.state}, ran: ${done.finished}, identical: ${done.html === wanted.html}`,
            `frames and realms kept: ${kept}`,
            `the complete guide ran: ${guideRan}`,
          ].join("; "),
        };
      },
    );

    // --- a scene the page cannot show ------------------------------------------------------------
    // The last surface sits nowhere, so the page fails on it with the others already dealt with.
    const broken = {
      type: "scene",
      epoch: "another",
      scene: { revision: 5, surfaces: [web("early", "<h1>early</h1>"), { ...web("late", ""), placement: null }], focus: null },
    };

    await report.attempt(
      "the stage takes no ops after a scene that failed part-way until another scene is whole",
      "the scene and then the ops for the next revision refused, a whole scene of the same revision taken and the ops after it applied, with one box for each surface",
      async () => {
        const s = await open();
        const seen = await s.page.evaluate(
          async ({ whole, scene }) => {
            const { Stage } = await import("/stage.js");
            const root = document.body.appendChild(document.createElement("div"));
            const stage = new Stage(root, () => {}, () => true);
            const raise = [{ op: "raise", id: "kept" }];
            const outcome = (act) => {
              try {
                act();
                return "taken";
              } catch {
                return "refused";
              }
            };
            const outcomes = [
              () => stage.apply(0, []),
              () => stage.reset("first", { ...whole, surfaces: whole.surfaces.slice(0, 1) }),
              () => stage.reset("another", scene),
              () => stage.apply(6, raise),
              () => stage.reset("another", { ...whole, revision: 5 }),
              () => stage.apply(6, raise),
            ].map(outcome);
            const boxes = [...root.children].map((box) => box.dataset.surface);
            root.remove();
            return { outcomes: outcomes.join(", "), boxes: boxes.join(", "), revision: stage.revision };
          },
          {
            whole: { revision: 5, surfaces: [web("kept", OLD), web("early", "<h1>early</h1>")], focus: null },
            scene: broken.scene,
          },
        );
        await s.page.close();
        return {
          ok:
            seen.outcomes === "refused, taken, refused, refused, taken, taken" &&
            seen.boxes === "kept, early" &&
            seen.revision === 6,
          seen,
        };
      },
    );

    await report.attempt(
      "a page that fails on a scene asks for another at once and shows that one whole",
      "a second connection with no ops sent, then each surface of its scene once, the one from before in its old frame",
      async () => {
        const s = await open();
        await s.scene(5, [web("kept", OLD)]);
        const kept = await shownFrame(s.page, "kept");
        s.tell(broken);
        await until("the page to connect again", () => (s.greeted.length > 1 ? true : undefined));
        await s.scene(6, [web("kept", OLD), web("early", "<h1>early</h1>")]);
        const { surfaces, revision } = await snapshot(s.page);
        const drawn = surfaces.map((surface) => surface.id).join(", ");
        await s.page.close();
        return {
          ok: s.greeted.length === 2 && drawn === "kept, early" && surfaces[0].serial === kept.serial && revision === 6,
          seen: `${s.greeted.length} connections; surfaces drawn: ${drawn}; same frame as before: ${surfaces[0].serial === kept.serial}; revision ${revision}`,
        };
      },
    );

    await report.attempt(
      "a page that fails on every scene it is sent waits longer each time before it connects again",
      "waits of at least 125, 250, 500 and 1000 ms",
      async () => {
        const s = await open();
        await s.scene(5, [web("kept", OLD)]);
        s.opening = [broken];
        const failed = Date.now();
        s.tell(broken);
        await until("the page to connect four more times", () => (s.greeted.length > 4 ? true : undefined));
        await s.page.close();
        const times = [failed, ...s.greeted.slice(1, 5)];
        const waits = times.slice(1).map((at, index) => at - times[index]);
        return { ok: waits.every((wait, index) => wait >= 125 * 2 ** index), seen: `waits of ${waits.join(", ")} ms` };
      },
    );

    // --- a replacement and the document before it ----------------------------------------------
    await report.attempt(
      "an empty streaming replacement leaves the old document on screen until it has something to show",
      "the old frame visible while the replacement is empty and while its body holds only whitespace, gone only after more arrived, with one frame visible at every moment",
      async () => {
        const s = await open();
        await s.scene(1, [web("s", OLD)]);
        const old = await shownFrame(s.page, "s");
        await old.frame.waitForFunction(() => document.getElementById("old") !== null);
        await s.ops({ op: "set_content", id: "s", content: { kind: "web", html: "", streaming: true } });
        // The replacement has taken the empty html once its document is open for writing.
        const element = await s.page.waitForFunction(
          (serial) => [...document.querySelectorAll('[data-surface="s"] > iframe')].find((frame) => window.__serial(frame) !== serial),
          old.serial,
        );
        const replacement = await element.asElement().contentFrame();
        await replacement.waitForFunction(() => document.querySelector("style") !== null);
        await animationFrames(replacement, 5);
        await animationFrames(s.page);
        const [during] = (await snapshot(s.page)).surfaces;
        await shot(s.page, "24-empty-replacement");
        await s.ops({ op: "append_html", id: "s", chunk: "<body>\n  \n" });
        await replacement.waitForFunction(() => document.body?.firstChild instanceof Text);
        await animationFrames(replacement, 5);
        await animationFrames(s.page);
        const [blank] = (await snapshot(s.page)).surfaces;

        await s.ops({ op: "append_html", id: "s", chunk: '<h1 id="new">the replacement</h1>' });
        const next = await frameAfter(s.page, "s", old.serial);
        const heading = await next.frame.evaluate(() => document.getElementById("new")?.textContent);
        const { applied, gone } = await replacementTimes(s, "s", old.serial);
        const held = (await framesOver(s.page, "s")).filter((entry) => entry.frames.length > 0);
        const alwaysOne = held.every((entry) => entry.frames.filter((frame) => !frame.unseen).length === 1);
        await s.page.close();
        return {
          ok:
            [during, blank].every((surface) => surface.serial === old.serial && surface.frames === 2) &&
            gone >= applied &&
            alwaysOne &&
            heading === "the replacement",
          seen: [
            `while the replacement was empty: ${during.frames} frames, the old one visible: ${during.serial === old.serial}`,
            `with only whitespace in its body: ${blank.frames} frames, the old one visible: ${blank.serial === old.serial}`,
            `the old frame left ${gone - applied} ms after the heading was passed on`,
            `one frame visible at every moment: ${alwaysOne}`,
            `now showing "${heading}"`,
          ].join("; "),
        };
      },
    );

    await report.attempt(
      "a replacement whose document never says it has painted is shown once the time for that is up",
      "the replacement on screen no sooner than 2500 ms after it was given its html, and no later than the wait allows",
      async () => {
        // No frame of a surface is ever told that it is about to paint.
        const s = await open({
          prepare: (page) =>
            page.addInitScript(() => {
              if (window !== top) window.requestAnimationFrame = () => 0;
            }),
        });
        await s.scene(1, [web("s", OLD)]);
        const old = await shownFrame(s.page, "s");
        await old.frame.waitForFunction(() => document.getElementById("old") !== null);
        await s.ops({ op: "set_content", id: "s", content: { kind: "web", html: '<h1 id="new">the replacement</h1>' } });
        const next = await frameAfter(s.page, "s", old.serial);
        const heading = await next.frame.evaluate(() => document.getElementById("new")?.textContent);
        const { applied, gone } = await replacementTimes(s, "s", old.serial);
        await s.page.close();
        return {
          ok: heading === "the replacement" && gone - applied >= 2500,
          seen: `"${heading}" took the old document's place ${gone - applied} ms after its html was passed on`,
        };
      },
    );

    await report.attempt(
      "nothing a document sends on its port but the words the shell knows has any effect",
      "the port in the document's hands, four messages sent on it, and the old document still on screen until the time for the replacement is up",
      async () => {
        const s = await open({ prepare: tapped });
        await s.scene(1, [web("s", OLD)]);
        const old = await shownFrame(s.page, "s");
        await old.frame.waitForFunction(() => document.getElementById("old") !== null);
        // Nothing here gives the document a body, so nothing in it is ready to be shown.
        const meddling = `<script>
          window.__sent = 0;
          const waiting = setInterval(() => {
            if (!window.__port) return;
            clearInterval(waiting);
            for (const message of [{ painted: true }, ["painted"], 7, null]) {
              window.__port.postMessage(message);
              window.__sent += 1;
            }
          }, 20);
        </script>`;
        await s.ops({ op: "set_content", id: "s", content: { kind: "web", html: meddling, streaming: true } });
        const next = await frameAfter(s.page, "s", old.serial);
        const hands = await next.frame.evaluate(() => ({ port: window.__port instanceof MessagePort, sent: window.__sent }));
        const { applied, gone } = await replacementTimes(s, "s", old.serial);
        await s.page.close();
        return {
          ok: hands.port && hands.sent === 4 && gone - applied >= 2500,
          seen: [
            `port in the document's hands: ${hands.port}, messages it sent: ${hands.sent}`,
            `the old document left ${gone - applied} ms after the replacement's html was passed on`,
          ].join("; "),
        };
      },
    );

    // --- a surface that navigates its own frame ---------------------------------------------------
    await report.attempt(
      "completing a document fires the frame's load event, and the shell does not take that for a navigation",
      "a load event after finish_html, and the same element and realm afterwards",
      async () => {
        const s = await open();
        await s.scene(1, [web("s", '<h1 id="one">one</h1>', { streaming: true })]);
        const first = await shownFrame(s.page, "s");
        await first.frame.waitForFunction(() => document.getElementById("one") !== null);
        const realm = await realmOf(first.frame);
        await first.handle.evaluate((element) => {
          window.__loads = 0;
          element.addEventListener("load", () => {
            window.__loads += 1;
          });
        });
        await s.ops({ op: "finish_html", id: "s" });
        await first.frame.waitForFunction(() => document.readyState === "complete");
        await s.page.waitForFunction(() => window.__loads > 0);
        await animationFrames(s.page);
        const now = await shownFrame(s.page, "s");
        const loads = await s.page.evaluate(() => window.__loads);
        const sameRealm = (await realmOf(now.frame)) === realm;
        const states = (await framesOver(s.page, "s")).filter((entry) => entry.frames.length > 0).length;
        await s.page.close();
        return {
          ok: loads === 1 && now.serial === first.serial && sameRealm && states === 1,
          seen: [
            `load events after finish_html: ${loads}`,
            `same element: ${now.serial === first.serial}, same realm: ${sameRealm}, changes to the surface's frames: ${states - 1}`,
          ].join("; "),
        };
      },
    );

    await report.attempt(
      "a surface that navigates within the shell's own origin is answered with nothing and stays as it is",
      "204 for a relative link, a reload and an assignment to location, with the document and its realm untouched each time",
      async () => {
        const s = await open();
        await s.scene(1, [web("s", LINKED)]);
        const first = await shownFrame(s.page, "s");
        await first.frame.waitForFunction(() => window.__state === "as written");
        const realm = await realmOf(first.frame);
        const outcomes = [];
        for (const [name, path, leave] of [
          ["a relative link", "/page2.html", (frame) => frame.click("#relative")],
          ["location.reload()", "/surface", (frame) => frame.evaluate(() => void location.reload())],
          ['location = "/"', "/", (frame) => frame.evaluate(() => void (location.href = "/"))],
        ]) {
          const answered = s.page.waitForResponse(
            (response) => response.request().frame() === first.frame && new URL(response.url()).pathname === path,
          );
          await leave(first.frame).catch(() => {});
          const status = (await answered).status();
          await animationFrames(s.page);
          const kept = await first.frame.evaluate(() => `${window.__realm} ${window.__state}`).catch(() => "gone");
          outcomes.push({ name, status, kept: kept === `${realm} as written` });
        }
        const now = await shownFrame(s.page, "s");
        await s.page.close();
        return {
          ok: outcomes.every((outcome) => outcome.status === 204 && outcome.kept) && now.serial === first.serial,
          seen: `${outcomes.map((outcome) => `${outcome.name}: ${outcome.status}, document kept: ${outcome.kept}`).join("; ")}; same element: ${now.serial === first.serial}`,
        };
      },
    );

    await report.attempt(
      "a surface that follows a link off the shell's origin is loaded again from the scene's html",
      "a new frame and realm showing the same document, alone in its surface",
      async () => {
        const s = await open();
        await s.scene(1, [web("s", LINKED)]);
        const first = await shownFrame(s.page, "s");
        await first.frame.waitForFunction(() => window.__state === "as written");
        const realm = await realmOf(first.frame);
        await first.frame.click("#elsewhere").catch(() => {});
        const next = await frameAfter(s.page, "s", first.serial);
        await next.frame.waitForFunction(() => window.__state === "as written");
        const heading = await next.frame.evaluate(() => document.getElementById("doc").textContent);
        const fresh = (await realmOf(next.frame)) !== realm;
        const [box] = (await snapshot(s.page)).surfaces;
        await shot(s.page, "25-loaded-again");
        await s.page.close();
        return {
          ok: heading === "A document with links" && fresh && box.frames === 1,
          seen: `a new frame showing "${heading}", in a new realm: ${fresh}, frames in the surface: ${box.frames}`,
        };
      },
    );

    await report.attempt(
      "a document that has written itself anew and then leaves its frame is loaded again all the same",
      "a new frame and realm in which the scene's document has run again, alone in its surface",
      async () => {
        const s = await open();
        const rewriting = `<h1 id="doc">as the scene has it</h1>
          <script>
            addEventListener("load", () => {
              document.open();
              document.write('<h1 id="rewritten">as it rewrote itself</h1><a id="elsewhere" href="${ELSEWHERE}">another site</a>');
              document.close();
            });
          </script>`;
        await s.scene(1, [web("s", rewriting)]);
        const first = await shownFrame(s.page, "s");
        await first.frame.waitForFunction(() => document.getElementById("rewritten") !== null);
        const realm = await realmOf(first.frame);
        await first.frame.click("#elsewhere").catch(() => {});
        const next = await frameAfter(s.page, "s", first.serial);
        await next.frame.waitForFunction(() => document.getElementById("rewritten") !== null);
        const fresh = (await realmOf(next.frame)) !== realm;
        const [box] = (await snapshot(s.page)).surfaces;
        await s.page.close();
        return {
          ok: fresh && box.frames === 1,
          seen: `a new frame in which the document rewrote itself again, in a new realm: ${fresh}, frames in the surface: ${box.frames}`,
        };
      },
    );

    await report.attempt(
      "a streaming surface that leaves its frame is loaded again with all its html so far, and goes on taking more",
      "a new frame holding both pieces and still loading, then the next piece, then complete on finish_html",
      async () => {
        const s = await open();
        const start = `<h1 id="a">a</h1><a id="elsewhere" href="${ELSEWHERE}">another site</a>`;
        await s.scene(1, [web("s", start, { streaming: true })]);
        await s.ops({ op: "append_html", id: "s", chunk: '<p id="b">b</p>' });
        const first = await shownFrame(s.page, "s");
        await first.frame.waitForFunction(() => document.getElementById("b") !== null);
        await first.frame.click("#elsewhere").catch(() => {});
        const next = await frameAfter(s.page, "s", first.serial);
        const read = () =>
          next.frame.evaluate(() => ({
            ids: ["a", "b", "c"].filter((id) => document.getElementById(id) !== null).join(""),
            state: document.readyState,
          }));
        await next.frame.waitForFunction(() => document.getElementById("b") !== null);
        const again = await read();
        await s.ops({ op: "append_html", id: "s", chunk: '<p id="c">c</p>' });
        await next.frame.waitForFunction(() => document.getElementById("c") !== null);
        const more = await read();
        await s.ops({ op: "finish_html", id: "s" });
        await next.frame.waitForFunction(() => document.readyState === "complete");
        const done = await read();
        await s.page.close();
        return {
          ok: again.ids === "ab" && again.state === "loading" && more.ids === "abc" && more.state === "loading" && done.state === "complete",
          seen: [
            `loaded again with "${again.ids}", ${again.state}`,
            `after another piece "${more.ids}", ${more.state}`,
            `after finish_html ${done.state}`,
          ].join("; "),
        };
      },
    );

    await report.attempt(
      "where the browser sends no fetch metadata, a surface that reloads itself is loaded again from the scene's html",
      "a new frame and realm showing the same document, alone in its surface",
      async () => {
        // Requests for a surface's page reach the server without their fetch metadata, as they
        // would from an engine that has none.
        const s = await open({
          prepare: (page) =>
            page.route("**/surface", async (route) => {
              const headers = Object.fromEntries(
                Object.entries(route.request().headers()).filter(([name]) => !name.startsWith("sec-fetch-")),
              );
              await route.fulfill({ response: await route.fetch({ headers }) });
            }),
        });
        await s.scene(1, [web("s", LINKED)]);
        const first = await shownFrame(s.page, "s");
        await first.frame.waitForFunction(() => window.__state === "as written");
        const realm = await realmOf(first.frame);
        await first.frame.evaluate(() => void location.reload()).catch(() => {});
        const next = await frameAfter(s.page, "s", first.serial);
        await next.frame.waitForFunction(() => window.__state === "as written");
        const heading = await next.frame.evaluate(() => document.getElementById("doc").textContent);
        const fresh = (await realmOf(next.frame)) !== realm;
        const [box] = (await snapshot(s.page)).surfaces;
        await s.page.close();
        return {
          ok: heading === "A document with links" && fresh && box.frames === 1,
          seen: `a new frame showing "${heading}", in a new realm: ${fresh}, frames in the surface: ${box.frames}`,
        };
      },
    );

    // --- focus ---------------------------------------------------------------------------------------
    await report.attempt(
      "set_content from a client to a document on the focused surface gives the new frame the focus",
      "the surface's frame as the active element, and typing arriving in its document",
      async () => {
        const s = await open();
        const terminal = { kind: "client", app_id: "org.example.Terminal" };
        await s.scene(1, [{ id: "pad", title: "pad", content: terminal, placement: { kind: "fullscreen" } }], "pad");
        const before = (await snapshot(s.page)).active;
        const listening = '<p>type here</p><script>window.__keys = ""; addEventListener("keydown", (event) => { window.__keys += event.key; });</script>';
        await s.ops({ op: "set_content", id: "pad", content: { kind: "web", html: listening } });
        const pad = await shownFrame(s.page, "pad");
        await pad.frame.waitForFunction(() => window.__keys === "");
        const active = (await snapshot(s.page)).active;
        await s.page.keyboard.type("hi");
        await animationFrames(pad.frame);
        const typed = await pad.frame.evaluate(() => window.__keys);
        await s.page.close();
        return {
          ok: active === "pad" && typed === "hi",
          seen: `active element before: ${before}, after: ${active}; keys that reached the document: "${typed}"`,
        };
      },
    );
  } finally {
    await demo.stop();
  }
}
