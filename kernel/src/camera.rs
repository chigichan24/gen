//! The camera: device Functions `camera#info` and `camera#capture`.
//!
//! A frame comes from a *frame source* over its own line link, with the
//! `gen-camera/1` protocol (docs/camera.md): on QEMU the console on a
//! two-port bus (`tools/qemu.py --camera`), on the Pixel 8 the debug
//! bridge's `localabstract:gen-camera` stream. The frame source is the
//! gen-camera package's (github.com/chigichan24/gen-camera): a test card,
//! an image file, or a computer's camera. A sensor driver on the phone can
//! take its place later without changing the Functions.
//!
//!   gen:    {"type": "hello", "protocol": "gen-camera/1"}
//!   source: {"type": "hello", "protocol": "gen-camera/1", "source": name,
//!            "cameras": [{"id": "back", "facing": "back"|"front"|"external", "name": text}]}
//!   gen:    {"type": "capture", "camera": id, "maxWidth": n, "maxHeight": n}
//!   source: {"type": "frame", "camera": id, "width": n, "height": n,
//!            "format": "rgb888", "data": base64}
//!   source: {"type": "error", "error": text}
//!
//! Every line carries the request's `id`, as on the model link. The frame
//! is checked (`photo::check`) and kept in gen's album; the caller gets
//! only its URL and size. The camera is a sensor, so like an app it runs
//! only once the user allowed it (`permission::Kind::Sensor`).

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use serde_json::{json, Value};

use crate::appfunctions::code;
use crate::function::{Error, Function, Implementation, Param, Registry, Type};
use crate::model::{HostLink, LineLink};
use crate::photo;
use crate::timer::TICK_HZ;

pub const PROTOCOL: &str = "gen-camera/1";
pub const PACKAGE: &str = "camera";

const HELLO_TICKS: u64 = 2 * TICK_HZ;
/// A computer's camera can take a few seconds to start.
const CAPTURE_TICKS: u64 = 15 * TICK_HZ;

static mut LINK: Option<Rc<RefCell<HostLink>>> = None;

/// A camera built into the device, used when no frame source is connected
/// (the Pixel 8's main and front cameras, `zuma_csis`).
#[derive(Clone, Copy)]
pub struct Builtin {
    pub id: &'static str,
    pub name: &'static str,
    /// "back" or "front", as camera#info says.
    pub facing: &'static str,
    /// Can it take a photo now (its tables are loaded)?
    pub ready: fn() -> bool,
    /// A developed photo of at most this size: its width, height and RGB;
    /// the log of its steps goes in the Vec.
    pub shoot: fn(u32, u32, &mut Vec<String>) -> Result<(u32, u32, Vec<u8>), String>,
}

static mut BUILTINS: Vec<Builtin> = Vec::new();
static mut REGISTERED: bool = false;

/// The built-in cameras that can take a photo now, in the order offered.
fn builtins() -> Vec<Builtin> {
    // SAFETY: as in `link`.
    unsafe { (*(&raw const BUILTINS)).iter().copied().filter(|b| (b.ready)()).collect() }
}

#[cfg_attr(not(feature = "board-pixel8"), allow(dead_code))]
/// Offer a built-in camera (the Functions are registered if no frame
/// source link did); the first offered is the default.
pub fn add_builtin(registry: &mut Registry, camera: Builtin) {
    // SAFETY: as in `link`; set at boot.
    unsafe { (*(&raw mut BUILTINS)).push(camera) };
    register(registry);
}

/// A connected frame source's link.
fn connected_link() -> Option<Rc<RefCell<HostLink>>> {
    link().filter(|l| l.borrow().connected())
}

fn link() -> Option<Rc<RefCell<HostLink>>> {
    // SAFETY: only the boot core runs kernel code, never re-entrantly.
    unsafe { (*(&raw const LINK)).clone() }
}

/// Register the camera Functions if QEMU gave gen a camera console.
/// Nothing is asked of the frame source until a call.
pub fn init(registry: &mut Registry) {
    if let Some(console) = crate::console::Console::init_camera() {
        attach(registry, Box::new(console));
    }
}

