// Loads gen.wasm (the kernel's Generator, Store and A2UI renderer built for
// WebAssembly) and provides what the kernel would get from hardware and
// from the host: a model, an assembler, a disk, a clock.
//
// Runs in a Web Worker on the page, and in Node for tests.

export const WIDTH = 360;
export const HEIGHT = 720;

export async function loadGen(wasmBytes, { complete, assemble, onLog, onEvent, onDisk }) {
  let ex = null;
  const enc = new TextEncoder();
  const dec = new TextDecoder();
  const bootAt = Date.now();
  const mem = () => new Uint8Array(ex.memory.buffer);
  const str = (ptr, len) => dec.decode(mem().subarray(ptr, ptr + len));
  const pass = (bytes) => {
    const ptr = ex.gen_alloc(bytes.length);
    mem().set(bytes, ptr);
    return ptr;
  };
  // A reply for the kernel: (ptr << 32) | len, error replies start with \0.
  const reply = (fn) => {
    let text;
    try {
      text = fn();
    } catch (e) {
      text = "\0" + (e && e.message ? e.message : String(e));
    }
    const bytes = enc.encode(text);
    const ptr = pass(bytes);
    return (BigInt(ptr) << 32n) | BigInt(bytes.length);
  };

  const imports = {
    gen: {
      js_log: (p, n) => onLog(str(p, n)),
      js_event: (p, n) => onEvent(JSON.parse(str(p, n))),
      js_uptime_ms: () => Date.now() - bootAt,
      js_unix_secs: () => Date.now() / 1000,
      js_complete: (sp, sn, mp, mn) => {
        const system = str(sp, sn);
        const messages = JSON.parse(str(mp, mn));
        return reply(() => {
          onEvent({ type: "request", system, messages });
          const text = complete(system, messages);
          onEvent({ type: "reply", text, cell: system.startsWith("You write Cells") });
          return text;
        });
      },
      js_assemble: (p, n) => {
        const source = str(p, n);
        return reply(() => {
          const hex = assemble(source);
          onEvent({ type: "assembled", bytes: hex.length / 2 });
          return hex;
        });
      },
      js_disk_written: (p, n) => onDisk && onDisk(mem().slice(p, p + n)),
    },
  };
  const { instance } = await WebAssembly.instantiate(wasmBytes, imports);
  ex = instance.exports;

  const output = () => str(ex.gen_output_ptr(), ex.gen_output_len());
  return {
    /** Font files in the order ja, zh-Hans, zh-Hant, ko (before boot). */
    boot(disk, fonts) {
      fonts.forEach((bytes, i) => ex.gen_set_font(i, pass(bytes), bytes.length));
      if (disk && disk.length) ex.gen_set_disk(pass(disk), disk.length);
      else ex.gen_set_disk(0, 0);
      ex.gen_boot();
    },
    /** 360x720 pixels as RGBA bytes. */
    frame(busy = false) {
      const ptr = ex.gen_frame(busy);
      const src = new Uint32Array(ex.memory.buffer, ptr, WIDTH * HEIGHT);
      const rgba = new Uint8ClampedArray(WIDTH * HEIGHT * 4);
      for (let i = 0; i < src.length; i++) {
        const c = src[i];
        rgba[i * 4] = (c >> 16) & 0xff;
        rgba[i * 4 + 1] = (c >> 8) & 0xff;
        rgba[i * 4 + 2] = c & 0xff;
        rgba[i * 4 + 3] = 255;
      }
      return rgba;
    },
    /** The A2UI action a tap would send, or null. */
    tap(x, y) {
      return ex.gen_tap(x, y) ? output() : null;
    },
    intent(kind, text) {
      const bytes = enc.encode(text);
      ex.gen_intent(kind === "action" ? 1 : 0, pass(bytes), bytes.length);
    },
    inspect() {
      ex.gen_inspect();
      return JSON.parse(output());
    },
    runCell(hex) {
      const bytes = new Uint8Array(hex.match(/../g).map((h) => parseInt(h, 16)));
      ex.gen_run_cell(pass(bytes), bytes.length);
    },
  };
}
