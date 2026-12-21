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

## Pixel 8: the phone's own cameras

The plan (chosen 2026-12-21): take the sensors' RAW frames directly and
develop them (demosaic, white balance) on the CPU in gen, the way blob-free
Linux phones and libcamera's software ISP do. Google's camera HAL and ISP
firmware stay out; the kernel side (LWIS) is GPL and public, and how each
part is wired comes from the phone's device tree (dtbo SHIBA MP,
`fragment@lwiscamera`).

| Camera | LWIS name | I2C bus, address | Register / value width | Power-up order (delays) |
| --- | --- | --- | --- | --- |
| Main (wide) | sensor-boitata | hsi2c_1 (0x10880000), 0x3d | 16 / 16 | SLG ldo1, S2MPG15 GPIO2 enable, SLG ldo8, S2MPG15 LDO12S, SLG ldo4, reset gpp2-2, MCLK gpp9-0 (CIS_CLK3) |
| Front | sensor-dokkaebi | hsi2c_2 (0x10890000), 0x10 | 16 / 16 | SLG ldo1, ldo8, LDO12S, SLG ldo3, ldo7, MCLK gpp5-0 (CIS_CLK1), reset gpp4-2 |
| Ultra wide | sensor-sandworm | hsi2c_3 (0x108A0000), 0x1a | 16 / 8 | SLG ldo1, ldo8, LDO12S, SLG ldo6, ldo4, ldo2, MCLK gpp3-0 (CIS_CLK0), reset gpp6-3 |

The camera power chip is a Dialog SLG51002 at 0x75 on hsi2c_14
(0x10980000); its buck, bypass and chip-select lines are S2MPG15 (sub
PMIC) GPIOs 3, 1 and 0. The sensor clocks are CMU_TOP's CIS_CLK0/1/3
(mux 0x26041010.., divider 0x26041810.., gate 0x26042038..).

Steps, each checked on the phone over adb (`adb shell i2c ...`,
`adb shell campower ...`; `kernel/src/zuma_i2c.rs`,
`kernel/src/zuma_camera.rs`):

1. Done: I2C works. The USB-C controller (always powered) on hsi2c_11
   answers 0x25 with its vendor and product id, `6a 0b 59 77`.
2. Done: `campower pmic` powers the SLG51002. S2MPG15 is reached through
   the same ACPM channel as the main PMIC, on bus 1 (block 1 regulators,
   block 0x0C GPIOs; GPIOn_SET is 0x08 + n, 0x60 = output high). LDO12S
   ("CAMIO", register 0x3A) at 1.85 V, then GPIOs bb, buck, cs with
   2, 2 and 10 ms waits; the chip then answers with id bytes `03 31 b1`
   (revision AB).
3. Done: `campower sensor wide|main|front` sets the SLG51002 LDOs to the
   device tree's voltages (1.2 V + 10 mV x selector on LDO1-5, 0.4 V +
   5 mV x selector on LDO6-8; enables in 0x110D), follows the sensor's
   power-up order, forces its CIS_CLK gate on (the boot leaves the mux on
   the 26 MHz oscillator, divider 1) and releases reset. All three answer:

   | Camera | Id register | Read | Sensor |
   | --- | --- | --- | --- |
   | Ultra wide, i2c3 0x1a | 0x0016 | `03 86` | Sony IMX386 |
   | Main, i2c1 0x3d | 0x0000 | `08 ef` | Samsung GN2 (S5KGN2) |
   | Front, i2c2 0x10 | 0x0000 | `30 a1` | Samsung 3J1 (S5K3J1) |

   Also on those buses: EEPROMs (i2c3 0x50, i2c2 0x51) and the main
   camera's lens or OIS parts (i2c1 0x0c, i2c3 0x0f).
4. Stream: the MIPI CSI-2 receiver (CSIS) writes RAW frames to memory.
   Prior art: omamobile's mainline Linux for the Pixel 7 Pro
   (`drivers/media/platform/samsung/gs201-csis`, CSIS + WDMA to memory
   without the ISP; `drivers/media/i2c/s5kgn1.c`, which also knows the
   S5K3J1).
5. Develop RAW to RGB in gen and hand it to `camera#capture` as a frame
   source inside gen.

## Next

- Steps 4 and 5 above on the Pixel 8. They replace the frame source, not
  the Functions.
- Lean, where gen-camera's Functions are published: Cells that use the
  camera go to gen-registry like any other, with their proofs (see the
  registry's format). The camera Functions themselves are device Functions
  and are never shipped in a bundle.
- Scopes (prior-art D9): handing a Cell or an app one photo the user picked,
  not the camera.
