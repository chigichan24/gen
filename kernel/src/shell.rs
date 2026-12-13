//! The shell: the only thing on screen is A2UI surfaces.
//!
//! Until the Generator exists (roadmap step 5), a tiny stand-in agent
//! answers actions locally so the loop from tap to new UI can be seen.

use alloc::format;
use alloc::string::String;
use core::arch::asm;

use crate::a2ui::Renderer;
use crate::gfx::Canvas;
use crate::gpu::Gpu;
use crate::input::Input;

const DEMO_SURFACE: &str = r##"{"version":"1.0","createSurface":{
  "surfaceId":"home",
  "catalogId":"https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
  "dataModel":{"count":0,"status":"Nothing has been generated yet."},
  "components":[
    {"id":"root","component":"Column","children":["title","intro","card","tap","divider","caption"]},
    {"id":"title","component":"Text","text":"# gen"},
    {"id":"intro","component":"Text","text":"This screen is an A2UI surface. No app drew it."},
    {"id":"card","component":"Card","child":"card_body"},
    {"id":"card_body","component":"Column","children":["count_label","count"]},
    {"id":"count_label","component":"Text","text":"Taps sent as A2UI actions","variant":"caption"},
    {"id":"count","component":"Text","text":{"@path":"/count"},"variant":"h1"},
    {"id":"tap","component":"Button","variant":"primary","child":"tap_label",
     "action":{"event":{"name":"increment","context":{"count":{"@path":"/count"}}}}},
    {"id":"tap_label","component":"Text","text":"Tap me"},
    {"id":"divider","component":"Divider"},
    {"id":"caption","component":"Text","text":{"@path":"/status"},"variant":"caption"}
  ]}}"##;

pub fn run(mut gpu: Gpu, mut input: Option<Input>) -> ! {
    let mut renderer = Renderer::new();
    if let Err(e) = renderer.apply(DEMO_SURFACE) {
        crate::println!("gen: bad surface: {e}");
    }
    draw(&mut renderer, &mut gpu);

    loop {
        // SAFETY: sleeps until the next interrupt (the timer ticks at 10 Hz).
        unsafe { asm!("wfi") };
        let Some((x, y)) = input.as_mut().and_then(Input::poll) else {
            continue;
        };
        let Some(action) = renderer.tap(x, y) else {
            continue;
        };
        crate::println!("action: {action}");
        for reply in stand_in_agent(&renderer, &action) {
            if let Err(e) = renderer.apply(&reply) {
                crate::println!("gen: bad reply: {e}");
            }
        }
        draw(&mut renderer, &mut gpu);
    }
}

fn draw(renderer: &mut Renderer, gpu: &mut Gpu) {
    let (width, height) = (gpu.width, gpu.height);
    let mut canvas = Canvas { pixels: gpu.pixels(), width, height };
    renderer.render(&mut canvas);
    gpu.present();
}

/// Answers `increment` by updating the data model, as an agent would.
fn stand_in_agent(renderer: &Renderer, action: &str) -> [String; 2] {
    let count = renderer.data("home", "/count").and_then(|v| v.as_u64()).unwrap_or(0) + 1;
    let _ = action;
    [
        format!(r#"{{"version":"1.0","updateDataModel":{{"surfaceId":"home","path":"/count","value":{count}}}}}"#),
        format!(
            r#"{{"version":"1.0","updateDataModel":{{"surfaceId":"home","path":"/status","value":"Last action at {}"}}}}"#,
            crate::rtc::iso8601()
        ),
    ]
}
