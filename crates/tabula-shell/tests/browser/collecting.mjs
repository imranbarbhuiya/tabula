// What the script in a surface's frame finds in documents that are written in ways that could
// mislead it: ones that use its names for their own things, that lay one thing over another
// without hiding it, and that change by other means than their markup.
import { Demo } from "./demo.mjs";
import { until } from "./harness.mjs";
import { newContext, Scripted, shownFrame, web } from "./shell.mjs";

const PLAIN = "html, body { margin: 0; } body { background: #101418; color: #fff; font: 20px/1.4 system-ui, sans-serif; }";

/** A document with these styles and this body. */
const page = (styles, body) => `<!doctype html><style>${PLAIN} ${styles}</style>${body}`;

/** What a surface was last said to draw, as the labels in their order, or undefined before that. */
const labels = (s, surface) =>
  s.received
    .findLast((message) => message.type === "elements" && message.surface === surface)
    ?.elements.map((element) => element.label);

/** Every global that a document's script can declare anew and that looking through it needs. */
const NAMES = [
  ...["Array", "Boolean", "JSON", "Map", "Math", "Number", "Object", "Set", "String", "WeakMap"],
  ...["Document", "Element", "Event", "EventTarget", "Function", "MessageEvent", "MessagePort", "MutationObserver"],
  ...["CharacterData", "CSSStyleSheet", "HTMLCanvasElement", "Node", "Range", "ShadowRoot"],
  ...["addEventListener", "clearTimeout", "console", "getComputedStyle", "innerHeight", "innerWidth", "parent"],
  ...["performance", "requestAnimationFrame", "setTimeout"],
];

/** Documents whose scripts and markup go by names that looking through a document goes by too. */
const NAMESAKES = [
  ["class Node {}", "<script>class Node {}</script>"],
  ["const performance = [1, 2, 3]", "<script>const performance = [1, 2, 3];</script>"],
  ["innerWidth and Element assigned to", "<script>innerWidth = 3; Element = null; getComputedStyle = () => null;</script>"],
  [`all of ${NAMES.length} globals declared`, NAMES.map((name) => `<script>const ${name} = "mine";</script>`).join("")],
  [
    "fields of a form and an image named like what a node has",
    `<form>${["childNodes", "localName", "getAttribute", "shadowRoot", "contains", "parentElement", "textContent"]
      .map((name) => `<input name="${name}" type="hidden">`)
      .join("")}</form><img name="body" hidden><img name="getAnimations" hidden>`,
  ],
];

/**
 * Documents in which one thing lies over or around another, with what can be seen in each of
 * them. The first ones look as if they hid something and do not.
 */
