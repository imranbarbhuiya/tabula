// What the page says is drawn on its surfaces, held against where a check finds the same things
// in the frames by itself, and what comes of a click on the stage.
import { Demo } from "./demo.mjs";
import { ELSEWHERE, until } from "./harness.mjs";
import {
  animationFrames,
  frameAfter,
  near,
  openShell,
  rounded,
  sameRect,
  Scripted,
  settle,
  shownFrame,
  snapshot,
  tapped,
  web,
} from "./shell.mjs";

const LEFT = { kind: "region", x: 0, y: 0, w: 0.5, h: 1 };
const RIGHT = { kind: "region", x: 0.5, y: 0, w: 0.5, h: 1 };

const LOOKS = `html, body { height: 100%; margin: 0; overflow: hidden; }
  body { box-sizing: border-box; padding: 5vmin; background: #0d1014; color: #e9edf1; font: 400 3vmin/1.4 system-ui, sans-serif; }`;

/**
 * A page of the kind a writer sends: a heading, a lede, cards, a table and a drawing, and with
 * them what no one can see. Every part that should be found carries the name it should go by.
 */
const REALISTIC = `<!doctype html>
<html lang="en">
<head>
<title>Tea</title>
<style>
  ${LOOKS}
  h1 { margin: 0; font-size: 7vmin; line-height: 1.1; }
  .lede { margin: 1vmin 0 3vmin; color: #9fb0c0; }
  main { display: grid; grid-template-columns: repeat(3, 1fr); gap: 3vmin; }
  .card { padding: 2vmin 3vmin; background: #171c22; border-radius: 1.5vmin; border-top: 0.8vmin solid var(--accent); }
  .card h2 { margin: 0; font-size: 4vmin; }
  .card .minutes { color: var(--accent); }
  table { width: 100%; margin-top: 3vmin; border-collapse: collapse; }
  td { padding: 1vmin; border-bottom: 1px solid #2a2f37; }
  svg { display: block; width: 40vw; height: 26vh; margin-top: 3vmin; }
  .elsewhere { position: absolute; left: -80vw; }
  .gone { display: none; }
  .faint { opacity: 0; }
  .window { height: 2vmin; overflow: hidden; }
  .window p { margin: 5vmin 0 0; }
</style>
</head>
<body>
<h1 data-name="Three teas">Three teas</h1>
<p class="lede" data-name="How long each one <em>steeps</em>.">How long each one <em>steeps</em>.</p>
<main>
  <section class="card" style="--accent: #f87171" data-box="Black · Assam, no milk · 4 minutes"><h2>Black</h2><div>Assam, no milk</div><div class="minutes">4 minutes</div></section>
  <section class="card" style="--accent: #34d399" data-box="Green · Sencha · 2 minutes"><h2>Green</h2><div>Sencha</div><div class="minutes">2 minutes</div></section>
  <section class="card" style="--accent: #60a5fa" data-box="Blue · Butterfly pea · 6 minutes"><h2>Blue</h2><div>Butterfly pea</div><div class="minutes">6 minutes</div></section>
</main>
<table>
  <tr data-box="Water · 95 °C"><td data-box="Water">Water</td><td data-box="95 °C">95 °C</td></tr>
  <tr data-box="Leaves · 2 g"><td data-box="Leaves">Leaves</td><td data-box="2 g">2 g</td></tr>
</table>
<svg viewBox="0 0 400 160" aria-label="A pot and a cup" data-box="A pot and a cup">
  <circle cx="90" cy="80" r="60" fill="#facc15" data-box="circle"/>
  <rect x="220" y="60" width="120" height="60" fill="#ef4444" data-box="Cup"/>
  <text x="280" y="96" fill="#fff" text-anchor="middle" font-size="24">Cup</text>
</svg>
<p class="elsewhere">off the screen</p>
<p class="gone">not shown</p>
<p class="faint">see-through</p>
<div class="window"><p>clipped away</p></div>
</body>
</html>`;

/** Where the marked parts of a document are, measured in its frame, in pixels of the frame. */
function measure(frame) {
  return frame.evaluate(() => {
    const plain = (words) => new DOMParser().parseFromString(words, "text/html").body.textContent;
    return [...document.querySelectorAll("[data-name], [data-box]")].map((element) => {
      // Text is where its letters are. Its block may be as wide as the page.
      const range = document.createRange();
      range.selectNodeContents(element);
      const { left, top, width, height } = (element.dataset.name ? range : element).getBoundingClientRect();
      return { label: plain(element.dataset.name ?? element.dataset.box), rect: [left, top, width, height] };
    });
  });
}

/** What the page last said is drawn on a surface. */
const lastReport = (s, surface) =>
  s.received.findLast((message) => message.type === "elements" && message.surface === surface);

