// Drive the WebAssembly build like the kernel's own fake-model checks in
// docs/roadmap.md. Run: node site/test/smoke.mjs (after site/build.sh).
import { readFileSync } from "node:fs";
import { loadGen } from "../web/demo/gen-core.js";
import { makeFakeModel } from "../web/demo/fake-model.js";

const dir = new URL("../web/demo/", import.meta.url);
const cells = JSON.parse(readFileSync(new URL("cells.json", dir)));
const wasm = readFileSync(new URL("gen.wasm", dir));
const fonts = ["ja", "zh-Hans", "zh-Hant", "ko"].map((l) => readFileSync(new URL(`fonts/${l}.ttf`, dir)));
const log = [];
let disk = null;
const make = () => loadGen(wasm, {
  complete: makeFakeModel(cells),
  assemble: (src) => {
    const hex = cells.assembled[src];
    if (!hex) throw new Error("unknown source");
    return hex;
  },
  onLog: (l) => { log.push(l); console.log(l); },
  onEvent: (e) => { if (e.type === "cell") console.log("  [cell]", e.instructions, "instructions,", e.outcome); },
  onDisk: (d) => { disk = d; },
});
const fail = (m) => { console.error("FAIL:", m); process.exit(1); };

let gen = await make();
gen.boot(null, fonts);
gen.frame();
for (const [x, y] of [[180, 204], [180, 136], [180, 136]]) {
  const a = gen.tap(x, y);
  if (!a) fail(`no button at ${x},${y}`);
  gen.intent("action", a);
}
let s = gen.inspect();
if (JSON.stringify(s.surface).indexOf('"count":2') < 0) fail("counter is not 2: " + JSON.stringify(s.surface.createSurface.dataModel));
gen.intent("text", "roll a die");
if (!log.some((l) => l.includes("Cell attempt 1 for dice#roll failed: test run faulted: exception class 0x24") && l.includes("address 0x40080000"))) fail("first dice Cell did not fault like the kernel");
if (!log.some((l) => l.startsWith("gen: Cell for dice#roll passed its test run: {\"value\":"))) fail("dice Cell did not pass");
gen.intent("text", "split 4500 among 7");
if (!log.some((l) => l.includes('{"each":642,"remainder":6}'))) fail("money#split");
for (const name of ["hello", "snoop", "clock"]) gen.runCell(cells.builtin[name].code);
for (const want of ["cell: hello from EL0", "gen: -> exited with 7", "cell: the kernel refused a buffer outside this Cell",
  "gen: -> faulted: exception class 0x24", "cell: contacts#list: not granted to this Cell", "cell: weather#today: granted but does not exist yet"]) {
  if (!log.some((l) => l.startsWith(want))) fail("missing: " + want);
}
// Reboot with the same disk: Cells and screen come back.
log.length = 0;
gen = await make();
gen.boot(disk, fonts);
if (!log.includes("gen: store: loaded 2 generated Cells")) fail("store did not keep Cells");
gen.frame();
gen.intent("text", "roll a die");
if (log.some((l) => l.includes("function fault"))) fail("function fault after reboot");
console.log("\nOK");
