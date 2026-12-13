// The page around gen: shows the screen, forwards taps and typing to the
// worker running gen.wasm, and explains each step as it happens.

const WIDTH = 360;
const HEIGHT = 720;
const DISK_KEY = "gen.demo.disk";
const STEP_MS = 160;

const $ = (sel) => document.querySelector(sel);
const canvas = $("#screen");
const ctx = canvas.getContext("2d");
const timeline = $("#timeline");
const consoleEl = $("#console");
const input = $("#intent");
let worker = null;
let busy = false;
let lastFrame = null;
let queue = [];
let draining = false;
let currentStep = null;
let lastState = null;

// ---------------------------------------------------------------- disk

function saveDisk(image) {
  // Keep only the header and the payload the Store wrote.
  const len = new DataView(image.buffer, image.byteOffset).getUint32(12, true);
  const used = image.subarray(0, Math.min(image.length, 512 + Math.ceil(len / 512) * 512));
  let bin = "";
  for (let i = 0; i < used.length; i += 0x8000) bin += String.fromCharCode(...used.subarray(i, i + 0x8000));
  try {
    localStorage.setItem(DISK_KEY, btoa(bin));
  } catch {}
}

function loadDisk() {
  const b64 = localStorage.getItem(DISK_KEY);
  if (!b64) return null;
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

// -------------------------------------------------------------- worker

function start() {
  if (worker) worker.terminate();
  worker = new Worker(new URL("./worker.js", import.meta.url), { type: "module" });
  worker.onmessage = ({ data }) => enqueue(data);
  worker.onerror = (e) => addConsole("page: " + e.message);
  setBusy(true);
  worker.postMessage({ cmd: "model", model: currentModel() });
  worker.postMessage({ cmd: "boot", disk: loadDisk() });
}

function send(msg) {
  if (busy || !worker) return;
  setBusy(true);
  worker.postMessage(msg);
}

function setBusy(on) {
  busy = on;
  document.body.classList.toggle("busy", on);
}

// Messages are shown one step at a time so the loop can be followed.
function enqueue(msg) {
  queue.push(msg);
  if (!draining) drain();
}

async function drain() {
  draining = true;
  while (queue.length) {
    const msg = queue.shift();
    const slow = handle(msg);
    if (slow) await new Promise((r) => setTimeout(r, STEP_MS));
  }
  draining = false;
}

function handle(msg) {
  switch (msg.type) {
    case "frame":
      draw(msg.pixels);
      return false;
    case "inspect":
      lastState = msg.state;
      renderInspector();
      return false;
    case "disk":
      saveDisk(msg.image);
      return false;
    case "idle":
      setBusy(false);
      return false;
    case "log":
      addConsole(msg.line);
      return logStep(msg.line);
    case "event":
      return eventStep(msg.event);
    default:
      return false;
  }
}

function draw(pixels) {
  lastFrame = new ImageData(new Uint8ClampedArray(pixels), WIDTH, HEIGHT);
  ctx.putImageData(lastFrame, 0, 0);
}

// ------------------------------------------------------------ timeline

function addConsole(line) {
  consoleEl.textContent += line + "\n";
  consoleEl.scrollTop = consoleEl.scrollHeight;
}

function step(kind, title, detail, extra) {
  const li = document.createElement("li");
  li.className = "step " + kind;
  const h = document.createElement("div");
  h.className = "title";
  h.textContent = title;
  li.append(h);
  if (extra) li.append(extra);
  if (detail) {
    const d = document.createElement("details");
    const s = document.createElement("summary");
    s.textContent = "details";
    const pre = document.createElement("pre");
    pre.textContent = detail;
    d.append(s, pre);
    li.append(d);
  }
  (currentStep || timeline).append(li);
  return li;
}

function group(title) {
  const wrap = document.createElement("li");
  wrap.className = "group";
  const h = document.createElement("div");
  h.className = "group-title";
  h.textContent = title;
  const ol = document.createElement("ol");
  wrap.append(h, ol);
  timeline.prepend(wrap);
  timeline.parentElement.scrollTop = 0;
  for (const old of [...timeline.children].slice(12)) old.remove();
  currentStep = ol;
}

function pretty(line) {
  try {
    return JSON.stringify(JSON.parse(line), null, 2);
  } catch {
    return line;
  }
}

function describeReply(text) {
  const parts = [];
  for (const raw of text.split("\n")) {
    const line = raw.trim();
    if (!line.startsWith("{")) continue;
    let v;
    try {
      v = JSON.parse(line);
    } catch {
      parts.push("invalid JSON");
      continue;
    }
    if (v.callFunction) parts.push(`callFunction ${v.callFunction.id} ${JSON.stringify(v.callFunction.args || {})}`);
    else if (v.createSurface) parts.push(`A2UI createSurface (${(v.createSurface.components || []).length} components)`);
    else if (v.updateComponents) parts.push("A2UI updateComponents");
    else if (v.updateDataModel) parts.push(`A2UI updateDataModel ${v.updateDataModel.path} = ${JSON.stringify(v.updateDataModel.value)}`);
    else if (v.deleteSurface) parts.push("A2UI deleteSurface");
    else if (v.cell) parts.push(`a Cell: ${v.cell.asm.split("\n").filter((l) => l.trim()).length} lines of AArch64 assembly, grants ${JSON.stringify(v.cell.grants || [])}`);
  }
  return parts.join(" · ") || "(no JSON lines)";
}

function eventStep(e) {
  switch (e.type) {
    case "intent": {
      let title;
      if (e.kind === "action") {
        const a = JSON.parse(e.text).action;
        title = `Tap → A2UI action "${a.name}"` + (a.context && a.context.text ? `: ${a.context.text}` : "");
      } else {
        title = `Typed: "${e.text}"`;
      }
      group(title);
      step("intent", "Intent reaches the Generator", e.kind === "action" ? pretty(e.text) : e.text);
      return true;
    }
    case "request": {
      const last = e.messages[e.messages.length - 1];
      const cell = e.system.startsWith("You write Cells");
      step("model", cell ? "Generator asks the model to write a Cell" : "Generator asks the model for the next screen",
        `system prompt (${e.system.length} chars):\n${e.system}\n\nlast message:\n${last.content}`);
      return true;
    }
    case "reply":
      step("reply", "Model answers: " + describeReply(e.text), e.text.split("\n").map(pretty).join("\n"));
      return true;
    case "assembled":
      step("asm", `Assembled to ${e.bytes} bytes of AArch64 machine code`);
      return true;
    case "cell": {
      const calls = e.syscalls.map((s) => `${s.call}(${s.detail ? JSON.stringify(s.detail) : ""}) → ${s.result}`);
      const ok = e.outcome.startsWith("exited");
      step(ok ? "cell ok" : "cell bad",
        `Cell ran at EL0: ${e.instructions} instructions, ${e.syscalls.length} system call${e.syscalls.length === 1 ? "" : "s"}, ${ok ? e.outcome : "faulted"}`,
        [`grants: ${JSON.stringify(e.grants)}`, `code: ${e.bytes} bytes`, ...calls, e.outcome].join("\n"));
      return true;
    }
    case "builtin":
      group(`Kernel test Cell "${e.name}"`);
      return false;
    case "done":
      step("done", `Screen drawn (${e.ms} ms in the Generator)`);
      return true;
    default:
      return false;
  }
}

function logStep(line) {
  if (line.includes("function fault:")) {
    step("fault", "Function fault: " + line.replace(/^gen: function fault: /, ""));
    return true;
  }
  if (line.includes("layout fault:")) {
    step("fault", "Layout fault: " + line.replace(/^gen: layout fault: /, ""));
    return true;
  }
  if (/Cell attempt \d+ for .* failed/.test(line)) {
    step("bad", line.replace(/^gen: /, ""), null);
    return true;
  }
  if (line.includes("passed its test run")) {
    step("ok", line.replace(/^gen: /, "") + " — registered, call retried");
    return true;
  }
  if (line.startsWith("gen: model calls ")) {
    step("call", "Function call: " + line.slice("gen: model calls ".length));
    return true;
  }
  if (line.startsWith("gen: store: evicted")) {
    step("store", line.replace(/^gen: store: /, "Store: "));
    return true;
  }
  if (line.startsWith("cell: ")) {
    step("log", "Cell log: " + line.slice(6));
    return true;
  }
  if (line.startsWith("gen: -> ")) {
    step(line.includes("faulted") ? "bad" : "ok", "Kernel: the Cell " + line.slice(8));
    return true;
  }
  if (line.startsWith("gen: ") && /could not|error|invalid/.test(line)) {
    step("bad", line.slice(5));
    return true;
  }
  return false;
}

// ----------------------------------------------------------- inspector

function renderInspector() {
  if (!lastState) return;
  const fns = $("#functions");
  fns.innerHTML = "";
  for (const f of lastState.functions) {
    const li = document.createElement("li");
    li.className = "fn-" + f.kind;
    const head = document.createElement("div");
    head.className = "fn-head";
    head.innerHTML = `<code></code> <span class="tag"></span> <span class="uses"></span>`;
    head.querySelector("code").textContent = f.id;
    head.querySelector(".tag").textContent = f.kind === "cell" ? `Cell · ${f.bytes} bytes` : "device Function";
    head.querySelector(".uses").textContent = `${f.uses} use${f.uses === 1 ? "" : "s"}`;
    const p = document.createElement("p");
    p.textContent = f.instructions;
    li.append(head, p);
    if (f.kind === "cell") {
      const d = document.createElement("details");
      d.innerHTML = "<summary>machine code</summary><pre></pre>";
      d.querySelector("pre").textContent = `grants: ${JSON.stringify(f.grants)}\n` + hexdump(f.code);
      li.append(d);
    }
    fns.append(li);
  }
  const cells = lastState.functions.filter((f) => f.kind === "cell").length;
  $("#store-summary").textContent = cells
    ? `${cells} generated Cell${cells === 1 ? "" : "s"} on the disk (kept in this browser's localStorage). Reboot keeps them; Erase disk starts from nothing.`
    : "No Cells yet. Nothing is installed: Cells appear here when a missing Function is first needed.";
  $("#surface-json").textContent = JSON.stringify(lastState.surface, null, 2);
  $("#surface-height").textContent = `content height ${lastState.height}px of ${HEIGHT}px`;
}

function hexdump(hex) {
  const lines = [];
  for (let i = 0; i < hex.length; i += 32) {
    const words = hex.slice(i, i + 32).match(/.{1,8}/g).map((w) => w.match(/../g).reverse().join(""));
    lines.push((0x47e00000 + i / 2).toString(16).padStart(8, "0") + "  " + words.join(" "));
  }
  return lines.join("\n");
}

// --------------------------------------------------------------- model

function currentModel() {
  const kind = $("#model-kind").value;
  if (kind === "claude") {
    return { kind, key: $("#api-key").value.trim(), modelId: $("#model-id").value };
  }
  return { kind: "fake" };
}

function applyModel() {
  const m = currentModel();
  document.body.classList.toggle("live", m.kind === "claude");
  if (m.kind === "claude" && !m.key) {
    $("#model-note").textContent = "Paste an API key to use Claude.";
    return;
  }
  if ($("#remember-key").checked && m.key) sessionStorage.setItem("gen.demo.key", m.key);
  $("#model-note").textContent = m.kind === "claude"
    ? `Using ${m.modelId}. Each tap is one or more API calls from this browser.`
    : "The offline demo model: the kernel's fake model, plus recorded Cells.";
  if (worker) worker.postMessage({ cmd: "model", model: m });
}

// ---------------------------------------------------------------- input

canvas.addEventListener("click", (ev) => {
  const r = canvas.getBoundingClientRect();
  const x = Math.floor(((ev.clientX - r.left) * WIDTH) / r.width);
  const y = Math.floor(((ev.clientY - r.top) * HEIGHT) / r.height);
  send({ cmd: "tap", x, y });
});

$("#intent-form").addEventListener("submit", (ev) => {
  ev.preventDefault();
  const text = input.value.trim();
  if (!text || busy) return;
  input.value = "";
  send({ cmd: "type", text });
});

for (const chip of document.querySelectorAll("[data-intent]")) {
  chip.addEventListener("click", () => send({ cmd: "type", text: chip.dataset.intent }));
}
for (const btn of document.querySelectorAll("[data-cell]")) {
  btn.addEventListener("click", () => {
    send({ cmd: "cell", name: btn.dataset.cell });
    document.querySelector('[data-tab="timeline"]').click();
    $("#demo").scrollIntoView({ behavior: "smooth" });
  });
}

$("#reboot").addEventListener("click", () => {
  if (busy) return;
  group("Reboot (the disk is kept)");
  consoleEl.textContent = "";
  start();
});
$("#wipe").addEventListener("click", () => {
  if (busy) return;
  localStorage.removeItem(DISK_KEY);
  group("Erase disk and reboot");
  consoleEl.textContent = "";
  start();
});

for (const tab of document.querySelectorAll("[data-tab]")) {
  tab.addEventListener("click", () => {
    for (const t of document.querySelectorAll("[data-tab]")) t.classList.toggle("on", t === tab);
    for (const p of document.querySelectorAll("[data-panel]")) p.hidden = p.dataset.panel !== tab.dataset.tab;
  });
}

$("#model-kind").addEventListener("change", applyModel);
$("#model-id").addEventListener("change", applyModel);
$("#api-key").addEventListener("change", applyModel);
const savedKey = sessionStorage.getItem("gen.demo.key");
if (savedKey) $("#api-key").value = savedKey;

applyModel();
start();
