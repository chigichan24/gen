// Runs gen (gen.wasm) off the page's main thread. The kernel blocks while
// it waits for the model; so does this worker, which keeps the page
// responsive and lets the Claude backend use a synchronous request.

import { loadGen } from "./gen-core.js";
import { makeFakeModel } from "./fake-model.js";
import { claudeComplete } from "./claude-model.js";

let gen = null;
let cells = null;
let wasm = null;
let fonts = null;
let model = { kind: "fake" };
let assembler = null;

const post = (msg) => postMessage(msg);

async function assets() {
  if (wasm) return;
  const get = (p) => fetch(new URL(p, import.meta.url)).then((r) => {
    if (!r.ok) throw new Error(`${p}: ${r.status}`);
    return r;
  });
  const [w, c, ...f] = await Promise.all([
    get("gen.wasm").then((r) => r.arrayBuffer()),
    get("cells.json").then((r) => r.json()),
    ...["ja", "zh-Hans", "zh-Hant", "ko"].map((l) => get(`fonts/${l}.ttf`).then((r) => r.arrayBuffer())),
  ]);
  wasm = w;
  cells = c;
  fonts = f.map((b) => new Uint8Array(b));
  try {
    assembler = (await import("./assembler.js")).assemble;
  } catch {
    assembler = null;
  }
}

function complete(system, messages) {
  if (model.kind === "claude") return claudeComplete(model, system, messages);
  return makeFakeModel(cells)(system, messages);
}

function assemble(source) {
  // Cells the demo knows were assembled by clang when the site was built
  // (site/tools/build_cells.py): use exactly those bytes.
  const known = cells.assembled[source];
  if (known) return known;
  if (!assembler) throw new Error("this page has no assembler for new Cells");
  return assembler(source);
}

async function boot(disk) {
  await assets();
  gen = await loadGen(wasm, {
    complete,
    assemble,
    onLog: (line) => post({ type: "log", line }),
    onEvent: (event) => post({ type: "event", event }),
    onDisk: (image) => post({ type: "disk", image }),
  });
  gen.boot(disk, fonts);
  frame();
}

function frame(busy = false) {
  post({ type: "frame", pixels: gen.frame(busy), busy });
  post({ type: "inspect", state: gen.inspect() });
}

function intent(kind, text) {
  post({ type: "event", event: { type: "intent", kind, text } });
  frame(true);
  const started = performance.now();
  gen.intent(kind, text);
  post({ type: "event", event: { type: "done", ms: Math.round(performance.now() - started) } });
  frame();
}

onmessage = async ({ data }) => {
  try {
    switch (data.cmd) {
      case "boot":
        await boot(data.disk);
        break;
      case "model":
        model = data.model;
        break;
      case "tap": {
        const action = gen.tap(data.x, data.y);
        if (action) intent("action", action);
        break;
      }
      case "type":
        intent("text", data.text);
        break;
      case "cell":
        post({ type: "event", event: { type: "builtin", name: data.name } });
        gen.runCell(cells.builtin[data.name].code);
        break;
      case "builtins":
        post({ type: "builtins", cells: cells.builtin });
        break;
    }
  } catch (e) {
    post({ type: "log", line: "page: " + (e && e.stack ? e.stack : e) });
  }
  post({ type: "idle" });
};