/// With no camera console, offer the debug bridge's camera stream (on the
/// phone a host connects a frame source whenever it opens the stream).
pub fn attach_bridge(registry: &mut Registry) {
    if link().is_some() {
        return;
    }
    if let Some(stream) = crate::debug_bridge::camera_link() {
        attach(registry, Box::new(stream));
    }
}

fn attach(registry: &mut Registry, console: Box<dyn LineLink>) {
    crate::println!("gen: camera: waiting for a frame source (gen-camera/1)");
    // SAFETY: as in `link`; set once at boot.
    unsafe { *(&raw mut LINK) = Some(HostLink::over(console)) };
    register(registry);
}

fn unavailable(message: String) -> Error {
    Error::App { code: code::SYSTEM_ERROR, message }
}

/// Say hello; the source's answer lists its cameras.
fn hello(link: &mut HostLink) -> Result<Value, Error> {
    if !link.connected() {
        return Err(unavailable(String::from("no camera is connected")));
    }
    let reply = link
        .request_within(json!({ "type": "hello", "protocol": PROTOCOL }), Some(HELLO_TICKS))
        .map_err(|e| unavailable(format!("the camera did not answer: {e}")))?;
    if reply["protocol"] != PROTOCOL {
        return Err(unavailable(String::from("the camera speaks another protocol")));
    }
    Ok(reply)
}

fn cameras(hello: &Value) -> Vec<Value> {
    hello["cameras"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            let id = c["id"].as_str()?;
            Some(json!({
                "id": id,
                "facing": c["facing"].as_str().unwrap_or("external"),
                "name": c["name"].as_str().unwrap_or(id),
            }))
        })
        .collect()
}

fn info(args: &str) -> Result<String, Error> {
    if serde_json::from_str::<Value>(args).ok().filter(Value::is_object).is_none() {
        return Err(Error::InvalidArgument("camera#info takes no arguments"));
    }
    let photos: Vec<Value> = photo::album()
        .iter()
        .map(|p| json!({ "photo": p.url(), "width": p.width, "height": p.height, "camera": p.camera }))
        .collect();
    let built_in = builtins();
    if connected_link().is_none() && !built_in.is_empty() {
        let cameras: Vec<Value> =
            built_in.iter().map(|b| json!({ "id": b.id, "facing": b.facing, "name": b.name })).collect();
        return Ok(json!({ "source": "built-in", "cameras": cameras, "photos": photos }).to_string());
    }
    let link = link().ok_or_else(|| unavailable(String::from("this device has no camera")))?;
    let hello = hello(&mut link.borrow_mut())?;
    Ok(json!({
        "source": hello["source"].as_str().unwrap_or(""),
        "cameras": cameras(&hello),
        "photos": photos,
    })
    .to_string())
}

/// A photo from a built-in camera: the one named, or the first.
fn capture_builtin(built_in: &[Builtin], camera: Option<&str>, max_w: u32, max_h: u32) -> Result<String, Error> {
    let b = match camera {
        Some(id) => *built_in.iter().find(|b| b.id == id).ok_or(Error::InvalidArgument("no camera has that id"))?,
        None => built_in[0],
    };
    let mut log = Vec::new();
    let shot = (b.shoot)(max_w, max_h, &mut log);
    for line in &log {
        crate::println!("gen: camera: {line}");
    }
    let (width, height, rgb) = shot.map_err(|e| unavailable(format!("the camera did not take a photo: {e}")))?;
    let photo = photo::album().add(width, height, rgb, b.id).map_err(|e| unavailable(format!("the photo is damaged: {e}")))?;
    crate::println!("gen: camera: {} took {}x{} as {}", b.id, width, height, photo.url());
    Ok(json!({ "photo": photo.url(), "width": width, "height": height, "camera": b.id }).to_string())
}

