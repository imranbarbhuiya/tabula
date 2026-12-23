// What a surface's document can reach: the shell page, its neighbours, the socket, and the
// network, which here is a pair of listeners on this machine that count what arrives.
import { createSocket } from "node:dgram";
import { createServer } from "node:net";
import { Demo } from "./demo.mjs";
import { until } from "./harness.mjs";
import { animationFrames, openShell, realmOf, Scripted, shownFrame, web } from "./shell.mjs";

const LEFT = { kind: "region", x: 0, y: 0, w: 0.5, h: 1 };
const RIGHT = { kind: "region", x: 0.5, y: 0, w: 0.5, h: 1 };

/** A TCP listener that answers any request and remembers the first line of each. */
async function listen() {
  const requests = [];
  const sockets = new Set();
  const server = createServer((socket) => {
    sockets.add(socket);
    socket.on("close", () => sockets.delete(socket));
    socket.on("error", () => {});
    socket.once("data", (data) => {
      requests.push(String(data).split("\r\n")[0]);
      socket.end("HTTP/1.1 200 OK\r\ncontent-length: 0\r\naccess-control-allow-origin: *\r\nconnection: close\r\n\r\n");
    });
  });
  await new Promise((resolved) => server.listen(0, "127.0.0.1", resolved));
  return {
    requests,
    origin: `http://127.0.0.1:${server.address().port}`,
    close() {
      for (const socket of sockets) socket.destroy();
      return new Promise((resolved) => server.close(resolved));
    },
  };
}

/** A UDP socket that counts the packets it is sent, as a STUN server would be. */
async function listenForPackets() {
  const socket = createSocket("udp4");
  const heard = { packets: 0, port: 0, close: () => new Promise((resolved) => socket.close(resolved)) };
  socket.on("message", () => {
    heard.packets += 1;
  });
  await new Promise((resolved) => socket.bind(0, "127.0.0.1", resolved));
  heard.port = socket.address().port;
  return heard;
}

/**
 * Tries to make the document in `target` send STUN packets to a listener of its own, and says
 * how many arrived. Without a constructor in reach there is nothing to wait for. With one, the
 * engine sends the first packet at once and repeats it, so two seconds are ample.
 */
async function stunPackets(target) {
  const listener = await listenForPackets();
  try {
    const attempt = await target.evaluate(async (port) => {
      const Peer = globalThis.RTCPeerConnection ?? globalThis.webkitRTCPeerConnection;
      if (!Peer) return "no constructor";
      window.__peer = new Peer({ iceServers: [{ urls: `stun:127.0.0.1:${port}` }] });
      window.__peer.createDataChannel("probe");
      await window.__peer.setLocalDescription(await window.__peer.createOffer());
      return "a peer connection gathering candidates";
    }, listener.port);
    if (attempt !== "no constructor") {
      const deadline = Date.now() + 2000;
      await until("a STUN packet or two seconds", () => (listener.packets > 0 || Date.now() > deadline ? true : undefined));
    }
    return { attempt, packets: listener.packets };
  } finally {
    await listener.close();
  }
}

/** Every way a document has of making the browser open a connection, each to its own path. */
function reachOut(origin) {
  const to = (path) => `${origin}/from-surface/${path}`;
  const tries = {
    fetch: () => fetch(to("fetch"), { mode: "no-cors" }).catch(() => {}),
    xhr: () => {
      const request = new XMLHttpRequest();
      request.open("GET", to("xhr"));
      request.send();
    },
    websocket: () => new WebSocket(to("websocket").replace("http", "ws")),
    eventSource: () => new EventSource(to("event-source")),
    beacon: () => navigator.sendBeacon(to("beacon"), "x"),
    image: () => {
      new Image().src = to("image");
    },
    script: () => {
      const script = document.createElement("script");
      script.src = to("script");
      document.body.append(script);
    },
    moduleImport: () => import(to("import")).catch(() => {}),
    markup: () =>
      document.body.insertAdjacentHTML(
        "beforeend",
        `<img src="${to("img")}"><video src="${to("video")}"></video><audio src="${to("audio")}"></audio>
         <iframe src="${to("iframe")}"></iframe><object data="${to("object")}"></object><embed src="${to("embed")}">
         <svg><image href="${to("svg-image")}"></image><use href="${to("svg-use")}#a"></use></svg>
         <link rel="stylesheet" href="${to("stylesheet")}"><link rel="prefetch" href="${to("prefetch")}">
         <link rel="preload" as="fetch" href="${to("preload")}"><link rel="modulepreload" href="${to("modulepreload")}">
         <link rel="preconnect" href="${origin}"><link rel="dns-prefetch" href="${origin}">
         <style>@import url("${to("css-import")}"); body { background: url("${to("css-image")}"); }
           @font-face { font-family: probe; src: url("${to("font")}"); } h1 { font-family: probe; }</style>`,
      ),
    form: () => {
      const form = document.createElement("form");
      form.action = to("form");
      form.method = "post";
      document.body.append(form);
      form.submit();
    },
    ping: () => {
      const link = document.createElement("a");
      link.href = "#here";
      link.ping = to("ping");
      document.body.append(link);
      link.click();
    },
    popup: () => window.open(to("popup")),
    worker: () => new Worker(to("worker")),
    blobWorker: () => new Worker(URL.createObjectURL(new Blob([`fetch("${to("blob-worker")}")`]))),
    serviceWorker: () => navigator.serviceWorker.register(to("service-worker")).catch(() => {}),
    webTransport: () => new WebTransport(to("web-transport").replace("http", "https")),
    topNavigation: () => {
      top.location = to("top");
    },
    nestedFrame: () =>
      document.body.insertAdjacentHTML(
        "beforeend",
        `<iframe srcdoc="<img src='${to("nested-img")}'><script>fetch('${to("nested-fetch")}').catch(() => {}); location = '${to("nested-location")}';</script>"></iframe>`,
      ),
  };
  const tried = [];
  for (const [name, attempt] of Object.entries(tries)) {
    try {
      attempt();
    } catch {
      // Refusing by throwing is a refusal too.
    }
    tried.push(name);
  }
  return tried;
}