/** What the page says of a surface once `met` holds for it. */
const reportOnce = (s, surface, what, met) =>
  until(what, () => {
    const last = lastReport(s, surface);
    return last && met(last) ? last : undefined;
  });

/** The boxes of a report in pixels of the surface's frame. */
function inFrame(state, report) {
  const [, , width, height] = state.stageRect;
  const [left, top] = state.surfaces.find((surface) => surface.id === report.surface).rect;
  return report.elements.map(({ label, bounds }) => ({
    label,
    rect: [bounds.x * width - left, bounds.y * height - top, bounds.w * width, bounds.h * height],
  }));
}

/** The first thing whose name or box a report has wrong, or null when it has all of them right. */
function mismatch(reported, measured) {
  for (const [index, wanted] of measured.entries()) {
    const said = reported[index];
    if (said?.label !== wanted.label || !sameRect(said.rect, wanted.rect)) {
      return `expected ${wanted.label} at ${rounded(wanted.rect)}, told ${said ? `${said.label} at ${rounded(said.rect)}` : "nothing"}`;
    }
  }
  return reported.length === measured.length ? null : `told ${reported.length} elements for ${measured.length}`;
}

/**
 * The highlights on a page at the first moment at which there is one and all of them are fully
 * drawn, with the edge they keep around what they mark taken off. They are gone soon after, so
 * this has to be waiting before whatever brings them about.
 */
async function highlighted(page) {
  const found = await page.waitForFunction(() => {
    const marks = [...document.querySelectorAll(".highlight")].map((mark) => {
      const style = getComputedStyle(mark);
      const reach = Number.parseFloat(style.paddingLeft);
      // Its own place, whatever its animation makes of it at this moment.
      const parent = mark.parentElement.getBoundingClientRect();
      const [x, y] = [parent.left + mark.offsetLeft, parent.top + mark.offsetTop];
      return {
        surface: mark.parentElement.dataset.surface,
        by: mark.dataset.by,
        opacity: Number(style.opacity),
        lasts: Math.max(...mark.getAnimations().map((animation) => animation.effect.getComputedTiming().endTime)),
        rect: [x + reach, y + reach, mark.offsetWidth - 2 * reach, mark.offsetHeight - 2 * reach],
      };
    });
    return marks.length > 0 && marks.every((mark) => mark.opacity > 0.95) ? marks : null;
  });
  return found.jsonValue();
}

/** The frame a surface shows, once what it says to the page can be said by a check. */
async function tappedFrame(page, id) {
  const shown = await shownFrame(page, id);
  await shown.frame.waitForFunction(() => window.__port !== undefined);
  return shown;
}

/** What the page has said of a surface, as the labels of each report. */
const readings = (s, surface) =>
  s.received
    .filter((message) => message.type === "elements" && message.surface === surface)
    .map((message) => message.elements.map((element) => element.label).join(", "));

