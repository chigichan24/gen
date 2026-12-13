// A small AArch64 assembler (GNU syntax) for Cells written by a live model.
//
// On the device, Cells are assembled by clang on the host (the Toolchain
// interface in kernel/src/model.rs). A browser has no clang, so this covers
// the A64 base integer instructions a Cell needs, the same set the
// interpreter in site/wasm/src/cell.rs runs. Anything else is an error
// with a line number, which goes back to the model like any other failed
// attempt. site/test/assembler.mjs checks the output against clang.

const COND = { eq: 0, ne: 1, cs: 2, hs: 2, cc: 3, lo: 3, mi: 4, pl: 5, vs: 6, vc: 7, hi: 8, ls: 9, ge: 10, lt: 11, gt: 12, le: 13, al: 14, nv: 15 };
const SHIFT = { lsl: 0, lsr: 1, asr: 2, ror: 3 };
const EXTEND = { uxtb: 0, uxth: 1, uxtw: 2, uxtx: 3, sxtb: 4, sxth: 5, sxtw: 6, sxtx: 7 };

class AsmError extends Error {}
const fail = (msg) => {
  throw new AsmError(msg);
};

// ------------------------------------------------------------- operands

function reg(text) {
  const t = text.trim().toLowerCase();
  let m;
  if (t === "sp") return { n: 31, x: true, sp: true };
  if (t === "wsp") return { n: 31, x: false, sp: true };
  if (t === "xzr") return { n: 31, x: true, zr: true };
  if (t === "wzr") return { n: 31, x: false, zr: true };
  if (t === "lr") return { n: 30, x: true };
  if (t === "fp") return { n: 29, x: true };
  if (t === "ip0") return { n: 16, x: true };
  if (t === "ip1") return { n: 17, x: true };
  if ((m = t.match(/^([xw])(\d+)$/)) && +m[2] <= 30) return { n: +m[2], x: m[1] === "x" };
  return null;
}

function needReg(text, what = "register") {
  const r = reg(text);
  if (!r) fail(`expected a ${what}, got "${text}"`);
  return r;
}

/** Split operands on commas that are not inside brackets. */
function splitOperands(text) {
  const out = [];
  let depth = 0;
  let cur = "";
  for (const ch of text) {
    if (ch === "[" || ch === "(") depth++;
    if (ch === "]" || ch === ")") depth--;
    if (ch === "," && depth === 0) {
      out.push(cur.trim());
      cur = "";
    } else cur += ch;
  }
  if (cur.trim()) out.push(cur.trim());
  return out;
}

// ---------------------------------------------------------- expressions

function tokenize(expr) {
  const tokens = [];
  const re = /\s*(0x[0-9a-f]+|0b[01]+|\d+[bf]\b|\d+|'(?:\\.|[^'])'|[A-Za-z_.$][\w.$]*|<<|>>|[-+*/%&|^~()])/iy;
  let m;
  let pos = 0;
  while (pos < expr.length) {
    re.lastIndex = pos;
    if (!(m = re.exec(expr))) {
      if (/^\s*$/.test(expr.slice(pos))) break;
      fail(`cannot read expression "${expr}"`);
    }
    tokens.push(m[1]);
    pos = re.lastIndex;
  }
  return tokens;
}

function charValue(lit) {
  const body = lit.slice(1, -1);
  if (body[0] !== "\\") return body.codePointAt(0);
  return { n: 10, t: 9, r: 13, 0: 0, "\\": 92, "'": 39, '"': 34 }[body[1]] ?? body.charCodeAt(1);
}

