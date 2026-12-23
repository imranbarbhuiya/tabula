// The regression test of the shell page: drives the real page in headless Chromium against the
// demo server and checks what it does.
//
//   cargo build -p tabula-shell --example demo
//   node crates/tabula-shell/tests/browser/check.mjs [path/to/demo]
//
// Playwright is taken from normal module resolution, or from the install whose `playwright`
// directory TABULA_PLAYWRIGHT names. Screenshots go to TABULA_BROWSER_ARTIFACTS, or to a new
// temporary directory. Exits 0 when every check passed, 1 when one failed, and 2 when the
// browser or the demo could not be started, in which case nothing was checked.
import { join } from "node:path";
import { collecting } from "./collecting.mjs";
import { elements } from "./elements.mjs";
import { artifactsDirectory, demoBinary, launch, loadPlaywright, Report } from "./harness.mjs";
import { host } from "./host.mjs";
import { isolation } from "./isolation.mjs";
import { scripted } from "./scripted.mjs";
import { newContext } from "./shell.mjs";
import { walk } from "./walk.mjs";

/**
 * What every part of the check is given.
 *
 * @typedef {object} Run
 * @property {import("playwright").BrowserContext} context A context of its own.
 * @property {Report} report
 * @property {string} binary The demo.
 * @property {(page: import("playwright").Page, name: string) => Promise<void>} shot Saves a screenshot.
 */

const PARTS = [
  ["the demo, step by step", walk],
  ["scenes played by the check", scripted],
  ["what is drawn, and pointing at it", elements],
  ["documents that are hard to look through", collecting],
  ["what a surface can reach", isolation],
  ["the name the server answers to", host],
];

let binary;
let browser;
try {
  binary = demoBinary();
  const { chromium } = await loadPlaywright();
  browser = await launch(chromium);
} catch (error) {
  console.error(`Nothing was checked: ${error.message}`);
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
  for (const [name, part] of PARTS) {
    console.log(`\n== ${name}`);
    const context = await newContext(browser, errors);
    try {
      await part({ context, report, binary, shot });
    } catch (error) {
      report.check(`${name}: ran to its end`, {
        ok: false,
        expected: "every step to complete",
        seen: error.stack,
      });
      for (const [index, page] of context.pages().entries()) {
        await shot(page, `failed-${name.replaceAll(/\W+/g, "-")}-${index}`).catch(() => {});
      }
    } finally {
      await context.close();
    }
  }
  report.check("no page or surface threw an error that nothing caught", {
    ok: errors.length === 0,
    expected: "no uncaught error",
    seen: errors.length === 0 ? "no uncaught error" : errors.join(" | "),
  });
} finally {
  await browser.close();
}

console.log(`\nscreenshots: ${artifacts}`);
process.exit(report.conclude() ? 0 : 1);