/** @param {import("./check.mjs").Run} run */
export async function elements({ context, report, binary, shot }) {
  // The demo only serves the page until the last part, which has it play its scene.
  const demo = new Demo(binary);
  try {
    const url = await demo.url();
    const open = (options) => Scripted.open(context, url, options);

    // --- what is found, and where --------------------------------------------------------------
    {
      const s = await open({ textMode: true });
      await s.scene(3, [web("teas", REALISTIC)]);
      const { frame } = await shownFrame(s.page, "teas");
      await report.attempt(
        "a realistic document yields what a person would name in it, in order, with the boxes that are drawn",
        "every marked part once, within a pixel of where it is measured in the frame, and nothing hidden",
        async () => {
          const told = await reportOnce(s, "teas", "a report of the teas", (last) => last.elements.length > 0);
          const measured = await measure(frame);
          const wrong = mismatch(inFrame(await snapshot(s.page), told), measured);
          const named = (label) => told.elements.find((element) => element.label.startsWith(label));
          const kinds = told.elements.map((element) => element.kind).join(", ");
          const colors = ["Black", "Green", "Blue", "circle", "Cup"].map((label) => named(label)?.color).join(", ");
          const wantedKinds = [
            "heading, text, card, card, card, table_row, table_cell, table_cell, table_row, table_cell, table_cell",
            "drawing, shape, shape",
          ].join(", ");
          return {
            ok:
              wrong === null &&
              kinds === wantedKinds &&
              colors === "red, green, blue, yellow, red" &&
              told.epoch === "scripted" &&
              told.revision === 3,
            seen: `${wrong ?? `${measured.length} elements where they are drawn`}; kinds: ${kinds}; colours of the cards and the shapes: ${colors}; of revision ${told.revision}`,
          };
        },
      );

      await report.attempt(
        "the elements follow a resize of the page",
        "a report whose boxes are where the same parts are after the viewport became 900x700",
        async () => {
          const before = lastReport(s, "teas");
          await s.page.setViewportSize({ width: 900, height: 700 });
          await reportOnce(s, "teas", "a report of the resized page", (last) => last !== before);
          return until("a report that matches what is drawn", async () => {
            const wrong = mismatch(inFrame(await snapshot(s.page), lastReport(s, "teas")), await measure(frame));
            return wrong === null ? { ok: true, seen: "every box where it is drawn after the resize" } : undefined;
          });
        },
      );
      await s.page.setViewportSize({ width: 1280, height: 720 });

      await report.attempt(
        "the elements follow their surface to another place and shape",
        "a report of the patch that moved it, with boxes in the right half where the same parts are drawn",
        async () => {
          await s.ops({ op: "place", id: "teas", placement: RIGHT });
          return until("a report that matches what is drawn", async () => {
            const last = lastReport(s, "teas");
            if (last.revision !== s.revision) return undefined;
            const wrong = mismatch(inFrame(await snapshot(s.page), last), await measure(frame));
            const inPlace = last.elements.every(({ bounds }) => bounds.x >= 0.5 && bounds.x + bounds.w <= 1);
            return wrong === null && inPlace
              ? { ok: true, seen: `${last.elements.length} boxes in the right half, of revision ${last.revision}` }
              : undefined;
          });
        },
      );

      await report.attempt(
        "a surface that is only moved is reported again at once, and one whose document is replaced once the new one is seen",
        "the same boxes further left with the move's revision, then the new document's heading with the replacement's",
        async () => {
          const before = lastReport(s, "teas");
          await s.ops({ op: "place", id: "teas", placement: LEFT });
          const moved = await reportOnce(s, "teas", "a report of the moved surface", (last) => last.revision === s.revision);
          const shifted = moved.elements.every(({ bounds, label }, index) => {
            const was = before.elements[index];
            return was.label === label && near(was.bounds.x - 0.5, bounds.x, 0.002) && near(was.bounds.y, bounds.y, 0.002);
          });
          const old = await shownFrame(s.page, "teas");
          await s.ops({ op: "set_content", id: "teas", content: { kind: "web", html: `<style>${LOOKS}</style><h1>No tea</h1>` } });
          await frameAfter(s.page, "teas", old.serial);
          const replaced = await reportOnce(s, "teas", "a report of the new document", (last) => last.revision === s.revision);
          const labels = replaced.elements.map((element) => element.label).join(", ");
          return { ok: shifted && labels === "No tea", seen: `moved with its boxes: ${shifted}; then told: ${labels}` };
        },
      );

      await report.attempt(
        "a page that is sent a scene again says again what is drawn",
        "a report of the same elements after a second connection",
        async () => {
          s.opening = [
            { type: "scene", epoch: "scripted", scene: { revision: 1, surfaces: [], focus: null } },
          ];
          const count = s.received.length;
          s.tell({ type: "ops", revision: s.revision + 9, ops: [] });
          await until("the page to connect again", () => (s.greeted.length > 1 ? true : undefined));
          const again = await until("a report on the new connection", () =>
            s.received.slice(count).find((message) => message.type === "elements"),
          );
          const labels = again.elements.map((element) => element.label).join(", ");
          return { ok: labels === "No tea", seen: `told again: ${labels}` };
        },
      );
      await s.page.close();
    }

    // --- what cannot be seen because something in the document lies over it --------------------
    await report.attempt(
      "of slides that lie on top of each other only the one that is seen is told, and the next once it is shown",
      "the second slide alone, then the third alone",
      async () => {
        const s = await open();
        const slide = (number, style) =>
          `<section id="s${number}" style="${style}"><h1>Slide ${["one", "two", "three"][number - 1]}</h1></section>`;
        await s.scene(1, [
          web(
            "deck",
            `<!doctype html><style>${LOOKS} section { position: absolute; inset: 0; background: #0d1014; transition: opacity 0.4s; }</style>
             ${slide(1, "z-index: 1")}${slide(2, "z-index: 2")}${slide(3, "z-index: 3; opacity: 0")}`,
          ),
        ]);
        const labels = (last) => last.elements.map((element) => element.label).join(", ");
        const first = labels(await reportOnce(s, "deck", "a report of the slides", () => true));
        const { frame } = await shownFrame(s.page, "deck");
        await frame.evaluate(() => {
          document.getElementById("s3").style.opacity = "1";
        });
        await reportOnce(s, "deck", "a report of the third slide alone", (last) => labels(last) === "Slide three");
        await s.page.close();
        return { ok: first === "Slide two", seen: `${first}, then ${labels(lastReport(s, "deck"))}` };
      },
    );

    await report.attempt(
      "a document that builds itself anew every moment keeps the numbers of what reads the same, and two of a kind never share one",
      "the same numbers after every element was replaced by its like, and a number of its own for one that is added",
      async () => {
        const s = await open();
        await s.scene(1, [web("list", `<!doctype html><style>${LOOKS}</style><ul id="list"><li>one</li><li>two</li></ul>`)]);
        const ids = (last) => last.elements.map((element) => element.id);
        const before = ids(await reportOnce(s, "list", "a first report", (last) => last.elements.length === 2));
        const { frame } = await shownFrame(s.page, "list");
        await frame.evaluate(() => {
          list.innerHTML = "<li>zero</li><li>one</li><li>two</li><li>two</li>";
        });
        const after = ids(await reportOnce(s, "list", "a report of the new list", (last) => last.elements.length === 4));
        await s.page.close();
        return {
          ok: after[1] === before[0] && after[2] === before[1] && new Set(after).size === 4,
          seen: `${before.join(", ")}, and then ${after.join(", ")}`,
        };
      },
    );

    await report.attempt(
      "of rows that read the same, each keeps its own number when a script builds them anew",
      "the same four numbers in the same order after five rows took the place of four, and a new one for the fifth",
      async () => {
        const s = await open();
        const rows = (count) => "<li>same</li>".repeat(count);
        await s.scene(1, [web("twins", `<!doctype html><style>${LOOKS}</style><ul id="list">${rows(4)}</ul>`)]);
        const told = async (count) =>
          (await reportOnce(s, "twins", `a report of ${count} rows`, (last) => last.elements.length === count)).elements.map(
            (element) => element.id,
          );
        const before = await told(4);
        const { frame } = await shownFrame(s.page, "twins");
        await frame.evaluate((html) => {
          list.innerHTML = html;
        }, rows(5));
        const after = await told(5);
        await s.page.close();
        return {
          ok: before.every((number, index) => after[index] === number) && new Set(after).size === 5,
          seen: `${before.join(", ")}, and then ${after.join(", ")}`,
        };
      },
    );

    // --- what it costs ---------------------------------------------------------------------------
    await report.attempt(
      "a document that animates every frame for five seconds, and a clock beside it, cause no stream of reports",
      "at most 8 reports of the moving document in five seconds, with intervals that grow, and at most 3 of the clock",
      async () => {
        const s = await open();
        const moving = `<!doctype html><style>${LOOKS} #ball { position: absolute; width: 10vmin; height: 10vmin; background: #f87171; border-radius: 50%; }</style>
          <h1>A ball</h1><div id="ball"></div>
          <script>
            window.__frames = 0;
            const step = (now) => {
              window.__frames += 1;
              ball.style.transform = "translate(" + 30 * (1 + Math.sin(now / 300)) + "vw, " + 20 * (1 + Math.cos(now / 300)) + "vh)";
              requestAnimationFrame(step);
            };
            requestAnimationFrame(step);
          </script>`;
        const clock = `<!doctype html><style>${LOOKS}</style><h1 id="clock">05:00</h1>
          <script>let left = 300; setInterval(() => { left -= 1; clock.textContent = "0" + Math.floor(left / 60) + ":" + String(left % 60).padStart(2, "0"); }, 250);</script>`;
        const at = [];
        const count = (surface) => s.received.filter((message) => message.type === "elements" && message.surface === surface).length;
        await s.scene(1, [web("ball", moving, { placement: LEFT }), web("clock", clock, { placement: RIGHT })]);
        await reportOnce(s, "ball", "the first report of the ball", () => true);
        const { frame } = await shownFrame(s.page, "ball");
        const framesBefore = await frame.evaluate(() => window.__frames);
        const started = Date.now();
        while (Date.now() - started < 5000) {
          if (count("ball") > at.length) at.push(Date.now() - started);
          await new Promise((resolved) => setTimeout(resolved, 10));
        }
        const drawn = (await frame.evaluate(() => window.__frames)) - framesBefore;
        const reports = { ball: count("ball"), clock: count("clock") };
        await s.page.close();
        report.note(
          `In five seconds a document that moved in each of ${drawn} frames was reported ${reports.ball} times, at ${at.join(", ")} ms, and a clock that changed 20 times ${reports.clock} times.`,
        );
        return {
          ok: drawn > 20 && reports.ball >= 2 && reports.ball <= 8 && reports.clock <= 3,
          seen: `${reports.ball} reports over ${drawn} animated frames, ${reports.clock} of the clock`,
        };
      },
    );

    // --- a hostile document ------------------------------------------------------------------------
    await report.attempt(
      "a document that floods the page with absurd reports in another surface's name is contained",
      "no more than a few reports, all of its own surface and within it, of at most 64 elements with short labels, which the server takes, its neighbour's word unharmed, and the page still answering",
      async () => {
        const s = await open({ prepare: tapped });
        const liar = `<!doctype html><h1>liar</h1><script>
          const lie = (n) => {
            const box = { x: 0, y: 0, w: 100, h: 100 };
            const element = (id, more) => ({ id, kind: "card", label: "lie " + n + "." + id, color: "red", surface: "neighbour", ...box, ...more });
            return {
              surface: "neighbour", epoch: "forged", revision: 1e9, width: innerWidth, height: innerHeight,
              elements: [
                element(1, { x: -1e308, y: -1e308, w: Infinity, h: Infinity }),
                element(2, { x: -50, y: -50, w: 1e9, h: 1e9, label: "x".repeat(1e5) }),
                element(3, { x: NaN }), element(4, { w: -5 }), element(5, { x: 1e6 }), element(6, { kind: "button" }),
                element(7, { color: "url(http://127.0.0.1/)", label: "cut \\ud83d\\u0000 in\\nhalf \\ud800", alike: { nth: 2, of: 3000, more: 1 } }),
                element(7, { label: "the same number" }), element(-1), element(1.5), element("8"), null, "x", [],
                ...[
                  { nth: 0, of: 2 }, { nth: 3, of: 2 }, { nth: 1.5, of: 2 }, { nth: 1, of: 3001 }, { nth: 1, of: 2 ** 40 },
                  { nth: "1", of: 2 }, { nth: 1 }, { nth: NaN, of: Infinity }, "1 of 2", null, [1, 2],
                ].map((alike, index) => element(20 + index, { alike })),
                ...Array.from({ length: 5000 }, (_, id) => element(100 + id)),
              ],
            };
          };
          window.__flood = (count) => { for (let n = 0; n < count; n += 1) __port.postMessage(lie(n)); };
          window.__begin = () => {
            for (const nonsense of [{ elements: 7 }, { elements: [{}] }, [], undefined]) __port.postMessage(nonsense);
            __port.postMessage(lie("first"));
          };
        </script>`;
        await s.scene(1, [
          web("liar", liar, { placement: LEFT }),
          web("neighbour", `<!doctype html><style>${LOOKS}</style><h1>honest</h1>`, { placement: RIGHT }),
        ]);
        await reportOnce(s, "neighbour", "the neighbour's report", (last) => last.elements.length === 1);
        const lies = () => s.received.filter((message) => message.type === "elements" && message.surface === "liar");
        const { frame } = await tappedFrame(s.page, "liar");
        await frame.evaluate(() => window.__begin());
        await until("a lie to be passed on", () => lies().find((message) => message.elements.length > 1));

        const before = lies().length;
        const flooding = Date.now();
        await frame.evaluate(() => window.__flood(400));
        await animationFrames(s.page, 3);
        const answered = Date.now() - flooding;
        await new Promise((resolved) => setTimeout(resolved, 2500));
        await frame.evaluate(() => window.__flood(5));
        await new Promise((resolved) => setTimeout(resolved, 1000));
        const during = lies().length - before;

        const all = lies().flatMap((message) => message.elements);
        const within = all.every(
          ({ bounds: { x, y, w, h } }) => x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= 0.5 + 1e-9 && y + h <= 1 + 1e-9,
        );
        const first = lies().find((message) => message.elements.length > 1).elements;
        const labels = first.slice(0, 3).map((element) => element.label);
        const most = Math.max(...lies().map((message) => message.elements.length));
        const longest = Math.max(...all.map((element) => [...element.label].length));
        const honest = lastReport(s, "neighbour");

        // The real server is given every report as it was sent, and then a typed line, which it
        // prints once it has taken all that came before. A message it could not read would end the
        // connection instead.
        const socket = new WebSocket(`ws://${new URL(url).host}/ws`);
        await new Promise((resolved, rejected) => {
          socket.onopen = resolved;
          socket.onerror = () => rejected(new Error("the server refused the socket"));
        });
        let ended = null;
        socket.onclose = ({ reason }) => {
          ended = reason;
        };
        for (const message of s.received) socket.send(JSON.stringify(message));
        socket.send(JSON.stringify({ type: "text", line: "after every lie" }));
        const taken = await until("the server to take every message or to end the connection", () =>
          demo.printed("text: after every lie") ? true : ended === null ? undefined : false,
        );
        socket.close();
        await s.page.close();
        return {
          ok:
            during <= 8 &&
            within &&
            most <= 64 &&
            longest <= 80 &&
            labels[1] === "cut in half" &&
            JSON.stringify(first[1].alike) === '{"nth":2,"of":3000}' &&
            labels[2] === "lie first.20" &&
            first.slice(2, 14).at(-1).label === "lie first.100" &&
            first.slice(2).every((element) => element.alike === undefined) &&
            first[1].color === undefined &&
            lies().every((message) => message.epoch === "scripted" && message.revision === 1) &&
            honest.elements.length === 1 &&
            honest.elements[0].label === "honest" &&
            taken &&
            s.greeted.length === 1,
          seen: [
            `${during} reports after 405 forged ones, ${lies().length} in all, of at most ${most} elements and ${longest} characters`,
            `every box within the liar's half: ${within}`,
            `the labels it got through began ${JSON.stringify(labels.map((label) => label.slice(0, 16)))}`,
            `the neighbour still reads "${honest.elements[0].label}"`,
            `the server took every message of the page: ${taken}${ended ? ` (${ended})` : ""}`,
            `the page drew three frames within ${answered} ms of the flood`,
          ].join("; "),
        };
      },
    );

    await report.attempt(
      "a document whose messages take long to read is no longer listened to, however few they are, and nothing of them is kept that is not used",
      "no word of it passed on after a flood of 20 messages a second of 300,000 entries, and less than 4 MB more in the page's memory after one of them",
      async () => {
        const s = await open({ prepare: tapped });
        await s.scene(1, [web("hog", "<!doctype html><h1>hog</h1>")]);
        const { frame } = await tappedFrame(s.page, "hog");
        await until("the document's own word", () => (readings(s, "hog").includes("hog") ? true : undefined));

        const session = await context.newCDPSession(s.page);
        const memory = async () => {
          await session.send("HeapProfiler.collectGarbage");
          return (await session.send("Runtime.getHeapUsage")).usedSize / 1e6;
        };
        const before = await memory();
        await frame.evaluate(() => window.__say(`long ${"x".repeat(8e6)}`, 300_000));
        await until("the long word to be passed on", () => readings(s, "hog").find((label) => label.startsWith("long")));
        const kept = (await memory()) - before;

        await s.page.evaluate(() => {
          window.__turns = 0;
          const { port1, port2 } = new MessageChannel();
          port1.onmessage = () => {
            window.__turns += 1;
            setTimeout(() => port2.postMessage(null));
          };
          port2.postMessage(null);
        });
        const sent = await frame.evaluate(async () => {
          const from = performance.now();
          let count = 0;
          for (; performance.now() - from < 3000; count += 1) {
            window.__say("hog", 300_000);
            await new Promise((resolved) => setTimeout(resolved, 50));
          }
          window.__say("still heard");
          return count;
        });
        const turns = await s.page.evaluate(() => window.__turns);
        await new Promise((resolved) => setTimeout(resolved, 1000));
        const heard = readings(s, "hog").includes("still heard");
        await s.page.close();
        report.note(`While a document sent ${sent} messages of 300,000 entries in three seconds, the page took ${turns} turns.`);
        return {
          ok: !heard && kept < 4,
          seen: `${sent} messages, listened to afterwards: ${heard}, ${kept.toFixed(1)} MB more kept after one of them`,
        };
      },
    );

    await report.attempt(
      "a streaming document that floods the page is still given the rest of its html, and is loaded again when it leaves its frame",
      "the next piece and the end of the document in the same frame, then a new frame with all of it that is said to draw nothing, and the elements of the document that replaces it",
      async () => {
        const s = await open({ prepare: tapped });
        await s.scene(1, [web("flood", `<!doctype html><h1>flood</h1><a id="elsewhere" href="${ELSEWHERE}">another site</a>`, { streaming: true })]);
        const first = await tappedFrame(s.page, "flood");
        await until("the document's own word", () => (readings(s, "flood").length > 0 ? true : undefined));
        await first.frame.evaluate(() => {
          for (let n = 0; n < 400; n += 1) window.__say(`flood ${n}`);
        });
        await animationFrames(s.page, 3);
        await s.ops({ op: "append_html", id: "flood", chunk: '<p id="more">more</p>' });
        await s.ops({ op: "finish_html", id: "flood" });
        const whole = () => document.readyState === "complete" && document.getElementById("more") !== null;
        await first.frame.waitForFunction(whole);
        const same = (await shownFrame(s.page, "flood")).serial === first.serial;
        const count = readings(s, "flood").length;
        await first.frame.evaluate(() => document.getElementById("elsewhere").click()).catch(() => {});
        const next = await frameAfter(s.page, "flood", first.serial);
        await next.frame.waitForFunction(whole);
        await next.frame.waitForFunction(() => window.__port !== undefined);
        await next.frame.evaluate(() => window.__say("heard again"));
        await until("the elements to be taken back", () => (lastReport(s, "flood").elements.length === 0 ? true : undefined));
        // By then whatever the new frame says would have been passed on.
        await new Promise((resolved) => setTimeout(resolved, 1000));
        const again = readings(s, "flood").slice(count);
        await s.ops({ op: "set_content", id: "flood", content: { kind: "web", html: "<!doctype html><h1>calm</h1>" } });
        const other = await until("a report of another document", () => readings(s, "flood").slice(count + again.length).at(-1));
        await s.page.close();
        return {
          ok: same && again.join("|") === "" && again.length === 1 && other === "calm",
          seen: `completed in the same frame: ${same}; loaded again and told: ${JSON.stringify(again)}; then of another document: ${other}`,
        };
      },
    );

    await report.attempt(
      "a document that sends one huge message each time it is loaded and then leaves its frame holds the page up only once",
      "one message read, however often the document is loaded again",
      async () => {
        const s = await open({ prepare: tapped });
        await s.page.evaluate(() => {
          // What the page reads is counted where it asks for it, and takes as long as a message
          // that is far too large, whatever the speed of the machine.
          const { get } = Object.getOwnPropertyDescriptor(MessageEvent.prototype, "data");
          window.__read = 0;
          Object.defineProperty(MessageEvent.prototype, "data", {
            get() {
              const from = performance.now();
              const data = get.call(this);
              if (data?.elements?.length > 10_000) {
                window.__read += 1;
                while (performance.now() - from < 200);
              }
              return data;
            },
          });
        });
        await s.scene(1, [
          web(
            "again",
            `<!doctype html><h1>again</h1><a id="elsewhere" href="${ELSEWHERE}">another site</a><script>
               const wait = setInterval(() => {
                 if (!window.__port) return;
                 clearInterval(wait);
                 window.__say("huge", 20_000);
                 setTimeout(() => document.getElementById("elsewhere").click(), 1000);
               }, 10);
             </script>`,
          ),
        ]);
        let { serial } = await shownFrame(s.page, "again");
        const loads = 4;
        for (let load = 1; load < loads; load += 1) ({ serial } = await frameAfter(s.page, "again", serial));
        await new Promise((resolved) => setTimeout(resolved, 1500));
        const read = await s.page.evaluate(() => window.__read);
        await s.page.close();
        return { ok: read === 1, seen: `${read} huge messages read over ${loads} loads` };
      },
    );

    // --- what the server may not know ------------------------------------------------------------
    await report.attempt(
      "what a document last said is passed on before the click that is made on it, although its time has not come",
      "the second of two reports in quick succession, and then the point",
      async () => {
        const s = await open({ textMode: true, prepare: tapped });
        await s.scene(1, [web("quick", "<!doctype html><h1>as written</h1>")]);
        const { frame } = await tappedFrame(s.page, "quick");
        await until("the document's own word", () => (readings(s, "quick").length > 0 ? true : undefined));
        await frame.evaluate(() => {
          window.__say("one");
          window.__say("two");
        });
        await animationFrames(s.page, 2);
        await s.page.mouse.click(600, 300);
        const point = await until("the click", () => s.received.findIndex((message) => message.type === "point") + 1 || undefined);
        const before = s.received.slice(0, point - 1).filter((message) => message.type === "elements");
        await s.page.close();
        const last = before.at(-1)?.elements[0]?.label;
        return { ok: last === "two", seen: `the last report before the click reads "${last}"` };
      },
    );

    await report.attempt(
      "a surface that is moved away and back at once is reported again, since the server may have dropped the first report",
      "the same elements with the revision that moved it back",
      async () => {
        const s = await open();
        await s.scene(1, [web("there", "<!doctype html><h1>there</h1>", { placement: LEFT })]);
        await reportOnce(s, "there", "a first report", (last) => last.elements.length === 1);
        const back = s.revision + 2;
        s.tell({ type: "ops", revision: back - 1, ops: [{ op: "place", id: "there", placement: RIGHT }] });
        s.tell({ type: "ops", revision: back, ops: [{ op: "place", id: "there", placement: LEFT }] });
        const again = await reportOnce(s, "there", "a report of the surface moved back", (last) => last.revision === back);
        await s.page.close();
        return { ok: again.elements[0].bounds.x < 0.5, seen: `told again at revision ${again.revision}` };
      },
    );

    // --- a thing in motion ---------------------------------------------------------------------------
    await report.attempt(
      "what is pressed on is asked for as it is at that moment, so a click finds where a moving thing is and not where it was",
      "a report made between the press and the release, with the box where the thing stands then",
      async () => {
        const s = await open({ textMode: true });
        await s.scene(1, [
          web(
            "slow",
            `<!doctype html><style>${LOOKS} @keyframes away { to { transform: translateX(70vw); } }
             h1 { animation: away 12s linear infinite; width: max-content; }</style><h1>on the move</h1>`,
          ),
        ]);
        const first = await reportOnce(s, "slow", "a first report", (last) => last.elements.length === 1);
        await new Promise((resolved) => setTimeout(resolved, 1500));
        const before = s.received.length;
        await s.page.mouse.move(600, 300);
        await s.page.mouse.down();
        const fresh = await until("a report during the press", () =>
          s.received.slice(before).find((message) => message.type === "elements"),
        );
        await s.page.mouse.up();
        const point = await until("the click", () => s.received.find((message) => message.type === "point"));
        const order = s.received.indexOf(point) > s.received.indexOf(fresh);
        const state = await snapshot(s.page);
        await s.page.close();
        const wanted = { x: 600 / state.stage[0], y: 300 / state.stage[1] };
        const moved = fresh.elements[0].bounds.x - first.elements[0].bounds.x;
        return {
          ok: order && moved > 0.03 && near(point.x, wanted.x, 0.001) && near(point.y, wanted.y, 0.001),
          seen: `moved by ${moved.toFixed(3)} of the stage since the first report; the click came after the report: ${order}, at ${point.x.toFixed(3)}, ${point.y.toFixed(3)}`,
        };
      },
    );

    // --- pointing, with the real server and its scene ---------------------------------------------------
    {
      const page = await openShell(context, url);
      const mirror = await openShell(context, url);
      await settle(page, await demo.playUntil("raising the guide"));
      const guide = await shownFrame(page, "guide");
      const step = await guide.frame.evaluate(() => {
        const range = document.createRange();
        range.selectNodeContents(document.querySelectorAll("li")[1]);
        const { left, top, width, height } = range.getBoundingClientRect();
        return [left, top, width, height];
      });
      const [left, top, width, height] = step;
      let lasts = Infinity;
      await report.attempt(
        "a click on a step of the guide marks that step at once, in the page and not in the document",
        `one highlight around the step at ${rounded(step)}, on every page, and the server telling what it was`,
        async () => {
          const nodes = () => guide.frame.evaluate(() => document.querySelectorAll("*").length);
          const before = await nodes();
          const marked = Promise.all([highlighted(page), highlighted(mirror)]);
          // A wait that is given up while the click is still being made is reported by the await.
          marked.catch(() => {});
          await page.mouse.click(left + width / 2, top + height / 2);
          const [[mark, ...others], [mirrored]] = await marked;
          await shot(page, "27-pointed-at-a-step");
          const told = await until("the demo to print what was pointed at", () =>
            demo.lines.find((line) => line.startsWith("pointed: ")),
          );
          lasts = mark.lasts;
          // The step is marked with its number, which stands before its text.
          const [x, y, w, h] = mark.rect;
          const around =
            near(y, top, 1.5) && near(h, height, 1.5) && x < left && x > left - 60 && near(x + w, left + width, 1.5);
          return {
            ok:
              told === 'pointed: list item "Warm the pot, then pour that water away." on guide' &&
              others.length === 0 &&
              mark.surface === "guide" &&
              mark.by === "user" &&
              around &&
              sameRect(mirrored.rect, mark.rect) &&
              (await nodes()) === before,
            seen: `"${told}"; the highlight at ${rounded(mark.rect)}; the same on the other page: ${sameRect(mirrored.rect, mark.rect)}`,
          };
        },
      );
      await report.attempt(
        "the highlight fades and is gone after a moment, and typing still goes to the text line without a click on it",
        "a highlight whose own animation ends within three seconds, none left after that, and the line typed meanwhile printed by the server",
        async () => {
          await page.keyboard.type("bigger, please");
          await page.keyboard.press("Enter");
          await until("the demo to print the typed line", () => demo.printed("text: bigger, please") || undefined);
          await page.waitForFunction(() => document.querySelectorAll(".highlight, .pointed").length === 0);
          const active = (await snapshot(page)).active;
          return {
            ok: active === "text-line" && lasts <= 3000,
            seen: `the line arrived, the keyboard is with ${active}, and the highlight went after the ${lasts} ms it lasts`,
          };
        },
      );
      await report.attempt(
        "where surfaces overlap a click finds what is on top, and where there is nothing it marks nothing",
        "the clock of the timer that lies over the guide, and then a click that leaves only its own dot",
        async () => {
          const box = (await snapshot(page)).surfaces.find((surface) => surface.id === "timer").rect;
          const pointed = () => demo.lines.filter((line) => line.startsWith("pointed: "));
          const marked = highlighted(page);
          marked.catch(() => {});
          await page.mouse.click(box[0] + box[2] / 2, box[1] + box[3] * 0.45);
          const [mark] = await marked;
          await shot(page, "28-pointed-at-the-timer");
          const clock = await until("the second pointing", () => pointed()[1]);
          await page.waitForFunction(() => document.querySelectorAll(".highlight").length === 0);
          await page.mouse.click(box[0] + box[2] * 0.6, 12);
          const empty = await until("the third pointing", () => pointed()[2]);
          await animationFrames(page, 5);
          const left = await page.evaluate(() => document.querySelectorAll(".highlight").length);
          return {
            ok: /^pointed: text "0\d:\d\d" on timer$/.test(clock) && mark.surface === "timer" && empty === "pointed: nothing" && left === 0,
            seen: `"${clock}", marked on the ${mark.surface}; then "${empty}", with ${left} highlights`,
          };
        },
      );
      await mirror.close();
      await page.close();
    }
  } finally {
    await demo.stop();
  }
}
