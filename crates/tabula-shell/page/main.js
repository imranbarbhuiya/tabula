import { Captions } from "./captions.js";
import { Connection } from "./connection.js";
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
const textLine = new TextLine(element("overlay"), (line) => connection.send({ type: "text", line }));
const stage = new Stage(element("stage"), () => {
  if (textLine.focus()) return;
  if (document.activeElement instanceof HTMLIFrameElement) document.activeElement.blur();
});

const socketUrl = new URL("/ws", location.href);
socketUrl.protocol = location.protocol === "https:" ? "wss:" : "ws:";

const connection = new Connection(
  socketUrl.href,
  (message) => {
    switch (message.type) {
      case "hello":
        textLine.toggle(message.text_mode);
        break;
      case "scene":
        stage.reset(message.epoch, message.scene);
        connection.settled();
        break;
      case "ops":
        try {
          stage.apply(message.revision, message.ops);
        } catch (error) {
          console.warn("Lost track of the scene, connecting again to catch up.", error);
          connection.resync();
        }
        break;
      case "caption":
        captions.show(message);
        break;
    }
    state.revision = String(stage.revision);
  },
  (connected) => {
    state.connected = String(connected);
  },
);
