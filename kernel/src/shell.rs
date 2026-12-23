//! The shell: the only thing on screen is A2UI surfaces.
//!
//! Every tap on a surface and every line typed on the serial console is an
//! Intent for the Generator, which answers with the next screen. So is what
//! the user says, where gen can hear (voice.rs).

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::a2ui::Renderer;
use crate::generator::{Generator, Intent, KEPT};
use crate::font::Lang;
use crate::gfx::{Canvas, Style};
use crate::gpu::Gpu;
use crate::function::registry;
use crate::input::Input;
use crate::store::Store;
use crate::uart::Uart;
use crate::voice::{self, Bar, Outcome};
use core::sync::atomic::Ordering;

const HOME: &str = r##"{"version":"1.0","createSurface":{
  "surfaceId":"main",
  "catalogId":"https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json",
  "components":[
    {"id":"root","component":"Column","children":["title","intro","s1","s2","s3","hint"]},
    {"id":"title","component":"Text","text":"# gen"},
    {"id":"intro","component":"Text","text":"Nothing is installed. Say what you need."},
    {"id":"s1","component":"Button","child":"s1_label","action":{"event":{"name":"suggestion","context":{"text":"What time is it?"}}}},
    {"id":"s1_label","component":"Text","text":"What time is it?"},
    {"id":"s2","component":"Button","child":"s2_label","action":{"event":{"name":"suggestion","context":{"text":"買い物リストを作って"}}}},
    {"id":"s2_label","component":"Text","text":"買い物リストを作って"},
    {"id":"s3","component":"Button","child":"s3_label","action":{"event":{"name":"suggestion","context":{"text":"Count my taps"}}}},
    {"id":"s3_label","component":"Text","text":"Count my taps"},
    {"id":"hint","component":"Text","variant":"caption","text":"Or type on the serial console and press Enter."}
  ]}}"##;

pub fn run(
    mut gpu: Gpu,
    mut input: Option<Input>,
    mut generator: Option<Generator>,
    mut store: Option<Store>,
    saved_surface: Option<String>,
) -> ! {
    let mut renderer = Renderer::new();
    // Come back to the screen the user left; fall back to home.
    let restored = saved_surface.is_some_and(|s| renderer.apply(&s).is_ok());
    if restored {
        crate::println!("gen: store: restored the last screen");
    } else if let Err(e) = renderer.apply(&home()) {
        crate::println!("gen: bad home surface: {e}");
    }
    draw(&mut renderer, &mut gpu);
    // The home screen is up: what it offers changes when a radio or a
    // microphone comes or goes.
    let mut at_home = !restored;
    let mut had_wifi = crate::wifi::available();
    // Bytes typed so far: UTF-8, so a character may span several reads.
    let mut typed: Vec<u8> = Vec::new();

    loop {
        // Until the next interrupt (the timer ticks at 10 Hz), the guest
        // runs if there is one; otherwise gen sleeps.
        if !generator.as_mut().is_some_and(Generator::idle) {
            crate::guest::idle();
        }
        let hears = crate::mic::present() && generator.as_mut().is_some_and(Generator::can_hear);
        if hears != can_talk() || crate::wifi::available() != had_wifi {
            KEPT.store(if hears { voice::BAR } else { 0 }, Ordering::Relaxed);
            had_wifi = crate::wifi::available();
            if at_home {
                renderer = Renderer::new();
                if let Err(e) = renderer.apply(&home()) {
                    crate::println!("gen: bad home surface: {e}");
                }
            }
            draw(&mut renderer, &mut gpu);
        }

        let mut intent = None;
        while let Some(byte) = Uart.try_read_byte() {
            match byte {
                b'\r' | b'\n' if !typed.is_empty() => {
                    crate::println!("");
                    let line = String::from_utf8_lossy(&core::mem::take(&mut typed)).into_owned();
                    intent = Some(Intent::Text(line));
                }
                0x20..=0x7e | 0x80..=0xff => {
                    typed.push(byte);
                    Uart.put_byte(byte);
                }
                _ => {}
            }
        }
        // Taps and lines from the debug bridge (debug_bridge.rs) count as
        // the user's own.
        crate::debug_bridge::service();
        let mut tap = input.as_mut().and_then(Input::poll);
        if tap.is_none() && intent.is_none() {
            match crate::debug_bridge::next_event() {
                Some(crate::debug_bridge::Event::Tap(x, y)) => tap = Some((x, y)),
                Some(crate::debug_bridge::Event::Text(line)) => intent = Some(Intent::Text(line)),
                Some(crate::debug_bridge::Event::Notification(app, text)) => {
                    crate::signals::post(&app, &text);
                }
                Some(crate::debug_bridge::Event::Speed(url, max)) => crate::net::speed(&url, max),
                None => {}
            }
        }
        if let Some((x, y)) = tap {
            if can_talk() && voice::hit(y, gpu.height) {
                let outcome = generator.as_mut().map(|g| voice::listen(&mut gpu, &mut input, g));
                match outcome {
                    Some(Ok(Outcome::Said(text))) => intent = Some(Intent::Spoken(text)),
                    Some(Err(e)) => {
                        crate::println!("gen: voice: {e}");
                        draw_banner(&mut renderer, &mut gpu, &alloc::format!("Could not listen: {e}"));
                        continue;
                    }
                    Some(Ok(Outcome::Nothing)) | None => {
                        draw(&mut renderer, &mut gpu);
                        continue;
                    }
                }
            } else if let Some(action) = renderer.tap(x, y) {
                if opens_wifi(&action) {
                    let ja = generator.as_ref().is_some_and(Generator::japanese);
                    crate::wifi::open(&mut gpu, &mut input, ja);
                    draw(&mut renderer, &mut gpu);
                    continue;
                }
                crate::println!("action: {action}");
                intent = Some(Intent::Action(action));
            }
        }
        let Some(intent) = intent else {
            // Nothing asked: gen may propose something from what came in.
            crate::provider::poll_notifications();
            if let Some(generator) = generator.as_mut().filter(|_| crate::signals::fresh()) {
                match generator.anticipate(&mut renderer) {
                    Ok(true) => {
                        at_home = false;
                        draw(&mut renderer, &mut gpu);
                    }
                    Ok(false) => {}
                    Err(e) => crate::println!("gen: anticipation: {e}"),
                }
            }
            continue;
        };
        let Some(generator) = generator.as_mut() else {
            crate::println!("gen: no model backend; start QEMU with tools/qemu.py --model ...");
            // Say so on screen too: on a phone the log is hidden, and the
            // tap would look ignored.
            let what = match &intent {
                Intent::Action(a) => alloc::format!("{a}"),
                Intent::Text(t) | Intent::Spoken(t) => t.clone(),
            };
            draw_banner(&mut renderer, &mut gpu, &alloc::format!("No model connected: {what}"));
            continue;
        };
        // What gen heard stays in view while it answers, so the user sees
        // why, should the answer be a strange one.
        let banner = match &intent {
            Intent::Spoken(text) => text.clone(),
            _ => String::from("Generating..."),
        };
        draw_banner(&mut renderer, &mut gpu, &banner);
        at_home = false;
        // Show the screen line by line while a model on this device writes
        // it: that takes seconds, and the first line is often the answer.
        let shared = Rc::new(RefCell::new(gpu));
        generator.live = Some(live_view(shared.clone(), banner));
        let result = generator.handle(intent, &mut renderer);
        generator.live = None;
        gpu = Rc::into_inner(shared).expect("only the live view shared it").into_inner();
        if let Err(e) = result {
            crate::println!("gen: generator error: {e}");
            // On a phone the log is hidden: say it on screen.
            draw_banner(&mut renderer, &mut gpu, &alloc::format!("Could not generate: {e}"));
            continue;
        }
        draw(&mut renderer, &mut gpu);
        if let Some(store) = store.as_mut() {
            let history = generator.history();
            if let Err(e) = store.save(registry(), &renderer, history) {
                crate::println!("gen: store: could not save: {e}");
            }
        }
    }
}

