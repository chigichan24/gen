# The camera

gen has a camera as two device Functions, `camera#info` and
`camera#capture`. The pixels come from a **frame source** on the other end
of a link, so the Functions, the user's permission and the way photos reach
the screen are settled now, while the source behind them can change: a test
card, an image file or a computer's camera today, a sensor driver on the
phone later.

The frame sources, and a checker for them, live in
[gen-camera](https://github.com/chigichan24/gen-camera), the first of gen's
official per-capability packages (`gen-XXX`). gen holds only the Functions,
the link and the protocol below. Grouping capabilities ("sensors") is left
to [gen-registry](https://github.com/chigichan24/gen-registry)'s index;
there is no abstract sensor layer in gen.

| Typed "写真を撮って" | After "許可する" |
| --- | --- |
| ![gen asks for the camera](images/camera-permission.png) | ![The photo on screen](images/camera-photo.png) |

## What the model sees

```
- camera#info(): The device's cameras and the photos gen keeps. ...
- camera#capture(camera?: string, maxWidth?: int (at most 640), maxHeight?: int (at most 480)):
    Take a photo. gen keeps it (the newest four) and returns its URL; show it with an
    A2UI Image component whose url is that URL. You never see the pixels.
    Result: {"photo": string (a gen-photo: URL), "width": int, "height": int, "camera": string}.
```

A capture returns `{"photo": "gen-photo:3", "width": 320, "height": 240,
"camera": "back"}`. The model shows it with the Basic Catalog's `Image`:

```json
{"id": "photo", "component": "Image", "url": "gen-photo:3", "description": "the photo"}
```

The renderer draws a `gen-photo:` URL from gen's album (`kernel/src/photo.rs`),
scaled to fit the column and the `variant`'s height. Any other URL draws as a
placeholder with its `description`: gen fetches nothing from the network.
Photos stay in RAM (the newest four, at most 640 x 480 each) and are not
saved to the Store, so after a reboot a saved screen shows the placeholder.

The model never receives pixels. That keeps a photo out of the model's
context (and out of whatever service runs the model) unless a later Function
is made to send it there on purpose.

## Permission

The camera is a sensor, so it is not treated like gen's other device
Functions, which run unless the user revoked them. Like an app's
AppFunctions, the `camera` package runs only after the user allowed it on
gen's own prompt (Allow / Only this time / Don't allow), and anyone can
revoke it (`permissions#revoke`), with effect on the very next call
(`permission::Kind::Sensor`, `permission::SENSORS`; docs/prior-art.md A9).
A Cell granted `camera#capture` gets `ERR_DENIED` until then, like the
model.

## The link and `gen-camera/1`

| Where gen runs | Link |
| --- | --- |
| QEMU | A virtio-console on a bus with exactly two ports (`virtio-serial-device,max_ports=2`); `tools/qemu.py --camera stub` or `--camera SOCKET` |
| Pixel 8 | The debug bridge's stream `localabstract:gen-camera` (`adb forward tcp:7002 localabstract:gen-camera`, then a gen-camera source connects to `tcp:127.0.0.1:7002`) |

Without a link gen has no camera Functions at all. With one, the Functions
exist from boot and fail with `ERROR_SYSTEM_ERROR` (2000) while no source is
connected.

One JSON line each way, one request at a time; every line carries the
request's `id`:

```
gen:    {"type": "hello", "protocol": "gen-camera/1"}
source: {"type": "hello", "protocol": "gen-camera/1", "source": "name",
         "cameras": [{"id": "back", "facing": "back"|"front"|"external", "name": "text"}]}
gen:    {"type": "capture", "camera": "back", "maxWidth": 320, "maxHeight": 240}
source: {"type": "frame", "camera": "back", "width": 320, "height": 240,
         "format": "rgb888", "data": "<base64 of width*height*3 bytes, row by row>"}
source: {"type": "error", "error": "text"}      (for any request it cannot answer)
```

gen says hello before every call, so a source can come and go. Deadlines:
2 s for hello, 15 s for a capture (a computer's camera can take seconds to
start). gen refuses a frame that is larger than asked, larger than 640 x 480,
not `rgb888`, not valid base64, or whose data is not exactly
`width * height * 3` bytes.

## Checks

| What | How |
| --- | --- |
| A frame is accepted only if its bytes are exactly its pixels; scaling never reads outside the photo; a fitted photo stays in its box; drawing never writes outside the framebuffer | Kani: `photo::proofs` (`check_accepts_only_whole_frames`, `source_index_in_bounds`, `fit_stays_in_box`, `blit_stays_inside`), run by `tools/kani_check.py`; host tests in `verify/` (base64, album, scaling) |
| The camera asks first; the clock does not | Kani: `the_camera_asks_first`, and `apps_run_only_with_the_users_yes` / `defaults` now cover `Kind::Sensor` |
| Denied before the user's yes, capture within the asked size, bad arguments, revocation (model and Cell), no link means no Functions | Conformance suite `camera` (`conformance/cases/camera.yaml`) against `tools/camera_stub.py` |
| A frame source speaks `gen-camera/1` correctly | gen-camera's `tools/camera_check.py` |

## Next

- A sensor driver on the Pixel 8. The camera there (Tensor G3's ISP and
  sensors) has no public driver; it replaces the frame source, not the
  Functions.
- Lean, where gen-camera's Functions are published: Cells that use the
  camera go to gen-registry like any other, with their proofs (see the
  registry's format). The camera Functions themselves are device Functions
  and are never shipped in a bundle.
- Scopes (prior-art D9): handing a Cell or an app one photo the user picked,
  not the camera.
