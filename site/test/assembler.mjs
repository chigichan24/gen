// Check site/web/demo/assembler.js against clang, instruction by
// instruction and on whole Cells. Run: node site/test/assembler.mjs
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { assemble } from "../web/demo/assembler.js";

const dir = mkdtempSync(join(tmpdir(), "asm-"));
function clang(source) {
  writeFileSync(join(dir, "a.s"), ".text\n" + source + "\n");
  execFileSync("clang", ["--target=aarch64-none-elf", "-c", join(dir, "a.s"), "-o", join(dir, "a.o")]);
  const hex = execFileSync("python3", ["-I", "-c",
    "import sys; sys.path.insert(0, sys.argv[2]); import model_bridge as m; print(m.elf_text(sys.argv[1]).hex())",
    join(dir, "a.o"), new URL("../../tools", import.meta.url).pathname]).toString().trim();
  return hex;
}

const lines = `
mov x0, x1
mov w3, w4
mov sp, x9
mov x29, sp
mov x0, #0
mov x0, #65535
mov x0, #0x10000
mov x0, #-1
mov w0, #-2
mov x0, #0xff00ff00ff00ff00
mov w5, #0x80000000
movz x0, #0x4008, lsl #16
movk x1, #0x1234, lsl #48
movn w2, #7
add x0, x1, #4095
add x0, x1, #4096
sub sp, sp, #64
add x0, sp, #16
adds x2, x3, #1
subs w2, w3, #1
add x0, x1, x2
add x0, x1, x2, lsl #3
sub x0, x1, x2, asr #2
add x0, x1, w2, uxtw
add x0, x1, w2, sxtw #2
add sp, sp, x1
add x0, sp, x1
cmp x0, #64
cmp w13, w14
cmp x0, x1, lsl #1
cmn x0, #3
cmp x1, #-5
neg x0, x1
negs w0, w1
and x0, x1, #0xff
and w0, w1, #0xf0
orr x0, x1, x2
eor x0, x1, x2, lsr #4
ands x0, x1, #1
tst x0, #7
tst w1, w2
bic x0, x1, x2
orn x0, x1, x2
mvn x0, x1
lsl x0, x1, #3
lsl w0, w1, #31
lsr x0, x1, #60
asr w0, w1, #4
ror x0, x1, #8
lsl x0, x1, x2
lsr w0, w1, w2
asr x0, x1, x2
ubfx x0, x1, #4, #8
sbfx w0, w1, #3, #5
ubfiz x0, x1, #2, #10
bfi x0, x1, #8, #8
bfxil w0, w1, #0, #4
uxtb w0, w1
uxth w0, w1
sxtb x0, w1
sxth w0, w1
sxtw x0, w1
extr x0, x1, x2, #12
mul x0, x1, x2
madd x0, x1, x2, x3
msub x26, x25, x24, x23
mneg w0, w1, w2
smull x0, w1, w2
umull x0, w1, w2
smulh x0, x1, x2
umulh x0, x1, x2
udiv x0, x1, x2
sdiv w0, w1, w2
csel x0, x1, x2, eq
csinc w0, w1, w2, ne
csinv x0, x1, x2, lt
csneg x0, x1, x2, ge
cset x1, ne
csetm w1, hi
cinc x0, x1, eq
cneg x0, x1, mi
ccmp x0, x1, #4, ne
ccmn w0, #3, #0, eq
adc x0, x1, x2
sbcs w0, w1, w2
clz x0, x1
cls w0, w1
rbit x0, x1
rev x0, x1
rev w0, w1
rev16 x0, x1
rev32 x0, x1
ldr x0, [x1]
ldr w0, [x1, #4]
ldr x0, [x1, #8]!
ldr x0, [x1], #16
ldr x0, [x1, #-8]
ldr x0, [sp, #32760]
ldrb w12, [x0], #1
ldrb w13, [x19, x12]
ldrb w0, [x1, #4095]
ldrh w0, [x1, #2]
ldrsb x0, [x1]
ldrsb w0, [x1, #1]
ldrsh x0, [x1, x2, lsl #1]
ldrsw x0, [x1, #4]
ldr x0, [x1, x2, lsl #3]
ldr w0, [x1, w2, uxtw #2]
ldr x0, [x1, w2, sxtw]
str x0, [sp, #-16]!
str w0, [x1, #12]
strb w12, [x21, x27]
strb w15, [x19, x14]
strh w0, [x1, #6]
ldur x0, [x1, #-3]
stur w0, [x1, #1]
ldp x29, x30, [sp], #16
stp x29, x30, [sp, #-16]!
stp x19, x20, [sp, #16]
ldp w0, w1, [x2, #8]
ldpsw x0, x1, [x2]
ldxr x0, [x1]
stxr w2, x0, [x1]
ldar w0, [x1]
stlr x0, [x1]
br x16
blr x9
ret
ret x1
svc #0
nop
dmb ish
dsb sy
isb
`.trim().split("\n");

let bad = 0;
for (const line of lines) {
  let mine;
  try {
    mine = assemble(line);
  } catch (e) {
    console.log("ERROR ", line, "|", e.message);
    bad++;
    continue;
  }
  const ref = clang(line);
  if (mine !== ref) {
    console.log("DIFF  ", line, "| mine", mine, "clang", ref);
    bad++;
  }
}

// Branches, labels, data and whole Cells.
const programs = [
  `start:\n b 1f\n bl start\n b.ne start\n beq 2f\n cbz x0, start\n cbnz w1, 1f\n tbz x2, #40, start\n tbnz w3, #3, 1f\n1: nop\n2: adr x0, msg\n adr x1, start\n ldr x2, lit\n ldr w3, lit\n ldrsw x4, lit\n ret\nmsg: .ascii "hi\\n"\n.balign 4\nlit: .quad 0x1122334455667788\n.byte 1, 2, 'a'\n.hword 0x1234\n.word lit - start\n.asciz "z"\n.space 3`,
  `.equ N, 12\nK = N * 2\n mov x0, #N\n mov x1, #(K + 1)\n mov x2, #(2f - 1f)\n1: .ascii "abcd"\n2:\n.balign 8\n add x0, x0, #1 // comment\n /* block */ sub x0, x0, #1 ; nop`,
];
const cells = JSON.parse(readFileSync(new URL("../web/demo/cells.json", import.meta.url)));
for (const src of Object.keys(cells.assembled)) programs.push(src);
for (const c of Object.values(cells.builtin)) programs.push(c.source);
for (const p of programs) {
  let mine;
  try {
    mine = assemble(p);
  } catch (e) {
    console.log("ERROR  program:", e.message);
    bad++;
    continue;
  }
  const ref = clang(p);
  if (mine !== ref) {
    console.log("DIFF  program\n", p.slice(0, 200), "\n mine ", mine, "\n clang", ref);
    bad++;
  }
}
for (const [src, msg] of [["frob x0", "unsupported instruction"], ["mov x0, #0x123456789", "logical immediate"], ["b nowhere", "undefined symbol"]]) {
  try {
    assemble(src);
    console.log("NO ERROR for", src);
    bad++;
  } catch (e) {
    if (!e.message.includes(msg)) {
      console.log("WRONG ERROR for", src, e.message);
      bad++;
    }
  }
}
console.log(bad ? `${bad} problems` : `OK: ${lines.length} instructions and ${programs.length} programs match clang`);
process.exit(bad ? 1 : 0);