// Values are BigInt so 64-bit constants stay exact.
function evaluate(expr, lookup) {
  const tokens = tokenize(expr.replace(/^#/, ""));
  let i = 0;
  const peek = () => tokens[i];
  const next = () => tokens[i++];
  function primary() {
    const t = next();
    if (t === undefined) fail(`incomplete expression "${expr}"`);
    if (t === "(") {
      const v = binary(0);
      if (next() !== ")") fail(`missing ) in "${expr}"`);
      return v;
    }
    if (t === "-") return -primary();
    if (t === "+") return primary();
    if (t === "~") return ~primary();
    if (/^0x/i.test(t)) return BigInt(t);
    if (/^0b/i.test(t)) return BigInt(t);
    if (/^\d+$/.test(t)) return BigInt(t);
    if (/^'/.test(t)) return BigInt(charValue(t));
    if (/^\d+[bf]$/i.test(t) || /^[A-Za-z_.$]/.test(t)) return lookup(t);
    fail(`unexpected "${t}" in "${expr}"`);
  }
  const PREC = { "|": 1, "^": 2, "&": 3, "<<": 4, ">>": 4, "+": 5, "-": 5, "*": 6, "/": 6, "%": 6 };
  function binary(min) {
    let left = primary();
    while (PREC[peek()] !== undefined && PREC[peek()] > min) {
      const op = next();
      const right = binary(PREC[op]);
      switch (op) {
        case "|": left |= right; break;
        case "^": left ^= right; break;
        case "&": left &= right; break;
        case "<<": left <<= right; break;
        case ">>": left >>= right; break;
        case "+": left += right; break;
        case "-": left -= right; break;
        case "*": left *= right; break;
        case "/": if (right === 0n) fail("division by zero"); left /= right; break;
        case "%": left %= right; break;
      }
    }
    return left;
  }
  const v = binary(0);
  if (i !== tokens.length) fail(`cannot read expression "${expr}"`);
  return v;
}

// --------------------------------------------------------- bit patterns

const mask = (bits) => (1n << BigInt(bits)) - 1n;

/** Encode a logical immediate: { n, immr, imms } or null. */
function bitmask(value, width) {
  let v = BigInt.asUintN(width, BigInt(value));
  if (v === 0n || v === mask(width)) return null;
  for (let size = 2; size <= width; size *= 2) {
    const m = mask(size);
    const elem = v & m;
    let ok = true;
    for (let at = size; at < width; at += size) if (((v >> BigInt(at)) & m) !== elem) ok = false;
    if (!ok) continue;
    // elem must be a rotated run of ones.
    for (let r = 0; r < size; r++) {
      const rot = ((elem << BigInt(r)) | (elem >> BigInt(size - r))) & m; // rotate left by r
      const ones = rot.toString(2).replace(/^0+/, "");
      if (/^1+$/.test(ones) && (rot & 1n)) {
        const count = ones.length;
        if (count === size) break;
        const immr = r;
        const imms = ((~(size * 2 - 1) & 0x3f) | (count - 1)) & 0x3f;
        return { n: size === 64 ? 1 : 0, immr, imms };
      }
    }
  }
  return null;
}

// ------------------------------------------------------------ assembler

export function assemble(source) {
  const lines = source.replace(/\/\*[\s\S]*?\*\//g, " ").split("\n");
  const stmts = [];
  lines.forEach((raw, idx) => {
    const line = raw.replace(/\/\/.*$/, "");
    for (let part of splitStatements(line)) {
      part = part.trim();
      // labels (several may share a line)
      let m;
      while ((m = part.match(/^([A-Za-z_.$][\w.$]*|\d+)\s*:(?!:)/))) {
        stmts.push({ line: idx + 1, label: m[1] });
        part = part.slice(m[0].length).trim();
      }
      if (part) stmts.push({ line: idx + 1, text: part });
    }
  });

  const symbols = new Map();
  const locals = []; // { name, addr } in order, for 1b / 1f
  const lookupFor = (addr, pass) => (name) => {
    let m;
    if ((m = name.match(/^(\d+)([bf])$/i))) {
      const n = m[1];
      if (m[2].toLowerCase() === "b") {
        for (let k = locals.length - 1; k >= 0; k--) if (locals[k].name === n && locals[k].addr <= addr) return BigInt(locals[k].addr);
      } else {
        for (const l of locals) if (l.name === n && l.addr > addr) return BigInt(l.addr);
      }
      if (pass === 1) return 0n;
      fail(`no local label ${name}`);
    }
    if (symbols.has(name)) return symbols.get(name);
    if (pass === 1) return 0n;
    fail(`undefined symbol "${name}"`);
  };

  let out = [];
  for (const pass of [1, 2]) {
    out = [];
    for (const st of stmts) {
      const here = out.length;
      try {
        if (st.label !== undefined) {
          if (/^\d+$/.test(st.label)) {
            // Sizes do not change between passes, so pass 1's addresses hold.
            if (pass === 1) locals.push({ name: st.label, addr: here });
          } else {
            if (pass === 1 && symbols.has(st.label) && !st.equ) fail(`label "${st.label}" defined twice`);
            symbols.set(st.label, BigInt(here));
          }
          continue;
        }
        statement(st.text, out, here, lookupFor(here, pass), symbols, pass);
      } catch (e) {
        if (e instanceof AsmError) throw new Error(`line ${st.line}: ${e.message}: ${st.text}`);
        throw e;
      }
    }
  }
  if (out.length === 0) throw new Error("no code");
  return out.map((b) => b.toString(16).padStart(2, "0")).join("");
}

function splitStatements(line) {
  // ';' separates statements outside string literals.
  const parts = [];
  let cur = "";
  let quote = null;
  for (let i = 0; i < line.length; i++) {
    const ch = line[i];
    if (quote) {
      cur += ch;
      if (ch === "\\") cur += line[++i] ?? "";
      else if (ch === quote) quote = null;
    } else if (ch === '"') {
      quote = ch;
      cur += ch;
    } else if (ch === ";") {
      parts.push(cur);
      cur = "";
    } else cur += ch;
  }
  parts.push(cur);
  return parts;
}

function emit32(out, word) {
  if (out.length % 4) fail("instruction is not 4-byte aligned (add .balign 4 after data)");
  word >>>= 0;
  out.push(word & 0xff, (word >>> 8) & 0xff, (word >>> 16) & 0xff, (word >>> 24) & 0xff);
}

function parseString(text) {
  const m = text.trim().match(/^"((?:\\.|[^"\\])*)"$/s);
  if (!m) fail(`expected a string, got ${text}`);
  const bytes = [];
  const enc = new TextEncoder();
  const s = m[1];
  for (let i = 0; i < s.length; i++) {
    if (s[i] !== "\\") {
      bytes.push(...enc.encode(s[i]));
      continue;
    }
    const c = s[++i];
    const simple = { n: 10, t: 9, r: 13, b: 8, f: 12, "\\": 92, '"': 34, "'": 39, a: 7, v: 11 };
    if (c in simple) bytes.push(simple[c]);
    else if (c === "x") {
      const hex = s.slice(i + 1).match(/^[0-9a-fA-F]{1,2}/)[0];
      bytes.push(parseInt(hex, 16));
      i += hex.length;
    } else if (/[0-7]/.test(c)) {
      const oct = s.slice(i).match(/^[0-7]{1,3}/)[0];
      bytes.push(parseInt(oct, 8) & 0xff);
      i += oct.length - 1;
    } else bytes.push(c.charCodeAt(0));
  }
  return bytes;
}

function directive(name, args, out, lookup, symbols) {
  const list = () => splitOperands(args);
  const ints = (size) => {
    for (const e of list()) {
      const v = BigInt.asUintN(size * 8, evaluate(e, lookup));
      for (let k = 0; k < size; k++) out.push(Number((v >> BigInt(8 * k)) & 0xffn));
    }
  };
  switch (name) {
    case ".text": case ".data": case ".section": case ".global": case ".globl": case ".type":
    case ".size": case ".local": case ".hidden": case ".file": case ".ident": case ".cfi_startproc":
    case ".cfi_endproc": case ".p2alignl":
      return;
    case ".ascii":
      for (const s of splitStrings(args)) out.push(...parseString(s));
      return;
    case ".asciz": case ".string":
      for (const s of splitStrings(args)) out.push(...parseString(s), 0);
      return;
    case ".byte": return ints(1);
    case ".hword": case ".short": case ".2byte": return ints(2);
    case ".word": case ".long": case ".int": case ".4byte": return ints(4);
    case ".quad": case ".xword": case ".dword": case ".8byte": return ints(8);
    case ".space": case ".skip": case ".zero": {
      const [n, fill = "0"] = list();
      const count = Number(evaluate(n, lookup));
      const v = Number(evaluate(fill, lookup)) & 0xff;
      for (let k = 0; k < count; k++) out.push(v);
      return;
    }
    case ".align": case ".p2align": case ".balign": {
      const v = Number(evaluate(list()[0], lookup));
      const to = name === ".balign" ? v : 1 << v;
      if (to <= 0 || to > 4096) fail("bad alignment");
      // Pad with nops where whole instructions fit, as GAS does in code.
      while (out.length % to) {
        if (out.length % 4 === 0 && to - (out.length % to) >= 4) emit32(out, 0xd503201f);
        else out.push(0);
      }
      return;
    }
    case ".equ": case ".set": {
      const [sym, e] = list();
      symbols.set(sym, evaluate(e, lookup));
      return;
    }
    default:
      fail(`unsupported directive ${name}`);
  }
}

function splitStrings(args) {
  const out = [];
  const re = /\s*("(?:\\.|[^"\\])*")\s*(,|$)/y;
  let m;
  let pos = 0;
  while (pos < args.length && (m = re.exec(args))) {
    out.push(m[1]);
    pos = re.lastIndex;
    if (!m[2]) break;
  }
  if (!out.length || pos < args.trimEnd().length) fail(`expected strings separated by commas, got ${args}`);
  return out;
}

function statement(text, out, here, lookup, symbols, pass) {
  let m;
  if ((m = text.match(/^([A-Za-z_.$][\w.$]*)\s*=\s*(.+)$/))) {
    symbols.set(m[1], evaluate(m[2], lookup));
    return;
  }
  m = text.match(/^(\S+)\s*(.*)$/);
  const op = m[1].toLowerCase();
  const args = m[2];
  if (op.startsWith(".")) return directive(op, args, out, lookup, symbols);
  const ops = splitOperands(args);
  const words = instruction(op, ops, here, lookup, pass);
  for (const w of words) emit32(out, w);
}

// --------------------------------------------------------- instructions

function imm(text, lookup) {
  return evaluate(text.trim(), lookup);
}
const num = (text, lookup) => Number(imm(text, lookup));

function sameWidth(...regs) {
  const x = regs[0].x;
  for (const r of regs) if (r.x !== x) fail("register widths do not match");
  return x;
}

function branchOffset(target, here, bits, scale = 4) {
  const off = Number(target) - here;
  if (off % scale) fail("branch target is not 4-byte aligned");
  const v = off / scale;
  if (v < -(2 ** (bits - 1)) || v >= 2 ** (bits - 1)) fail("branch target out of range");
  return v & (2 ** bits - 1);
}

/** Parse ", lsl #n" style modifiers. */
function modifier(text, lookup) {
  const m = text.trim().match(/^(lsl|lsr|asr|ror|uxtb|uxth|uxtw|uxtx|sxtb|sxth|sxtw|sxtx)(?:\s+(.+))?$/i);
  if (!m) return null;
  return { kind: m[1].toLowerCase(), amount: m[2] ? num(m[2], lookup) : 0 };
}

function movWide(rd, value) {
  const width = rd.x ? 64 : 32;
  const v = BigInt.asUintN(width, value);
  const sf = rd.x ? 1 : 0;
  for (let hw = 0; hw < width / 16; hw++) {
    if ((v & ~(0xffffn << BigInt(hw * 16))) === 0n) {
      return (sf << 31) | (0b10100101 << 23) | (hw << 21) | (Number((v >> BigInt(hw * 16)) & 0xffffn) << 5) | rd.n;
    }
  }
  const inv = BigInt.asUintN(width, ~v);
  for (let hw = 0; hw < width / 16; hw++) {
    if ((inv & ~(0xffffn << BigInt(hw * 16))) === 0n) {
      return (sf << 31) | (0b00100101 << 23) | (hw << 21) | (Number((inv >> BigInt(hw * 16)) & 0xffffn) << 5) | rd.n;
    }
  }
  return null;
}

function logicalImm(sf, opc, rd, rn, value) {
  const enc = bitmask(value, sf ? 64 : 32);
  if (!enc) fail(`immediate ${value} cannot be encoded as a logical immediate`);
  if (!sf && enc.n) fail("immediate does not fit 32 bits");
  return (sf << 31) | (opc << 29) | (0b100100 << 23) | (enc.n << 22) | (enc.immr << 16) | (enc.imms << 10) | (rn.n << 5) | rd.n;
}

function addSub(op, setFlags, rd, rn, operand, rest, lookup) {
  const sf = rd.x ? 1 : 0;
  const S = setFlags ? 1 : 0;
  if (operand.trim().startsWith("#") || !reg(operand)) {
    let v = imm(operand, lookup);
    let sh = 0;
    if (rest.length) {
      const mod = modifier(rest[0], lookup);
      if (!mod || mod.kind !== "lsl" || (mod.amount !== 0 && mod.amount !== 12)) fail("bad shift for an immediate");
      if (mod.amount === 12) v <<= 12n;
    }
    let o = op;
    if (v < 0n) {
      v = -v;
      o ^= 1;
    }
    if (v > 0xfffn) {
      if ((v & 0xfffn) === 0n && v >> 12n <= 0xfffn) {
        sh = 1;
        v >>= 12n;
      } else fail(`immediate ${v} out of range for add/sub`);
    }
    return (sf << 31) | (o << 30) | (S << 29) | (0b100010 << 23) | (sh << 22) | (Number(v) << 10) | (rn.n << 5) | rd.n;
  }
  const rm = needReg(operand);
  const mod = rest.length ? modifier(rest[0], lookup) : null;
  const useExtended = (mod && mod.kind in EXTEND) || rn.sp || (rd.sp && !setFlags) || (!rm.x && sf);
  if (useExtended) {
    let option = mod && mod.kind in EXTEND ? EXTEND[mod.kind] : sf ? (rm.x ? 3 : 2) : 2;
    const amount = mod ? mod.amount : 0;
    if (mod && mod.kind === "lsl") option = sf ? 3 : 2;
    if (amount > 4) fail("extend shift must be 0..4");
    return (sf << 31) | (op << 30) | (S << 29) | (0b01011001 << 21) | (rm.n << 16) | (option << 13) | (amount << 10) | (rn.n << 5) | rd.n;
  }
  const shift = mod ? SHIFT[mod.kind] : 0;
  if (shift === 3) fail("ror is not allowed for add/sub");
  return (sf << 31) | (op << 30) | (S << 29) | (0b01011 << 24) | (shift << 22) | (rm.n << 16) | ((mod ? mod.amount : 0) << 10) | (rn.n << 5) | rd.n;
}

function logical(opc, invert, rd, rn, operand, rest, lookup) {
  const sf = rd.x ? 1 : 0;
  const r = reg(operand);
  if (!r) {
    let v = imm(operand, lookup);
    if (invert) v = ~v;
    return logicalImm(sf, opc, rd, rn, v);
  }
  const mod = rest.length ? modifier(rest[0], lookup) : null;
  const shift = mod ? SHIFT[mod.kind] : 0;
  if (shift === undefined) fail("bad shift");
  return (sf << 31) | (opc << 29) | (0b01010 << 24) | (shift << 22) | ((invert ? 1 : 0) << 21) | (r.n << 16) | ((mod ? mod.amount : 0) << 10) | (rn.n << 5) | rd.n;
}

function bitfield(opc, rd, rn, immr, imms) {
  const sf = rd.x ? 1 : 0;
  const width = sf ? 64 : 32;
  if (immr < 0 || immr >= width || imms < 0 || imms >= width) fail("bitfield out of range");
  return (sf << 31) | (opc << 29) | (0b100110 << 23) | (sf << 22) | (immr << 16) | (imms << 10) | (rn.n << 5) | rd.n;
}

function memOperand(ops, lookup) {
  // ops: ["[xn", "#imm]!"] already merged into one string by splitOperands
  const text = ops[0];
  const m = text.match(/^\[\s*([^\],]+?)\s*(?:,\s*(.+?))?\s*\](!?)$/);
  if (!m) return null;
  const base = needReg(m[1], "base register");
  if (!base.x) fail("base register must be 64-bit");
  const res = { base, pre: m[3] === "!", post: null, offset: 0n, index: null };
  if (m[2]) {
    const parts = splitOperands(m[2]);
    const r = reg(parts[0]);
    if (r) {
      res.index = { reg: r, mod: parts[1] ? modifier(parts[1], lookup) : null };
    } else {
      res.offset = imm(parts[0], lookup);
    }
  }
  if (ops.length > 1) {
    if (res.pre || m[2]) fail("bad post-index addressing");
    res.post = imm(ops[1], lookup);
  }
  return res;
}

