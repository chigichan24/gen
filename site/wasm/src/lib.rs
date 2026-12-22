//! gen in the browser.
//!
//! This crate compiles the kernel's own Generator, Function registry, Store
//! and A2UI renderer (the files under `kernel/src/`, included unchanged with
//! `#[path]`) to WebAssembly. Only the hardware underneath is replaced:
//!
//! | Kernel                         | Here                                   |
//! | ------------------------------ | -------------------------------------- |
//! | EL0 + MMU run native AArch64   | `cell.rs`: an AArch64 interpreter with the same user window and Cell system calls |
//! | virtio-gpu framebuffer         | a `Vec<u32>` the page copies to a canvas |
//! | virtio-console to the host     | `model`: calls into JavaScript (a fake model or the Claude API) |
//! | virtio-blk disk                | `blk`: sectors kept in the browser's localStorage |
//! | PL031 / generic timer          | the browser's clock                    |

#![allow(dead_code, static_mut_refs)]

extern crate alloc;

/// The kernel prints to the UART; here each line goes to the page.
macro_rules! println {
    () => { $crate::web::log("") };
    ($($arg:tt)*) => { $crate::web::log(&alloc::format!($($arg)*)) };
}
pub(crate) use println;

// ---- the kernel's own code, unchanged ----
#[path = "../../../kernel/src/a2ui.rs"]
mod a2ui;
#[path = "../../../kernel/src/a2ui_process.rs"]
mod a2ui_process;
#[path = "../../../kernel/src/a2ui_schema.rs"]
mod a2ui_schema;
#[path = "../../../kernel/src/anticipate.rs"]
mod anticipate;
#[path = "../../../kernel/src/contract.rs"]
mod contract;
#[path = "../../../kernel/src/device_functions.rs"]
mod device_functions;
#[path = "../../../kernel/src/function.rs"]
mod function;
#[path = "../../../kernel/src/generator.rs"]
mod generator;
/// `kernel/src/font.rs` with downloaded instead of embedded fonts (build.rs).
mod font {
    include!(concat!(env!("OUT_DIR"), "/font.rs"));
}
#[path = "../../../kernel/src/gfx.rs"]
mod gfx;
#[path = "../../../kernel/src/isolation.rs"]
mod isolation;
#[path = "../../../kernel/src/permission.rs"]
mod permission;
#[path = "../../../kernel/src/photo.rs"]
mod photo;
#[path = "../../../kernel/src/registry.rs"]
mod registry;
#[path = "../../../kernel/src/signals.rs"]
mod signals;
#[path = "../../../kernel/src/store.rs"]
mod store;

// ---- stand-ins for hardware ----
mod blk;
mod cell;
mod fontdata;
mod model;
mod web;

pub mod mmu {
    pub use crate::isolation::{USER_WINDOW, USER_WINDOW_SIZE};
}

pub mod timer {
    pub const TICK_HZ: u64 = 10;
    /// Ticks since boot at 10 Hz, from the browser's clock.
    pub fn ticks() -> u64 {
        crate::web::uptime_ms() * TICK_HZ / 1000
    }
}

/// The demo has no network of its own, so it asks no registry.
pub mod net {
    pub fn connected() -> bool {
        false
    }
}
pub mod registry_net {
    use alloc::string::String;
    use alloc::vec::Vec;
    pub fn origin() -> String {
        String::new()
    }
    pub fn fetch(_id: &str) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
}

/// The browser has no external provider (docs/providers.md), so no
/// Function is ever external here.
pub mod provider {
    use crate::function::Error;
    use alloc::string::String;
    pub fn call(_package: &str, _id: &str, _args: &str) -> Result<String, Error> {
        Err(Error::NotFound)
    }
}

/// The page has no network of its own to offer, so there are no HTTPS
/// Functions here (kernel/src/https.rs).
pub mod https {
    use alloc::string::String;
    pub const PACKAGE: &str = "https";
    pub fn origin(_args: &str) -> Option<String> {
        None
    }
    pub fn is_origin(_package: &str) -> bool {
        false
    }
}

pub mod rtc {
    use alloc::string::String;
    pub fn iso8601() -> String {
        crate::web::iso8601()
    }
}

use alloc::string::String;
use alloc::vec::Vec;

use a2ui::Renderer;
use function::registry;
use generator::{Generator, Intent, SCREEN_HEIGHT, SCREEN_WIDTH};
use gfx::Canvas;
use store::Store;

const HOME: &str = include_str!(concat!(env!("OUT_DIR"), "/home.json"));

struct Device {
    renderer: Renderer,
    generator: Generator,
    store: Store,
    pixels: Vec<u32>,
}

static mut DEVICE: Option<Device> = None;

fn device() -> &'static mut Device {
    // SAFETY: the page calls in from one thread, one call at a time.
    unsafe { DEVICE.as_mut().expect("gen_boot first") }
}

