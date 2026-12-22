// The server's check of the name it is addressed by, as a browser meets it.
import { createServer } from "node:http";
import { Demo } from "./demo.mjs";
import { REBOUND_NAME } from "./harness.mjs";
import { openShell, snapshot } from "./shell.mjs";

const REFUSAL = "the shell answers only to its own address, a loopback address or localhost";

/** Asks for the socket and for each path from whatever document this runs in. */
async function knock() {
  const socket = await new Promise((resolved) => {
    const ws = new WebSocket(`ws://${location.host}/ws`);
    ws.onopen = () => {
      ws.close();
      resolved("reached");
    };
    ws.onerror = () => resolved("refused");
  });
  const statuses = [];
  for (const path of ["/", "/main.js", "/surface", "/ws"]) {
    statuses.push(await fetch(path).then((response) => response.status, (error) => String(error)));
  }
  return { origin: location.origin, socket, statuses };
}

/** @param {import("./check.mjs").Run} run */
export async function host({ context, report, binary, shot }) {
  let demo = new Demo(binary);
  let impostor;
  try {
    const url = await demo.url();
    const { port, host: address } = new URL(url);
    const rebound = `http://${REBOUND_NAME}:${port}`;
    const page = await openShell(context, url);

    const visitor = await context.newPage();
    const handshakes = [];
    visitor.on("console", (message) => handshakes.push(message.text()));
    const answers = [];
    for (const path of ["/main.js", "/surface", "/ws", "/missing.js", "/"]) {
      const response = await visitor.goto(`${rebound}${path}`);
      answers.push({ path, status: response.status(), body: await response.text() });
    }
    await shot(visitor, "22-host-other-name-refused");
    report.check("under a name that is not its own the server answers a browser's every request with 403", {
      ok: answers.every((answer) => answer.status === 403 && answer.body === REFUSAL),
      expected: `403 and "${REFUSAL}" for every path`,
      seen: `navigating to ${rebound}: ${answers.map((answer) => `${answer.path} → ${answer.status}`).join(", ")}; body "${answers[0].body}"`,
    });

    const local = await context.newPage();
    const served = await local.goto(`http://localhost:${port}/`);
    await local
      .waitForFunction(() => document.documentElement.dataset.connected === "true" && Number(document.documentElement.dataset.revision) >= 0)
      .catch(() => {});
    const [localState, own] = [await snapshot(local), await snapshot(page)];
    await shot(local, "23-host-localhost");
    await local.close();
    report.check("the same server answers the browser under localhost and under its own address", {
      ok: served.status() === 200 && localState.connected === "true" && own.connected === "true" && localState.revision === own.revision,
      expected: `200 and a connected page at revision ${own.revision} under localhost, as under ${address}`,
      seen: [
        `http://localhost:${port}/ → ${served.status()}, connected: ${localState.connected}, at revision ${localState.revision}`,
        `the page at ${address} is connected: ${own.connected}`,
      ].join("; "),
    });
    await page.close();

    // DNS rebinding as the browser lives it: a document is loaded under a name from some other
    // server, and then that name leads to the shell. Here the other server takes the shell's
    // port on this machine while the shell is down, which also keeps the browser's own
    // local-network checks out of the way, so that the request really arrives. The same
    // sequence under localhost is the control.
    await demo.stop();
    impostor = createServer((request, response) => {
      response.writeHead(200, { "content-type": "text/html" });
      response.end("<!doctype html><title>served by another server</title>");
    });
    await new Promise((resolved) => impostor.listen(Number(port), "127.0.0.1", resolved));
    const friend = await context.newPage();
    await visitor.goto(`${rebound}/`);
    await friend.goto(`http://localhost:${port}/`);
    const titles = [await visitor.title(), await friend.title()];
    await new Promise((resolved) => {
      impostor.close(resolved);
      impostor.closeAllConnections();
    });
    demo = new Demo(binary, address);
    await demo.url();
    const attack = await visitor.evaluate(knock);
    const control = await friend.evaluate(knock);
    const handshake = handshakes.find((line) => line.includes("WebSocket connection"))?.split("failed: ")[1] ?? "no failure logged";
    report.check("a document whose name is re-pointed at the shell (DNS rebinding) is refused the socket and every path", {
      ok:
        titles.every((title) => title === "served by another server") &&
        attack.origin === rebound &&
        attack.socket === "refused" &&
        handshake.includes("Unexpected response code: 403") &&
        attack.statuses.join() === "403,403,403,403",
      expected: `a document of origin ${rebound} to be refused the socket with 403, and 403 for /, /main.js, /surface and /ws`,
      seen: [
        `document of origin ${attack.origin}, first served by another server on the same port: WebSocket ${attack.socket} (${handshake})`,
        `fetch of /, /main.js, /surface, /ws → ${attack.statuses.join(", ")}`,
      ].join("; "),
    });
    report.check("the same sequence under localhost reaches the shell, so only the name was refused", {
      ok: control.origin === `http://localhost:${port}` && control.socket === "reached" && control.statuses.join() === "200,200,200,400",
      expected: `a document of origin http://localhost:${port} to reach the socket, and 200, 200, 200, 400 for the paths`,
      seen: [
        `document of origin ${control.origin}: WebSocket ${control.socket}`,
        `fetch of /, /main.js, /surface, /ws → ${control.statuses.join(", ")}`,
      ].join("; "),
    });
  } finally {
    impostor?.close();
    await demo.stop();
  }
}