const LAYERED = [
  [
    "a body that hides its overflow and has no height, around what is positioned",
    page("body { overflow: hidden; } h1 { position: absolute; margin: 0; left: 40px; top: 40px; }", "<h1>Placed</h1>"),
    ["Placed"],
  ],
  [
    "a wrapper of no height that what is positioned in it is not positioned against",
    page(
      ".wrapper { height: 0; overflow: hidden; } .placed { position: absolute; left: 40px; top: 40px; margin: 0; }",
      `<div class="wrapper"><p>folded away</p><p class="placed">Placed</p></div>`,
    ),
    ["Placed"],
  ],
  [
    "what is fixed in a wrapper that cuts off only what is not",
    page(
      ".wrapper { position: relative; height: 0; overflow: hidden; } .fixed { position: fixed; left: 40px; top: 40px; margin: 0; }",
      `<div class="wrapper"><p class="fixed">Fixed</p></div>`,
    ),
    ["Fixed"],
  ],
  [
    "a wrapper that cuts off to the side only",
    page(".wrapper { height: 0; overflow-x: clip; } p { margin: 0; }", `<div class="wrapper"><p>Hanging down</p></div>`),
    ["Hanging down"],
  ],
  [
    "words that take no mouse input over a solid picture of a sibling",
    page(
      ".ground { position: absolute; inset: 0; background: #1e3a5f; } h1 { position: relative; pointer-events: none; }",
      `<div class="ground"></div><h1>On top</h1>`,
    ),
    ["On top"],
  ],
  [
    "a vignette that lets everything through",
    page(
      ".vignette { position: absolute; inset: 0; background: radial-gradient(circle, transparent 40%, rgba(0, 0, 0, 0.5)); }",
      `<h1>Under a vignette</h1><div class="vignette"></div>`,
    ),
    ["Under a vignette"],
  ],
  [
    "a tip that reaches out of its solid card over a line of text",
    page(
      `.card { position: absolute; left: 0; top: 60px; width: 300px; height: 40px; background: #1e3a5f; }
       .tip { position: absolute; left: 0; top: -60px; width: 300px; height: 40px; } p { margin: 0; }`,
      `<p>Under the tip</p><div class="card">Card<div class="tip"></div></div>`,
    ),
    ["Under the tip", "Card"],
  ],
  [
    "a row whose words stand apart from each other",
    page("ul { margin: 0; padding: 0 40px; } li { display: flex; justify-content: space-between; }", "<ul><li><span>Flour</span><span>200 g</span></li></ul>"),
    ["Flour · 200 g"],
  ],
  // What is hidden stays so.
  [
    "a gradient that lets nothing through",
    page(".cover { position: absolute; inset: 0; background: linear-gradient(#123, rgb(40, 60, 80)); }", `<h1>Under a cover</h1><div class="cover"></div>`),
    [],
  ],
  [
    "a picture as a background",
    page(
      `.cover { position: absolute; inset: 0; background: linear-gradient(transparent, transparent),
         url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='9' height='9'%3E%3Crect width='9' height='9' fill='navy'/%3E%3C/svg%3E"); }`,
      `<h1>Under a picture</h1><div class="cover"></div>`,
    ),
    [],
  ],
  [
    "slides that take no mouse input, one on top of the other",
    page(
      "section { position: absolute; inset: 0; background: #1e3a5f; pointer-events: none; }",
      "<section><h1>First</h1></section><section><h1>Second</h1></section>",
    ),
    ["Second"],
  ],
  [
    "a wrapper of no height that what is positioned in it is positioned against",
    page(
      `.wrapper { position: relative; height: 0; overflow: hidden; } .turned { transform: translateX(0); height: 0; overflow: hidden; }
       .placed { position: absolute; left: 40px; top: 40px; } .fixed { position: fixed; left: 40px; top: 80px; }`,
      `<h1>Seen</h1><div class="wrapper"><p class="placed">cut off</p></div><div class="turned"><p class="fixed">cut off</p></div>`,
    ),
    ["Seen"],
  ],
];

/** A document with one thing of every kind, and a drawing with a shape of every colour. */
const COLOURS = {
  red: "#dc2626",
  orange: "#f97316",
  yellow: "#facc15",
  green: "#22c55e",
  teal: "#14b8a6",
  blue: "#3b82f6",
  purple: "#9333ea",
  pink: "#ec4899",
  brown: "#78350f",
  black: "#0a0a0a",
  grey: "#808080",
  white: "#ffffff",
};
const EVERYTHING = page(
  "main { display: grid; gap: 8px; padding: 8px; } .card { background: #334155; padding: 8px; } svg { width: 90vw; height: 40vh; }",
  `<main><h1>Heading</h1><p>Text</p><ul><li>Item</li></ul>
   <table><tr><td>Cell</td><td>Other cell</td></tr></table>
   <img alt="Image" width="40" height="40" src="data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAA=">
   <div class="card">Card</div>
   <svg viewBox="0 0 120 20" aria-label="Drawing">${Object.entries(COLOURS)
     .map(([name, color], index) => `<rect x="${index * 10}" width="9" height="20" fill="${color}"><title>${name}</title></rect>`)
     .join("")}</svg></main>`,
);

