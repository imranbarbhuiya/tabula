import { Captions, Standing } from "./captions.js";
import { Connection } from "./connection.js";
import { Pointer } from "./pointer.js";
import { Stage } from "./stage.js";
import { TextLine } from "./text-line.js";

/**
 * @param {string} id
 * @returns {HTMLElement}
 */
function element(id) {
  const found = document.getElementById(id);
  if (!found) throw new Error(`the page has no #${id}`);
  return found;
}

const state = document.documentElement.dataset;
const captions = new Captions(element("captions"));
const standing = new Standing(element("standing"));
const textLine = new TextLine(element("overlay"), (line) => connection.send({ type: "text", line }));
const stageArea = element("stage");
const stage = new Stage(
  stageArea,
  () => {
    if (textLine.focus()) return;
    if (document.activeElement instanceof HTMLIFrameElement) document.activeElement.blur();
  },
  (report) => connection.send({ type: "elements", ...report }) === "sent",
);
const pointer = new Pointer(stageArea, {
  aim: (target) => stage.refresh(target),
  point(place) {
    // The place is looked up among what the server was told last.
    stage.reportHeld();
    connection.send({ type: "point", ...place });
    // A surface that was given the keyboard keeps it, and the text line has it otherwise.
    if (!(document.activeElement instanceof HTMLIFrameElement)) textLine.focus();
  },
});

/** The size of the stage as the server was last told it on this connection. */
let reported = "";

/** The longest side of a stage the server believes. It says so when it greets the page. */
let maxStageSide = Infinity;

/**
 * Tells the server the size of the stage, unless that is what it was told last or a size the
 * server refuses, which would cost the connection.
 */
function reportStage() {
  const { width, height } = stageArea.getBoundingClientRect();
  const size = { width: Math.round(width), height: Math.round(height) };
  const told = `${size.width}x${size.height}`;
  const believed = Math.min(size.width, size.height) >= 1 && Math.max(size.width, size.height) <= maxStageSide;
  if (told === reported || !believed) return;
  if (connection.send({ type: "stage", ...size }) === "sent") reported = told;
}

/**
 * Opens another connection, which begins with a scene, once the stage could not follow what it
 * was told.
 *
 * @param {unknown} error
 */
function catchUp(error) {
  console.warn("Lost track of the scene, connecting again to catch up.", error);
  connection.resync();
}

const socketUrl = new URL("/ws", location.href);
socketUrl.protocol = location.protocol === "https:" ? "wss:" : "ws:";

const connection = new Connection(
  socketUrl.href,
  (message) => {
    switch (message.type) {
      case "hello":
        // A new connection may be to a server that was started again, so nothing of the last
        // one stands, and this one has not been told the stage.
        standing.show(null);
        textLine.toggle(message.text_mode);
        pointer.enabled = message.text_mode;
        maxStageSide = message.max_stage_side;
        reported = "";
        reportStage();
        break;
      case "text_mode_ended":
        textLine.toggle(false);
        pointer.enabled = false;
        reportStage();
        break;
      case "standing":
        standing.show(message.text);
        break;
      case "scene":
        try {
          stage.reset(message.epoch, message.scene);
          // Whatever this scene is sent for, the server may not know what is drawn in it.
          stage.reportAgain();
          // Only a scene that is on screen counts, so that one which fails every time is asked
          // for at longer and longer intervals.
          connection.settled();
        } catch (error) {
          catchUp(error);
        }
        break;
      case "ops":
        try {
          stage.apply(message.revision, message.ops);
        } catch (error) {
          catchUp(error);
        }
        break;
      case "caption":
        captions.show(message);
        break;
      case "highlight":
        stage.highlight(message.surface, message.by, message.bounds);
        break;
    }
    state.revision = String(stage.revision);
  },
  (connected) => {
    state.connected = String(connected);
  },
);

new ResizeObserver(reportStage).observe(stageArea);
