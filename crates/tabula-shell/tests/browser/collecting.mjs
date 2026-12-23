// What the script in a surface's frame finds in documents that are written in ways that could
// mislead it: ones that use its names for their own things, that lay one thing over another
// without hiding it, and that change by other means than their markup.
import { Demo } from "./demo.mjs";
import { until } from "./harness.mjs";
import { newContext, Scripted, shownFrame, web } from "./shell.mjs";

const PLAIN = "html, body { margin: 0; } body { background: #101418; color: #fff; font: 20px/1.4 system-ui, sans-serif; }";

/** A document with these styles and this body. */
const page = (styles, body) => `<!doctype html><style>${PLAIN} ${styles}</style>${body}`;

/** What a surface was last said to draw, or undefined before that. */
const lastTold = (s, surface) =>
  s.received.findLast((message) => message.type === "elements" && message.surface === surface)?.elements;

/** The labels of it in their order. */
const labels = (s, surface) => lastTold(s, surface)?.map((element) => element.label);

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
  ...[
    ["a grain", `background: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='90' height='90'%3E%3Cfilter id='n'%3E%3CfeTurbulence baseFrequency='.8'/%3E%3C/filter%3E%3Crect width='90' height='90' filter='url(%23n)' opacity='.2'/%3E%3C/svg%3E"); pointer-events: none;`],
    ["a white layer that is blended in", "background: #fff; mix-blend-mode: overlay; pointer-events: none;"],
    ["a black layer with its middle cut out", "background: #000; mask-image: radial-gradient(circle, transparent 60%, #000); pointer-events: none;"],
    ["a blended layer that takes input", "background: #fff; mix-blend-mode: overlay;"],
  ].map(([name, style]) => [
    `${name} over a heading and a text`,
    page(`.over { position: absolute; inset: 0; ${style} }`, `<h1>Heading</h1><p>Text</p><div class="over"></div>`),
    ["Heading", "Text"],
  ]),
  [
    "a see-through image over a heading and a text",
    page(
      "img { position: absolute; inset: 0; width: 100%; height: 100%; pointer-events: none; }",
      `<h1>Heading</h1><p>Text</p><img alt="Dots" src="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='9' height='9'%3E%3Ccircle cx='4' cy='4' r='1' fill='white'/%3E%3C/svg%3E">`,
    ),
    ["Heading", "Text", "Dots"],
  ],
  [
    "what is put into the slots of a component, and what a slot holds when nothing is",
    page(
      "h1, p { margin: 0; font-size: 20px; }",
      `<x-panel><h1 slot="title">Title</h1>loose words<p>A paragraph</p></x-panel>
       <script>
         customElements.define("x-panel", class extends HTMLElement {
           constructor() {
             super();
             this.attachShadow({ mode: "open" }).innerHTML =
               '<slot name="title"></slot><div><slot></slot></div><p style="margin: 0"><slot name="note">Nothing to note</slot></p>';
           }
         });
       </script>`,
    ),
    ["Title", "loose words", "A paragraph", "Nothing to note"],
  ],
  [
    "a component's card that is filled by an image put into it",
    page(
      "img { display: block; width: 200px; height: 110px; }",
      `<x-card><img alt="Photo" src="data:image/gif;base64,R0lGODlhAQABAAAAACwAAAAAAQABAAA="></x-card>
       <script>
         customElements.define("x-card", class extends HTMLElement {
           constructor() {
             super();
             this.attachShadow({ mode: "open" }).innerHTML =
               '<div style="width: 200px; background: #1e3a5f; line-height: 20px"><slot></slot>Caption</div>';
           }
         });
       </script>`,
    ),
    ["Caption", "Photo"],
  ],
  [
    "one thing that is folded away and one that is unfolded, and what has no box of its own",
    page(
      "p { margin: 0; } .bare { display: contents; }",
      `<details><summary>Closed</summary>words <p>A paragraph</p><div class="bare">more words</div></details>
       <details open><summary>Open</summary>Shown words<p>A shown paragraph</p></details>
       <div class="bare"><p>Without a box</p></div>`,
    ),
    ["Closed", "Shown words", "Open", "A shown paragraph", "Without a box"],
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

/** Rows of cells that all read the same, so that only where one stands says which it is. */
const table = (rows, cells) =>
  page(
    "body { font: 8px/1 system-ui, sans-serif; } table { border-collapse: collapse; } td { height: 10px; width: 40px; padding: 0; }",
    `<table>${`<tr>${"<td>ok</td>".repeat(cells)}</tr>`.repeat(rows)}</table>`,
  );

/** Documents in which things read the same, with the kind or kinds to look at and what is told of each of it. */
const ALIKE = [
  [
    "circles around each other, of which the largest and the smallest are not told",
    page(
      "svg { display: block; height: 100vh; }",
      `<svg viewBox="0 0 200 200">${[99, 70, 50, 30, 1].map((r) => `<circle cx="100" cy="100" r="${r}" fill="none" stroke="#fff"/>`).join("")}</svg>`,
    ),
    "shape",
    ["circle 2/5", "circle 3/5", "circle 4/5"],
  ],
  [
    "circles in an icon, which is told as a whole, before and after one in a drawing",
    page(
      "svg { display: block; }",
      ["20", "400", "20"].map((side) => `<svg width="${side}" height="${side}" viewBox="0 0 20 20"><circle cx="10" cy="10" r="9" fill="#fff"/></svg>`).join(""),
    ),
    "shape",
    ["circle 2/3"],
  ],
  [
    "bars of a chart, of which two are too low to be told",
    page(
      "svg { display: block; }",
      `<svg width="700" height="400">${[300, 200, 3, 400, 150, 2, 350].map((height, n) => `<rect x="${n * 100}" y="${400 - height}" width="80" height="${height}" fill="#fff"/>`).join("")}</svg>`,
    ),
    "shape",
    ["rectangle 1/7", "rectangle 2/7", "rectangle 4/7", "rectangle 5/7", "rectangle 7/7"],
  ],
  [
    "drawings after cards and a line that each have one as an icon",
    page(
      "div { width: 300px; padding: 10px; margin: 4px; background: #357; } svg { width: 16px; height: 16px; } .chart { display: block; width: 300px; height: 150px; }",
      ((drawing) =>
        `${["One", "Two"].map((words) => `<div>${drawing}<p>${words}</p></div>`).join("")}<p>${drawing} a line of text</p>${drawing.replace("<svg", '<svg class="chart"').repeat(2)}`)(
        `<svg viewBox="0 0 20 10">${Array.from({ length: 30 }, (_, n) => `<circle cx="${n % 10 * 2 + 1}" cy="${Math.floor(n / 10) * 3 + 2}" r="0.8" fill="#fff"/>`).join("")}</svg>`,
      ),
    ),
    "drawing",
    ["drawing 4/5", "drawing 5/5"],
  ],
  [
    "items of which some cannot be seen and one reads as nothing else does",
    page(
      "ul { margin: 0; } .cover { position: absolute; left: 0; top: 0; width: 100%; height: 28px; background: #123; } li { height: 28px; }",
      `<ul><li>same</li><li>same</li><li>other</li><li style="opacity: 0">same</li><li>same</li><li style="position: absolute; top: -90px">same</li></ul><div class="cover"></div>`,
    ),
    "list_item",
    ["same 1/2", "other", "same 2/2"],
  ],
  [
    "long items that differ only past what is told of them",
    page("ul { margin: 0; }", `<ul>${["one", "two"].map((end) => `<li>${"long ".repeat(20)}${end}</li>`).join("")}</ul>`),
    "list_item",
    [1, 2].map((nth) => `${"long ".repeat(20).slice(0, 79)}… ${nth}/2`),
  ],
  [
    "a circle beside an illustration of more circles than are counted, and words that are",
    page(
      "svg { display: block; float: left; }",
      `<svg width="400" height="400" viewBox="0 0 20 20"><circle cx="8" cy="8" r="7" fill="#fff"/><text x="2" y="19" font-size="2" fill="#fff">A</text><text x="12" y="19" font-size="2" fill="#fff">A</text></svg>
       <svg width="400" height="400" viewBox="0 0 20 20">${Array.from({ length: 400 }, (_, n) => `<circle cx="${n % 20}" cy="${Math.floor(n / 20)}" r="0.4" fill="#fff"/>`).join("")}</svg>`,
    ),
    ["shape", "text"],
    ["circle", "A 1/2", "A 2/2"],
  ],
  [
    "a document that is too large for all of it to be looked through",
    page("ul { margin: 0; }", `<ul><li>same</li><li>same</li></ul>${"<i hidden></i>".repeat(3100)}`),
    "list_item",
    ["same", "same"],
  ],
];

/** A document that takes note of every port its scripts can come by while it is written. */
const PROWLER = page(
  "",
  `<script>
     const caught = [];
     const note = (how, value) => { if (value instanceof MessagePort) caught.push(how); };
     note("event", window.event?.target);
     Error.prepareStackTrace = (error, sites) => sites;
     for (const site of new Error().stack) {
       note("this", site.getThis());
       if (site.getFunction()?.name === "port.onmessage") caught.push("function");
     }
     delete Error.prepareStackTrace;
     let own = "lost";
     addEventListener("mine", () => { own = window.event?.type; });
     dispatchEvent(new Event("mine"));
     document.write("<h1>" + (caught.join(", ") || "nothing") + "; " + own + "</h1>");
   </script>`,
);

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

    await report.attempt(
      "what reads the same is told by its place among all of it that can be seen, told or not",
      `the right places in each of ${ALIKE.length} documents`,
      async () => {
        const s = await Scripted.open(context, url);
        const wrong = [];
        for (const [index, [name, html, kind, wanted]] of ALIKE.entries()) {
          await s.scene(index + 1, [web(`a${index}`, html)]);
          const places = () =>
            lastTold(s, `a${index}`)
              ?.filter((element) => [kind].flat().includes(element.kind))
              .map(({ label, alike }) => (alike ? `${label} ${alike.nth}/${alike.of}` : label));
          await until(name, () => JSON.stringify(places()) === JSON.stringify(wanted) || undefined).catch(() => {
            wrong.push(`${name}: told ${JSON.stringify(places())} for ${JSON.stringify(wanted)}`);
          });
        }
        await s.page.close();
        return outcome(ALIKE, wrong);
      },
    );

    await report.attempt(
      "of a table with more rows and cells than are told, each one told is told by its place among all of them",
      "65 rows, and 100 cells in tens, each with the number that where it is drawn comes to",
      async () => {
        const s = await Scripted.open(context, url);
        await s.scene(1, [
          web("rows", table(65, 2), { placement: { kind: "region", x: 0, y: 0, w: 0.5, h: 1 } }),
          web("cells", table(10, 10), { placement: { kind: "region", x: 0.5, y: 0, w: 0.5, h: 1 } }),
        ]);
        const reported = (surface, kind) =>
          until(`the report of the ${surface}`, () => lastTold(s, surface)?.filter((element) => element.kind === kind));
        const [rows, cells] = [await reported("rows", "table_row"), await reported("cells", "table_cell")];
        const drawn = {};
        for (const surface of ["rows", "cells"]) {
          const { frame } = await shownFrame(s.page, surface);
          drawn[surface] = await frame.evaluate((name) => {
            return [...document.querySelectorAll(name === "rows" ? "tr" : "td")].map((element) => {
              const { left, top } = element.getBoundingClientRect();
              return [left / innerWidth, top / innerHeight];
            });
          }, surface);
        }
        await s.page.close();
        const misplaced = (told, from, places) =>
          told.filter(({ bounds, alike }) => {
            const [x, y] = places[(alike?.nth ?? 0) - 1] ?? [];
            const near = Math.abs(from + x / 2 - bounds.x) < 0.001 && Math.abs(y - bounds.y) < 0.001;
            return !near || alike.of !== places.length;
          });
        const wrong = [...misplaced(rows, 0, drawn.rows), ...misplaced(cells, 0.5, drawn.cells)];
        return {
          ok: rows.length === 64 && cells.length === 54 && wrong.length === 0,
          seen: `${rows.length} rows and ${cells.length} cells told, of which in the wrong place: ${JSON.stringify(wrong.slice(0, 3))}`,
        };
      },
    );

    await report.attempt(
      "a script finds no way to the port its document came by, and still finds its own events",
      "nothing caught, and the event that the document sent itself",
      async () => {
        const documents = [{ name: "a prowling document", html: PROWLER, wanted: ["nothing; mine"] }];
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