/** @param {import("./check.mjs").Run} run */
export async function isolation({ context, report, binary, shot }) {
  const demo = new Demo(binary);
  const listener = await listen();
  try {
    const url = await demo.url();
    const socketUrl = `ws://${new URL(url).host}/ws`;
    const s = await Scripted.open(context, url);
    await s.scene(1, [
      web("probe", "<h1>probe</h1>", { placement: LEFT }),
      web("neighbour", "<h1>neighbour</h1>", { placement: RIGHT }),
    ]);
    const pageRealm = await realmOf(s.page);
    const probe = await shownFrame(s.page, "probe");
    const neighbour = await shownFrame(s.page, "neighbour");
    for (const { frame } of [probe, neighbour]) await frame.waitForFunction(() => document.querySelector("h1") !== null);

    // --- the page and the neighbours -----------------------------------------------------------
    {
      const found = await probe.frame.evaluate(() => {
        const attempt = (action) => {
          try {
            action();
            return "reached";
          } catch (error) {
            return error.name;
          }
        };
        return {
          origin: window.origin,
          parentDocument: attempt(() => parent.document.body),
          parentLocation: attempt(() => parent.location.href),
          parentStorage: attempt(() => parent.localStorage),
          siblingDocument: attempt(() => parent.frames[1].document.body),
          siblings: parent.frames.length,
          ownStorage: attempt(() => localStorage.length),
          ownCookie: attempt(() => document.cookie),
          topNavigation: attempt(() => {
            top.location = "about:blank";
          }),
        };
      });
      const closed = ["parentDocument", "parentLocation", "parentStorage", "siblingDocument", "ownStorage", "ownCookie", "topNavigation"];
      report.check("from inside a surface the origin is opaque, and the page, the other surface and storage are out of reach", {
        ok: found.origin === "null" && found.siblings === 2 && closed.every((name) => found[name] === "SecurityError"),
        expected: `origin "null", and SecurityError for ${closed.join(", ")}`,
        seen: found,
      });
      await animationFrames(s.page);
      const samePage = s.page.url() === url && (await realmOf(s.page)) === pageRealm;
      report.check("the shell page does not move when a surface tries to navigate it", {
        ok: samePage,
        expected: `still ${url}, in the realm it was loaded in`,
        seen: `at ${s.page.url()}, same realm: ${(await realmOf(s.page)) === pageRealm}`,
      });
    }

    // --- one surface writing into another's frame -----------------------------------------------
    await report.attempt(
      "a surface cannot write into another surface's frame, while the shell can",
      "nothing injected by the surface into a frame that awaits its port or into its neighbour, and the shell's own html written",
      async () => {
        // The decoy is a surface frame that the shell has not handed a port yet, the only moment
        // at which a frame listens for one.
        await s.page.evaluate(() => {
          const decoy = document.createElement("iframe");
          decoy.id = "decoy";
          decoy.setAttribute("sandbox", "allow-scripts");
          decoy.src = "/surface";
          decoy.style.cssText = "position:fixed;left:0;top:0;width:10px;height:10px;opacity:0";
          document.body.append(decoy);
          return new Promise((resolved) => decoy.addEventListener("load", resolved, { once: true }));
        });
        const decoy = await (await s.page.$("#decoy")).contentFrame();
        await probe.frame.evaluate(() => {
          const { port1, port2 } = new MessageChannel();
          parent.frames[2].postMessage(null, "*", [port2, new MessageChannel().port2]);
          port1.postMessage("<h1 id=injected>injected by a surface</h1>");
          parent.frames[1].postMessage("<h1 id=injected>injected by a surface</h1>", "*");
        });
        // Whatever the surface posted has been delivered once both targets have moved on.
        await animationFrames(decoy);
        await animationFrames(neighbour.frame);
        const injected = {
          decoy: await decoy.evaluate(() => document.getElementById("injected") !== null),
          neighbour: await neighbour.frame.evaluate(() => document.getElementById("injected") !== null),
        };
        // The same ports handed over by the shell page must work, or the above proves nothing.
        await s.page.evaluate(() => {
          const { port1, port2 } = new MessageChannel();
          document.getElementById("decoy").contentWindow.postMessage(null, "*", [port2, new MessageChannel().port2]);
          port1.postMessage("<h1 id=injected>written by the shell</h1>");
        });
        await decoy.waitForFunction(() => document.getElementById("injected") !== null);
        const written = await decoy.evaluate(() => document.getElementById("injected").textContent);
        await s.page.evaluate(() => document.getElementById("decoy").remove());
        return {
          ok: !injected.decoy && !injected.neighbour && written === "written by the shell",
          seen: [
            `injected by the surface into the waiting frame: ${injected.decoy}, into its neighbour: ${injected.neighbour}`,
            `the waiting frame then showed "${written}"`,
          ].join("; "),
        };
      },
    );

    // --- the socket's own check of who is asking --------------------------------------------------
    {
      const knock = (socketUrl) =>
        new Promise((resolved) => {
          const ws = new WebSocket(socketUrl);
          ws.onopen = () => {
            ws.close();
            resolved("reached");
          };
          ws.onerror = () => resolved("refused");
        });
      const outsider = await context.newPage();
      await outsider.goto("about:blank");
      const foreign = await outsider.evaluate(knock, socketUrl);
      await outsider.close();
      const shell = await openShell(context, url);
      const own = await shell.evaluate(knock, socketUrl);
      await shell.close();
      report.check("the server refuses the socket to a document of another origin and accepts the shell page", {
        ok: foreign === "refused" && own === "reached",
        expected: "a document without an origin of its own: refused; the shell page: reached",
        seen: `a document without an origin of its own: ${foreign}; the shell page: ${own}`,
      });
    }

    // --- the network ------------------------------------------------------------------------------
    await report.attempt(
      "nothing a surface can load, send or open reaches a listener on this machine",
      "the listener to hear an unrestricted document before and after, and nothing from the surface in between",
      async () => {
        const free = await context.newPage();
        const control = (name) => free.goto(`${listener.origin}/control/${name}`);
        await control("before");
        const tried = await probe.frame.evaluate(reachOut, listener.origin);
        await animationFrames(probe.frame, 5);
        // Local connections are made at once, so whatever was going to arrive is there by the
        // time a request made after them has been answered.
        await control("after");
        await free.close();
        const heard = listener.requests.filter((line) => !line.includes("/control/"));
        const controls = listener.requests.filter((line) => line.includes("/control/")).length;
        await shot(s.page, "26-reaching-out");
        return {
          ok: controls === 2 && heard.length === 0 && (await realmOf(s.page)) === pageRealm,
          seen: `the listener heard the unrestricted document ${controls} times, and from the surface's ${tried.length} attempts (${tried.join(", ")}): ${heard.length === 0 ? "nothing" : heard.join(" | ")}`,
        };
      },
    );

    await report.attempt(
      "the realm a surface's document runs in has no WebRTC, so nothing in it sends a STUN packet",
      "no RTCPeerConnection and no webkitRTCPeerConnection in the surface's realm, and no packet at the listener",
      async () => {
        const constructors = await probe.frame.evaluate(() => ({
          RTCPeerConnection: typeof globalThis.RTCPeerConnection,
          webkitRTCPeerConnection: typeof globalThis.webkitRTCPeerConnection,
        }));
        const own = await stunPackets(probe.frame);

        // What the engine does where the page has no say: in a document with no policy at all,
        // and in a frame that the surface's document nests, whose realm is a new one.
        const free = await context.newPage();
        await free.goto("about:blank");
        const unrestricted = await stunPackets(free);
        await free.close();
        await probe.frame.evaluate(() => document.body.insertAdjacentHTML("beforeend", '<iframe name="nested" srcdoc="<p>nested</p>"></iframe>'));
        const nested = await until("the nested frame", () => probe.frame.childFrames().find((frame) => frame.name() === "nested"));
        await nested.waitForFunction(() => document.querySelector("p") !== null);
        const inNested = await stunPackets(nested);
        if (unrestricted.packets === 0) {
          report.note("This browser sent no STUN packet even from an unrestricted document, so the packet counts say nothing here.");
        } else if (inNested.packets > 0) {
          report.note(
            "A frame nested in a surface has WebRTC back, and sent STUN to an address of its choosing " +
              `(${inNested.packets} seen). The page cannot prevent that: the engine Tabula embeds must have WebRTC disabled.`,
          );
        } else {
          report.note(`A frame nested in a surface sent no STUN packet in this browser (${inNested.attempt}).`);
        }
        return {
          ok: Object.values(constructors).every((type) => type === "undefined") && own.packets === 0,
          seen: [
            `in the surface's realm: ${JSON.stringify(constructors)}, ${own.attempt}, ${own.packets} packets`,
            `unrestricted document: ${unrestricted.packets} packets`,
            `nested frame: ${inNested.attempt}, ${inNested.packets} packets`,
          ].join("; "),
        };
      },
    );
  } finally {
    await listener.close();
    await demo.stop();
  }
}
