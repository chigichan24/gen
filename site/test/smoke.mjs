// Drive the WebAssembly build like the kernel's own fake-model checks in
// docs/roadmap.md. Run: node site/test/smoke.mjs (after site/build.sh).
import { readFileSync } from "node:fs";
import { loadGen } from "../web/demo/gen-core.js";
import { makeFakeModel } from "../web/demo/fake-model.js";
import { assemble } from "../web/demo/assembler.js";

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

// A Cell nobody assembled ahead of time goes through the page's assembler,
// as with a live model. This one answers {"sum":N} for {"a":..,"b":..} with
// single digits, enough to show the path works end to end.
const fake = makeFakeModel(cells);
const ADD = String.raw`
    ldrb w9, [x0, #5]       // {"a":3,"b":4}
    ldrb w10, [x0, #11]
    sub w9, w9, #'0'
    add w9, w9, w10         // one digit plus one ASCII digit
    adr x11, out
    mov x12, #0
1:  ldrb w13, [x11, x12]
    strb w13, [x2, x12]
    add x12, x12, #1
    cmp x12, #(end - out)
    b.lo 1b
    strb w9, [x2, #7]
    mov x0, #(end - out)
    mov x8, #0
    svc #0
out: .ascii "{\"sum\":0}"
end:`;
log.length = 0;
gen = await loadGen(wasm, {
  complete: (system, messages) => {
    if (system.startsWith("You write Cells")) return JSON.stringify({ cell: { instructions: "adds", grants: [], asm: ADD } });
    const last = messages[messages.length - 1].content;
    if (last.startsWith("Intent (typed by the user): add")) return JSON.stringify({ callFunction: { id: "math#add", args: { a: 3, b: 4 } } });
    return fake(system, messages);
  },
  assemble: (src) => cells.assembled[src] || assemble(src),
  onLog: (l) => log.push(l), onEvent() {}, onDisk() {},
});
gen.boot(null, fonts);
gen.intent("text", "add 3 and 4");
if (!log.some((l) => l.includes('Cell for math#add passed its test run: {"sum":7}'))) fail("browser-assembled Cell: " + log.join("\n"));
console.log("\nOK");