fn capture(args: &str) -> Result<String, Error> {
    let args: Value = serde_json::from_str(args)
        .ok()
        .filter(Value::is_object)
        .ok_or(Error::InvalidArgument("camera#capture takes an object"))?;
    let size = |key: &str, max: u32| -> Result<u32, Error> {
        match args.get(key) {
            None | Some(Value::Null) => Ok(max),
            Some(v) => v
                .as_u64()
                .filter(|n| *n >= 1)
                .map(|n| (n as u32).min(max))
                .ok_or(Error::InvalidArgument("maxWidth and maxHeight are positive integers")),
        }
    };
    let max_w = size("maxWidth", photo::MAX_WIDTH)?;
    let max_h = size("maxHeight", photo::MAX_HEIGHT)?;
    let built_in = builtins();
    if connected_link().is_none() && !built_in.is_empty() {
        return capture_builtin(&built_in, args.get("camera").and_then(Value::as_str), max_w, max_h);
    }
    let link = link().ok_or_else(|| unavailable(String::from("this device has no camera")))?;
    let mut link = link.borrow_mut();
    let hello = hello(&mut link)?;
    let cameras = cameras(&hello);
    let camera = match args.get("camera").and_then(Value::as_str) {
        Some(id) => cameras.iter().find(|c| c["id"] == id).ok_or(Error::InvalidArgument("no camera has that id"))?,
        // The back camera, else the first.
        None => cameras
            .iter()
            .find(|c| c["facing"] == "back")
            .or(cameras.first())
            .ok_or_else(|| unavailable(String::from("the frame source has no camera")))?,
    };
    let id = String::from(camera["id"].as_str().unwrap_or(""));
    let reply = link
        .request_within(
            json!({ "type": "capture", "camera": id, "maxWidth": max_w, "maxHeight": max_h }),
            Some(CAPTURE_TICKS),
        )
        .map_err(|e| unavailable(format!("the camera did not take a photo: {e}")))?;
    drop(link);
    let frame = |key: &str| reply[key].as_u64().filter(|n| *n <= u32::MAX as u64).map(|n| n as u32);
    let (Some(width), Some(height)) = (frame("width"), frame("height")) else {
        return Err(unavailable(String::from("the camera sent a frame without a size")));
    };
    if reply["format"] != "rgb888" {
        return Err(unavailable(String::from("the camera sent a frame gen cannot read")));
    }
    if width > max_w || height > max_h {
        return Err(unavailable(String::from("the camera sent a larger frame than asked for")));
    }
    let rgb = photo::decode_base64(reply["data"].as_str().unwrap_or(""))
        .map_err(|e| unavailable(format!("the camera's frame is damaged: {e}")))?;
    let photo = photo::album()
        .add(width, height, rgb, &id)
        .map_err(|e| unavailable(format!("the camera's frame is damaged: {e}")))?;
    crate::println!("gen: camera: {} took {}x{} as {}", id, width, height, photo.url());
    Ok(json!({ "photo": photo.url(), "width": width, "height": height, "camera": id }).to_string())
}

fn register(registry: &mut Registry) {
    // SAFETY: as in `link`.
    if unsafe { core::mem::replace(&mut *(&raw mut REGISTERED), true) } {
        return;
    }
    let int = |name: &'static str, description: &str| Param {
        name,
        ty: Type::Int,
        required: false,
        schema: String::new(),
        description: String::from(description),
    };
    registry.register(Function {
        id: format!("{PACKAGE}#info"),
        instructions: String::from(
            "The device's cameras and the photos gen keeps. Takes no arguments. \
             Result: {\"source\": string, \"cameras\": [{\"id\": string, \"facing\": \"back\"|\"front\"|\"external\", \
             \"name\": string}], \"photos\": [{\"photo\": string, \"width\": int, \"height\": int, \"camera\": string}]}.",
        ),
        params: vec![],
        returns: Type::Object,
        enabled: true,
        implementation: Implementation::Device(info),
        uses: 0,
        last_used: 0,
        provenance: Default::default(),
    });
    registry.register(Function {
        id: format!("{PACKAGE}#capture"),
        instructions: String::from(
            "Take a photo. gen keeps it (the newest four) and returns its URL; show it with an A2UI \
             Image component whose url is that URL. You never see the pixels. \
             Result: {\"photo\": string (a gen-photo: URL), \"width\": int, \"height\": int, \"camera\": string}.",
        ),
        params: vec![
            Param {
                name: "camera",
                ty: Type::String,
                required: false,
                schema: String::new(),
                description: String::from("a camera id from camera#info; the back camera if left out"),
            },
            int("maxWidth", "at most 640"),
            int("maxHeight", "at most 480"),
        ],
        returns: Type::Object,
        enabled: true,
        implementation: Implementation::Device(capture),
        uses: 0,
        last_used: 0,
        provenance: Default::default(),
    });
}