/** @param {import("./check.mjs").Run} run */
export async function collecting({ context, report, binary }) {
  const demo = new Demo(binary);
  try {
    const url = await demo.url();

    /** Shows each document in a cell of a grid and says which are never told as they should be. */
    const mistold = async (documents) => {
      const s = await Scripted.open(context, url);
      const across = Math.ceil(Math.sqrt(documents.length));
      const surfaces = documents.map(({ html }, index) => {
        const [x, y] = [index % across, Math.floor(index / across)].map((cell) => cell / across);
        return web(`d${index}`, html, { placement: { kind: "region", x, y, w: 1 / across, h: 1 / across } });
      });
      await s.scene(1, surfaces);
      const wrong = [];
      for (const [index, { name, wanted }] of documents.entries()) {
        const right = () => JSON.stringify(labels(s, `d${index}`)) === JSON.stringify(wanted);
        await until(name, () => right() || undefined).catch(() => {
          wrong.push(`${name}: told ${JSON.stringify(labels(s, `d${index}`))} for ${JSON.stringify(wanted)}`);
        });
      }
      await s.page.close();
      return wrong;
    };
    const outcome = (documents, wrong) => ({
      ok: wrong.length === 0,
      seen: wrong.length === 0 ? `all ${documents.length} documents as they are drawn` : wrong.join(" | "),
    });

    // --- a document's own names ------------------------------------------------------------------
    await report.attempt(
      "a document may use any name for its own things and is looked through all the same, again and again",
      `the heading of each of ${NAMESAKES.length} documents, and then what each changes it to`,
      async () => {
        const documents = NAMESAKES.map(([name, own]) => ({
          name,
          html: page("", `<h1>before</h1>
            <script>{ const heading = document.querySelector("h1"); setTimeout(() => { heading.textContent = "after"; }, 1500); }</script>${own}`),
          wanted: ["after"],
        }));
        return outcome(documents, await mistold(documents));
      },
    );

    await report.attempt(
      "a look that fails, or that a document keeps from coming, does not keep the later ones from coming",
      "what each document reads once it has mended what it broke",
      async () => {
        const documents = [
          [
            "a method that throws for a while",
            `const { filter } = Array.prototype;
             setTimeout(() => { Array.prototype.filter = () => { throw new Error("broken"); }; h.textContent = "during"; }, 800);
             setTimeout(() => { Array.prototype.filter = filter; h.textContent = "after"; }, 1600);`,
          ],
          [
            "every timer cleared",
            `setTimeout(() => {
               h.textContent = "during";
               // By then the frame has been told of the change, and waits to look at it.
               setTimeout(() => {
                 for (let id = 0; id < 1000; id += 1) clearTimeout(id);
                 setTimeout(() => { h.textContent = "after"; }, 2500);
               });
             }, 800);`,
          ],
        ].map(([name, script]) => ({ name, html: page("", `<h1 id="h">before</h1><script>${script}</script>`), wanted: ["after"] }));
        return outcome(documents, await mistold(documents));
      },
    );

    // --- what lies over what -----------------------------------------------------------------------
    await report.attempt(
      "what can be seen in a document is told however it is laid out, and what is hidden is not",
      `the right things of each of ${LAYERED.length} documents`,
      async () => {
        const documents = LAYERED.map(([name, html, wanted]) => ({ name, html, wanted }));
        return outcome(documents, await mistold(documents));
      },
    );

    // --- the words -----------------------------------------------------------------------------------
    await report.attempt(
      "the page knows every word that a document's things and colours are given in its frame",
      "all nine kinds and all twelve colours passed on, each for the thing it was meant for",
      async () => {
        const s = await Scripted.open(context, url);
        await s.scene(1, [web("all", EVERYTHING)]);
        const told = await until("a report", () =>
          s.received.findLast((message) => message.type === "elements" && message.elements.length > 0),
        );
        await s.page.close();
        const kinds = [...new Set(told.elements.map((element) => element.kind))].sort().join(", ");
        const colors = told.elements.filter((element) => element.kind === "shape").map(({ label, color }) => [label, color]);
        const wrong = colors.filter(([label, color]) => label !== color);
        return {
          ok:
            kinds === "card, drawing, heading, image, list_item, shape, table_cell, table_row, text" &&
            colors.length === Object.keys(COLOURS).length &&
            wrong.length === 0,
          seen: `kinds: ${kinds}; ${colors.length} colours, of which wrong: ${JSON.stringify(wrong)}`,
        };
      },
    );

    // --- what changes without the markup ----------------------------------------------------------
    await report.attempt(
      "a document that is scrolled is told as it then stands, and so is what changes or is scrolled in a shadow root",
      "the last items in place of the first ones, both times, and the new words in the shadow root",
      async () => {
        const s = await Scripted.open(context, url);
        const list = `<ul style="height: 90px; margin: 0; overflow: auto">${Array.from({ length: 40 }, (_, n) => `<li style="height: 30px">item ${n}</li>`).join("")}</ul>`;
        await s.scene(1, [
          web("light", page("", list), { placement: { kind: "region", x: 0, y: 0, w: 0.5, h: 1 } }),
          web("shadow", page("", `<div id="host"></div><script>host.attachShadow({ mode: "open" }).innerHTML = \`<h1>before</h1>${list}\`;</script>`), {
            placement: { kind: "region", x: 0.5, y: 0, w: 0.5, h: 1 },
          }),
        ]);
        const reads = (surface, label) =>
          until(`"${label}" on ${surface}`, () => (labels(s, surface)?.includes(label) ? labels(s, surface) : undefined));
        await reads("light", "item 0");
        await reads("shadow", "item 0");
        const [light, shadow] = [(await shownFrame(s.page, "light")).frame, (await shownFrame(s.page, "shadow")).frame];
        await light.evaluate(() => {
          document.querySelector("ul").scrollTop = 1e6;
        });
        const scrolled = await reads("light", "item 39");
        await shadow.evaluate(() => {
          host.shadowRoot.querySelector("h1").textContent = "after";
        });
        await reads("shadow", "after");
        await shadow.evaluate(() => {
          host.shadowRoot.querySelector("ul").scrollTop = 1e6;
        });
        const inShadow = await reads("shadow", "item 39");
        await s.page.close();
        return {
          ok: !scrolled.includes("item 0") && !inShadow.includes("item 0"),
          seen: `${scrolled.join(", ")}; in the shadow root ${inShadow.join(", ")}`,
        };
      },
    );

    await report.attempt(
      "a change is told as soon beside a style that has long been animating as in a document that is still",
      "a report within 300 ms of a change after half a minute, on a clock that the check moves",
      async () => {
        const errors = [];
        const timed = await newContext(context.browser(), errors);
        try {
          await timed.clock.install();
          const s = await Scripted.open(timed, url);
          const pulsing = page(
            "@keyframes pulse { to { opacity: 0.4; } } #dot { width: 20px; height: 20px; background: #f87171; animation: pulse 1s infinite alternate; }",
            `<h1 id="h">before</h1><div id="dot"></div>`,
          );
          await s.scene(1, [web("pulse", pulsing)]);
          const { frame } = await shownFrame(s.page, "pulse");
          await frame.waitForFunction(() => document.readyState === "complete");
          // It stands still from here on, but for when it is told to run.
          await timed.clock.pauseAt(Date.now() + 10_000);
          await timed.clock.runFor(30_000);
          await until("the first report", () => labels(s, "pulse"));
          await frame.evaluate(() => {
            h.textContent = "after";
          });
          await timed.clock.runFor(300);
          // What is not on its way now never comes.
          await until("the report of the change", () => (labels(s, "pulse")[0] === "after" ? true : undefined));
          return { ok: errors.length === 0, seen: `told by then, with ${errors.length} errors` };
        } finally {
          await timed.close();
        }
      },
    );
  } finally {
    await demo.stop();
  }
}