/// Boot: register device Functions, open the Store (disk bytes were handed
/// over with `gen_set_disk`), restore Cells and the last screen.
#[unsafe(no_mangle)]
pub extern "C" fn gen_boot() {
    println!("gen: hello from the kernel (WebAssembly build)");
    *registry() = function::Registry::new();
    device_functions::register_all(registry());
    println!("gen: display ready, touch ready");
    let mut store = Store::open().expect("disk");
    println!("gen: store: {} KiB disk", store.capacity() / 1024);
    let mut generator = Generator::new(alloc::boxed::Box::new(model::JsModel), alloc::boxed::Box::new(model::JsToolchain));
    let mut saved_surface = None;
    match store.load(registry()) {
        Ok(Some(saved)) => {
            println!("gen: store: loaded {} generated Cells", saved.cells);
            generator.restore(saved.history);
            saved_surface = saved.surface;
        }
        Ok(None) => println!("gen: store: empty disk"),
        Err(e) => println!("gen: store: could not load: {e}"),
    }
    println!("gen: nothing is installed; everything will be generated on demand");
    let mut renderer = Renderer::new();
    let restored = saved_surface.is_some_and(|s| renderer.apply(&s).is_ok());
    if restored {
        println!("gen: store: restored the last screen");
    } else if let Err(e) = renderer.apply(HOME) {
        println!("gen: bad home surface: {e}");
    }
    let pixels = alloc::vec![0; (SCREEN_WIDTH * SCREEN_HEIGHT) as usize];
    // SAFETY: single thread.
    unsafe { DEVICE = Some(Device { renderer, generator, store, pixels }) };
    draw(false);
}

/// Draw the screen; `busy` adds the shell's "Generating..." bar. Returns
/// a pointer to 360x720 pixels in 0x00RRGGBB.
#[unsafe(no_mangle)]
pub extern "C" fn gen_frame(busy: bool) -> *const u32 {
    draw(busy);
    device().pixels.as_ptr()
}

fn draw(busy: bool) {
    let d = device();
    let mut canvas = Canvas { pixels: &mut d.pixels, width: SCREEN_WIDTH, height: SCREEN_HEIGHT };
    d.renderer.render(&mut canvas);
    if busy {
        // Same as draw_banner in kernel/src/shell.rs.
        let (width, height) = (SCREEN_WIDTH, SCREEN_HEIGHT);
        canvas.fill(0, height - 40, width, 40, 0x1f1f1f);
        let style = gfx::Style { px: 16, lang: font::Lang::DEFAULT };
        canvas.text(16, height - 30, "Generating...", style, 0xffffff, width - 16);
    }
}

/// The A2UI action a tap at (x, y) would send, or 0 if it hits no Button.
/// The text is left in the output buffer.
#[unsafe(no_mangle)]
pub extern "C" fn gen_tap(x: u32, y: u32) -> u32 {
    match device().renderer.tap(x, y) {
        Some(action) => {
            println!("action: {action}");
            web::set_output(action);
            1
        }
        None => 0,
    }
}

/// Hand an Intent to the Generator: `kind` 0 is typed text, 1 an A2UI
/// action (from `gen_tap`). Then save to the Store, as the shell does.
#[unsafe(no_mangle)]
pub extern "C" fn gen_intent(kind: u32, ptr: *const u8, len: usize) {
    let text = web::take_string(ptr, len);
    let d = device();
    let intent = if kind == 0 { Intent::Text(text) } else { Intent::Action(text) };
    if let Err(e) = d.generator.handle(intent, &mut d.renderer) {
        println!("gen: generator error: {e}");
    }
    if let Err(e) = d.store.save(registry(), &d.renderer, d.generator.history()) {
        println!("gen: store: could not save: {e}");
    }
    draw(false);
}

/// What the system holds now, for the inspector: every Function and the
/// top surface. Left in the output buffer as JSON.
#[unsafe(no_mangle)]
pub extern "C" fn gen_inspect() -> usize {
    use serde_json::json;
    let functions: Vec<_> = registry()
        .iter()
        .map(|f| match &f.implementation {
            function::Implementation::Device(_) => json!({
                "id": f.id, "kind": "device", "instructions": f.instructions, "uses": f.uses,
            }),
            function::Implementation::Cell { code, grants } => json!({
                "id": f.id, "kind": "cell", "instructions": f.instructions, "uses": f.uses,
                "lastUsed": f.last_used, "grants": grants, "bytes": code.len(),
                "code": code.iter().map(|b| alloc::format!("{b:02x}")).collect::<String>(),
            }),
            function::Implementation::ProvedCell { code, params, .. } => json!({
                "id": f.id, "kind": "proved-cell", "instructions": f.instructions, "uses": f.uses,
                "lastUsed": f.last_used, "params": params, "bytes": code.len(),
                "code": code.iter().map(|b| alloc::format!("{b:02x}")).collect::<String>(),
            }),
            function::Implementation::External { package } => json!({
                "id": f.id, "kind": "external", "instructions": f.instructions, "uses": f.uses,
                "package": package,
            }),
        })
        .collect();
    let d = device();
    let doc = json!({
        "clock": registry().clock,
        "functions": functions,
        "surface": d.renderer.export(),
        "height": d.renderer.content_height(SCREEN_WIDTH),
        "history": d.generator.history().iter().map(|m| json!({"role": m.role, "content": m.content})).collect::<Vec<_>>(),
    });
    web::set_output(doc.to_string())
}

/// Run raw AArch64 machine code as a Cell, granted `clock#now` and
/// `weather#today` as in the kernel's boot-time demo. Prints how it ended.
#[unsafe(no_mangle)]
pub extern "C" fn gen_run_cell(ptr: *const u8, len: usize) {
    let code = web::take_bytes(ptr, len);
    let outcome = cell::run(&code, &["clock#now", "weather#today"]);
    println!("gen: -> {outcome}");
}