/// Draws the finished lines of a sketch (sketch.rs) as it grows.
fn live_view(gpu: Rc<RefCell<Gpu>>, banner: String) -> Box<dyn FnMut(&str)> {
    let mut shown = 0;
    Box::new(move |text| {
        let whole = text.rfind('\n').map_or("", |end| &text[..end]);
        if whole.len() == shown {
            return;
        }
        shown = whole.len();
        if whole.trim().is_empty() || whole.trim_start().starts_with('@') {
            return; // nothing yet, or a Function call
        }
        let mut renderer = Renderer::new();
        if renderer.apply(&crate::sketch::expand(whole)).is_ok() {
            draw_banner(&mut renderer, &mut gpu.borrow_mut(), &banner);
        }
    })
}

/// The home screen, with a way to Wi-Fi where there is a radio (without a
/// network a phone may have no model to ask), and a word about the button to
/// talk where there is one.
fn home() -> String {
    let mut home = String::from(HOME);
    if can_talk() {
        home = home.replace("Or type on the serial console and press Enter.", "Tap the microphone and say it: 話しかけてください。");
    }
    if !crate::wifi::available() {
        return home;
    }
    home.replace("\"s3\",\"hint\"", "\"s3\",\"wifi\",\"hint\"").replace(
        "\n  ]}}",
        &alloc::format!(
            r#",
    {{"id":"wifi","component":"Button","child":"wifi_label","action":{{"event":{{"name":"{}"}}}}}},
    {{"id":"wifi_label","component":"Text","text":"Wi-Fi"}}
  ]}}}}"#,
            crate::wifi::OPEN
        ),
    )
}

/// Is the bar with the button to talk on screen?
fn can_talk() -> bool {
    KEPT.load(Ordering::Relaxed) > 0
}

/// Is `action` a tap on a Wi-Fi button? It opens gen's own screen and goes
/// to no model.
fn opens_wifi(action: &str) -> bool {
    let action: serde_json::Value = serde_json::from_str(action).unwrap_or_default();
    crate::wifi::available() && action["action"]["name"] == crate::wifi::OPEN
}

fn draw(renderer: &mut Renderer, gpu: &mut Gpu) {
    paint(renderer, gpu, &Bar::Ready);
    gpu.present();
}

/// The surface, and below it gen's own bar where there is one.
fn paint(renderer: &mut Renderer, gpu: &mut Gpu, bar: &Bar) {
    let (width, height) = (gpu.width, gpu.height);
    let room = height - KEPT.load(Ordering::Relaxed);
    let pixels = gpu.pixels();
    renderer.render(&mut Canvas { pixels: &mut pixels[..(width * room) as usize], width, height: room });
    if room < height {
        voice::draw(&mut Canvas { pixels, width, height }, bar, false);
    }
}

/// The current screen with one line at the bottom, such as
/// "Generating...": in the bar, or over the surface where there is none.
fn draw_banner(renderer: &mut Renderer, gpu: &mut Gpu, text: &str) {
    paint(renderer, gpu, &Bar::Busy(text));
    if !can_talk() {
        let (width, height) = (gpu.width, gpu.height);
        let mut canvas = Canvas { pixels: gpu.pixels(), width, height };
        canvas.fill(0, height - 40, width, 40, 0x1f1f1f);
        let style = Style { px: 16, lang: Lang::DEFAULT };
        canvas.text(16, height - 30, text, style, 0xffffff, width - 16);
    }
    gpu.present();
}