const LOADSTORE = {
  // name: [size, opc, signedTargetFromReg?]
  str: ["reg", 0], ldr: ["reg", 1],
  strb: [0, 0], ldrb: [0, 1], strh: [1, 0], ldrh: [1, 1],
  ldrsb: [0, "s"], ldrsh: [1, "s"], ldrsw: [2, 2],
};

function loadStore(name, ops, here, lookup, unscaledOnly) {
  const rt = needReg(ops[0]);
  let [size, opc] = LOADSTORE[name];
  if (size === "reg") size = rt.x ? 3 : 2;
  if (opc === "s") opc = rt.x ? 2 : 3;
  if (name === "ldrsw" && !rt.x) fail("ldrsw needs an x register");
  const rest = ops.slice(1);
  if (rest[0] && rest[0].startsWith("=")) {
    fail("ldr =value is not supported here; use mov/movk or adr");
  }
  const mem = memOperand(rest, lookup);
  if (!mem) {
    // Load (literal) from a label.
    if (opc === 0 || name === "ldrb" || name === "ldrh" || name === "ldrsb" || name === "ldrsh") fail("bad addressing mode");
    const lit = name === "ldrsw" ? 2 : rt.x ? 1 : 0;
    return (lit << 30) | (0b011000 << 24) | (branchOffset(imm(rest[0], lookup), here, 19) << 5) | rt.n;
  }
  const rn = mem.base.n;
  const head = (size << 30) | (0b111 << 27);
  if (mem.index) {
    const r = mem.index.reg;
    const mod = mem.index.mod;
    let option = r.x ? 3 : 2;
    let S = 0;
    if (mod) {
      if (mod.kind === "lsl") option = 3;
      else if (mod.kind in EXTEND) option = EXTEND[mod.kind];
      else fail("bad index modifier");
      if (mod.amount) {
        if (mod.amount !== size) fail(`index shift must be ${size}`);
        S = 1;
      } else if (mod.kind !== "lsl" && /#/.test(String(mod.amount))) S = 1;
    }
    if (!(option & 2)) fail("index must be uxtw, lsl, sxtw or sxtx");
    return head | (opc << 22) | (1 << 21) | (r.n << 16) | (option << 13) | (S << 12) | (0b10 << 10) | (rn << 5) | rt.n;
  }
  if (mem.post !== null || mem.pre) {
    const v = Number(mem.post !== null ? mem.post : mem.offset);
    if (v < -256 || v > 255) fail("pre/post-index offset must be -256..255");
    return head | (opc << 22) | ((v & 0x1ff) << 12) | ((mem.pre ? 0b11 : 0b01) << 10) | (rn << 5) | rt.n;
  }
  const v = Number(mem.offset);
  const scale = 1 << size;
  if (!unscaledOnly && v >= 0 && v % scale === 0 && v / scale < 4096) {
    return head | (0b01 << 24) | (opc << 22) | ((v / scale) << 10) | (rn << 5) | rt.n;
  }
  if (v < -256 || v > 255) fail(`offset ${v} out of range`);
  return head | (opc << 22) | ((v & 0x1ff) << 12) | (rn << 5) | rt.n;
}

function pair(name, ops, lookup) {
  const rt = needReg(ops[0]);
  const rt2 = needReg(ops[1]);
  sameWidth(rt, rt2);
  const L = name.startsWith("ld") ? 1 : 0;
  let opcBits = rt.x ? 2 : 0;
  if (name === "ldpsw") {
    if (!rt.x) fail("ldpsw needs x registers");
    opcBits = 1;
  }
  const scale = name === "ldpsw" ? 4 : rt.x ? 8 : 4;
  const mem = memOperand(ops.slice(2), lookup);
  if (!mem || mem.index) fail("bad addressing mode for a pair");
  const off = Number(mem.post !== null ? mem.post : mem.offset);
  if (off % scale) fail(`pair offset must be a multiple of ${scale}`);
  const v = off / scale;
  if (v < -64 || v > 63) fail("pair offset out of range");
  const type = mem.post !== null ? 1 : mem.pre ? 3 : 2;
  return (opcBits << 30) | (0b101 << 27) | (type << 23) | (L << 22) | ((v & 0x7f) << 15) | (rt2.n << 10) | (mem.base.n << 5) | rt.n;
}

function exclusive(name, ops, lookup) {
  // ldxr, ldaxr, ldar, stxr, stlxr, stlr (+ b/h)
  const m = name.match(/^(ldxr|ldaxr|ldar|stxr|stlxr|stlr)(b|h)?$/);
  const kind = m[1];
  let rs = 31;
  let i = 0;
  if (kind === "stxr" || kind === "stlxr") {
    rs = needReg(ops[0]).n;
    i = 1;
  }
  const rt = needReg(ops[i]);
  const mem = memOperand(ops.slice(i + 1), lookup);
  if (!mem || mem.index || mem.offset !== 0n || mem.pre || mem.post !== null) fail("expected [xn]");
  const size = m[2] === "b" ? 0 : m[2] === "h" ? 1 : rt.x ? 3 : 2;
  const L = kind.startsWith("ld") ? 1 : 0;
  const o2 = kind === "ldar" || kind === "stlr" ? 1 : 0;
  const o0 = kind === "ldxr" || kind === "stxr" ? 0 : 1;
  return (size << 30) | (0b001000 << 24) | (o2 << 23) | (L << 22) | (rs << 16) | (o0 << 15) | (31 << 10) | (mem.base.n << 5) | rt.n;
}

function instruction(op, ops, here, lookup, pass) {
  const R = (k) => needReg(ops[k]);
  let m;

  // Branches
  if ((m = op.match(/^b\.?([a-z]{2})$/)) && COND[m[1]] !== undefined && op !== "bl") {
    return [(0b01010100 << 24) | (branchOffset(imm(ops[0], lookup), here, 19) << 5) | COND[m[1]]];
  }
  switch (op) {
    case "b": return [(0b000101 << 26) | branchOffset(imm(ops[0], lookup), here, 26)];
    case "bl": return [(0b100101 << 26) | branchOffset(imm(ops[0], lookup), here, 26)];
    case "cbz": case "cbnz": {
      const rt = R(0);
      return [((rt.x ? 1 : 0) << 31) | (0b011010 << 25) | ((op === "cbnz" ? 1 : 0) << 24) | (branchOffset(imm(ops[1], lookup), here, 19) << 5) | rt.n];
    }
    case "tbz": case "tbnz": {
      const rt = R(0);
      const bit = num(ops[1], lookup);
      if (bit < 0 || bit >= (rt.x ? 64 : 32)) fail("bit number out of range");
      return [((bit >> 5) << 31) | (0b011011 << 25) | ((op === "tbnz" ? 1 : 0) << 24) | ((bit & 31) << 19) | (branchOffset(imm(ops[2], lookup), here, 14) << 5) | rt.n];
    }
    case "br": return [0xd61f0000 | (R(0).n << 5)];
    case "blr": return [0xd63f0000 | (R(0).n << 5)];
    case "ret": return [0xd65f0000 | ((ops.length ? R(0).n : 30) << 5)];
    case "svc": return [0xd4000001 | ((num(ops[0], lookup) & 0xffff) << 5)];
    case "nop": return [0xd503201f];
    case "yield": return [0xd503203f];
    case "isb": return [0xd5033fdf];
    case "dsb": case "dmb": {
      const opt = { sy: 15, ish: 11, ishld: 9, ishst: 10, osh: 3, nsh: 7, ld: 13, st: 14 }[(ops[0] || "sy").toLowerCase()];
      if (opt === undefined) fail("unknown barrier option");
      return [(op === "dsb" ? 0xd503309f : 0xd50330bf) | (opt << 8)];
    }
    case "prfm": return [0xd503201f]; // a hint; harmless to drop
  }

  // Moves
  switch (op) {
    case "mov": {
      const rd = R(0);
      const src = reg(ops[1]);
      if (src) {
        sameWidth(rd, src);
        if (rd.sp || src.sp) return [((rd.x ? 1 : 0) << 31) | (0b100010 << 23) | (src.n << 5) | rd.n];
        return [((rd.x ? 1 : 0) << 31) | (0b0101010 << 24) | (src.n << 16) | (31 << 5) | rd.n];
      }
      const v = imm(ops[1], lookup);
      const w = movWide(rd, v);
      if (w !== null) return [w];
      return [logicalImm(rd.x ? 1 : 0, 1, rd, { n: 31 }, v)];
    }
    case "movz": case "movn": case "movk": {
      const rd = R(0);
      let v = imm(ops[1], lookup);
      let hw = 0;
      if (ops[2]) {
        const mod = modifier(ops[2], lookup);
        if (!mod || mod.kind !== "lsl" || mod.amount % 16) fail("shift must be lsl #0/16/32/48");
        hw = mod.amount / 16;
      }
      if (hw >= (rd.x ? 4 : 2)) fail("shift too large");
      if (v < 0n || v > 0xffffn) fail("immediate must be 0..65535");
      const opc = { movn: 0, movz: 2, movk: 3 }[op];
      return [((rd.x ? 1 : 0) << 31) | (opc << 29) | (0b100101 << 23) | (hw << 21) | (Number(v) << 5) | rd.n];
    }
    case "mvn": {
      const rd = R(0);
      return [logical(1, true, rd, { n: 31 }, ops[1], ops.slice(2), lookup)];
    }
    case "adr": case "adrp": {
      const rd = R(0);
      const target = Number(imm(ops[1], lookup));
      let off;
      if (op === "adr") off = target - here;
      else off = (target >> 12) - (here >> 12);
      if (off < -(1 << 20) || off >= 1 << 20) fail("adr target out of range");
      return [((op === "adrp" ? 1 : 0) << 31) | ((off & 3) << 29) | (0b10000 << 24) | (((off >> 2) & 0x7ffff) << 5) | rd.n];
    }
  }

  // Arithmetic and logic
  switch (op) {
    case "add": case "adds": case "sub": case "subs":
      return [addSub(op.startsWith("sub") ? 1 : 0, op.endsWith("s"), R(0), R(1), ops[2], ops.slice(3), lookup)];
    case "cmp": case "cmn": {
      const rn = R(0);
      return [addSub(op === "cmp" ? 1 : 0, true, { n: 31, x: rn.x, zr: true }, rn, ops[1], ops.slice(2), lookup)];
    }
    case "neg": case "negs": {
      const rd = R(0);
      return [addSub(1, op === "negs", rd, { n: 31, x: rd.x, zr: true }, ops[1], ops.slice(2), lookup)];
    }
    case "and": case "ands": case "orr": case "eor": case "bic": case "bics": case "orn": case "eon": {
      const opc = { and: 0, bic: 0, orr: 1, orn: 1, eor: 2, eon: 2, ands: 3, bics: 3 }[op];
      const invert = ["bic", "bics", "orn", "eon"].includes(op);
      return [logical(opc, invert, R(0), R(1), ops[2], ops.slice(3), lookup)];
    }
    case "tst": {
      const rn = R(0);
      return [logical(3, false, { n: 31, x: rn.x }, rn, ops[1], ops.slice(2), lookup)];
    }
    case "lsl": case "lsr": case "asr": case "ror": {
      const rd = R(0);
      const rn = R(1);
      const width = rd.x ? 64 : 32;
      const sf = rd.x ? 1 : 0;
      const rm = reg(ops[2]);
      if (rm) {
        const op2 = { lsl: 0b001000, lsr: 0b001001, asr: 0b001010, ror: 0b001011 }[op];
        return [(sf << 31) | (0b11010110 << 21) | (rm.n << 16) | (op2 << 10) | (rn.n << 5) | rd.n];
      }
      const s = num(ops[2], lookup);
      if (s < 0 || s >= width) fail("shift out of range");
      if (op === "lsl") return [bitfield(2, rd, rn, (width - s) % width, width - 1 - s)];
      if (op === "lsr") return [bitfield(2, rd, rn, s, width - 1)];
      if (op === "asr") return [bitfield(0, rd, rn, s, width - 1)];
      return [(sf << 31) | (0b100111 << 23) | (sf << 22) | (rn.n << 16) | (s << 10) | (rn.n << 5) | rd.n];
    }
    case "lslv": case "lsrv": case "asrv": case "rorv": {
      const rd = R(0);
      const op2 = { lslv: 0b001000, lsrv: 0b001001, asrv: 0b001010, rorv: 0b001011 }[op];
      return [((rd.x ? 1 : 0) << 31) | (0b11010110 << 21) | (R(2).n << 16) | (op2 << 10) | (R(1).n << 5) | rd.n];
    }
    case "ubfm": case "sbfm": case "bfm":
      return [bitfield({ sbfm: 0, bfm: 1, ubfm: 2 }[op], R(0), R(1), num(ops[2], lookup), num(ops[3], lookup))];
    case "ubfx": case "sbfx": case "bfxil": {
      const lsb = num(ops[2], lookup);
      const w = num(ops[3], lookup);
      return [bitfield({ sbfx: 0, bfxil: 1, ubfx: 2 }[op], R(0), R(1), lsb, lsb + w - 1)];
    }
    case "ubfiz": case "sbfiz": case "bfi": {
      const rd = R(0);
      const width = rd.x ? 64 : 32;
      const lsb = num(ops[2], lookup);
      const w = num(ops[3], lookup);
      return [bitfield({ sbfiz: 0, bfi: 1, ubfiz: 2 }[op], rd, R(1), (width - lsb) % width, w - 1)];
    }
    case "uxtb": case "uxth": {
      const rd = R(0);
      return [bitfield(2, { n: rd.n, x: false }, R(1), 0, op === "uxtb" ? 7 : 15)];
    }
    case "sxtb": case "sxth": case "sxtw":
      return [bitfield(0, R(0), R(1), 0, { sxtb: 7, sxth: 15, sxtw: 31 }[op])];
    case "extr": {
      const rd = R(0);
      const sf = rd.x ? 1 : 0;
      return [(sf << 31) | (0b100111 << 23) | (sf << 22) | (R(2).n << 16) | (num(ops[3], lookup) << 10) | (R(1).n << 5) | rd.n];
    }
    case "mul": case "mneg": case "madd": case "msub": {
      const rd = R(0);
      const ra = op === "madd" || op === "msub" ? R(3).n : 31;
      const o0 = op === "msub" || op === "mneg" ? 1 : 0;
      return [((rd.x ? 1 : 0) << 31) | (0b11011 << 24) | (R(2).n << 16) | (o0 << 15) | (ra << 10) | (R(1).n << 5) | rd.n];
    }
    case "smull": case "umull": case "smaddl": case "umaddl": case "smsubl": case "umsubl": case "smulh": case "umulh": {
      const op31 = { smull: 1, smaddl: 1, smsubl: 1, umull: 5, umaddl: 5, umsubl: 5, smulh: 2, umulh: 6 }[op];
      const o0 = op.endsWith("subl") ? 1 : 0;
      const ra = op.endsWith("addl") || op.endsWith("subl") ? R(3).n : 31;
      return [(1 << 31) | (0b11011 << 24) | (op31 << 21) | (R(2).n << 16) | (o0 << 15) | (ra << 10) | (R(1).n << 5) | R(0).n];
    }
    case "udiv": case "sdiv": {
      const rd = R(0);
      return [((rd.x ? 1 : 0) << 31) | (0b11010110 << 21) | (R(2).n << 16) | ((op === "udiv" ? 0b000010 : 0b000011) << 10) | (R(1).n << 5) | rd.n];
    }
    case "csel": case "csinc": case "csinv": case "csneg": {
      const rd = R(0);
      const [o, o2] = { csel: [0, 0], csinc: [0, 1], csinv: [1, 0], csneg: [1, 1] }[op];
      const cond = COND[ops[3].toLowerCase()];
      if (cond === undefined) fail("unknown condition");
      return [((rd.x ? 1 : 0) << 31) | (o << 30) | (0b11010100 << 21) | (R(2).n << 16) | (cond << 12) | (o2 << 10) | (R(1).n << 5) | rd.n];
    }
    case "cset": case "csetm": case "cinc": case "cinv": case "cneg": {
      const rd = R(0);
      const two = op === "cset" || op === "csetm";
      const rn = two ? 31 : R(1).n;
      const cond = COND[ops[two ? 1 : 2].toLowerCase()];
      if (cond === undefined || cond >= 14) fail("unknown condition");
      const [o, o2] = { cset: [0, 1], csetm: [1, 0], cinc: [0, 1], cinv: [1, 0], cneg: [1, 1] }[op];
      return [((rd.x ? 1 : 0) << 31) | (o << 30) | (0b11010100 << 21) | (rn << 16) | ((cond ^ 1) << 12) | (o2 << 10) | (rn << 5) | rd.n];
    }
    case "ccmp": case "ccmn": {
      const rn = R(0);
      const r = reg(ops[1]);
      const nzcv = num(ops[2], lookup);
      const cond = COND[ops[3].toLowerCase()];
      if (cond === undefined) fail("unknown condition");
      const o = op === "ccmp" ? 1 : 0;
      const second = r ? r.n : num(ops[1], lookup);
      if (!r && (second < 0 || second > 31)) fail("immediate must be 0..31");
      return [((rn.x ? 1 : 0) << 31) | (o << 30) | (1 << 29) | (0b11010010 << 21) | (second << 16) | (cond << 12) | ((r ? 0 : 1) << 11) | (rn.n << 5) | nzcv];
    }
    case "adc": case "adcs": case "sbc": case "sbcs": {
      const rd = R(0);
      const o = op.startsWith("sbc") ? 1 : 0;
      const S = op.endsWith("s") ? 1 : 0;
      return [((rd.x ? 1 : 0) << 31) | (o << 30) | (S << 29) | (0b11010000 << 21) | (R(2).n << 16) | (R(1).n << 5) | rd.n];
    }
    case "rbit": case "rev16": case "rev32": case "rev": case "clz": case "cls": {
      const rd = R(0);
      let opcode = { rbit: 0, rev16: 1, rev32: 2, clz: 4, cls: 5 }[op];
      if (op === "rev") opcode = rd.x ? 3 : 2;
      if (op === "rev32" && !rd.x) fail("rev32 needs x registers");
      return [((rd.x ? 1 : 0) << 31) | (1 << 30) | (0b11010110 << 21) | (opcode << 10) | (R(1).n << 5) | rd.n];
    }
  }

  // Memory
  if (op in LOADSTORE) return [loadStore(op, ops, here, lookup, false)];
  if ((m = op.match(/^(ld|st)ur(b|h|sb|sh|sw)?$/))) {
    return [loadStore(m[1] + "r" + (m[2] || ""), ops, here, lookup, true)];
  }
  if (op === "ldp" || op === "stp" || op === "ldpsw") return [pair(op, ops, lookup)];
  if (/^(ldxr|ldaxr|ldar|stxr|stlxr|stlr)(b|h)?$/.test(op)) return [exclusive(op, ops, lookup)];

  fail(`unsupported instruction "${op}"`);
}
