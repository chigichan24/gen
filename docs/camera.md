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
4. Done for the main camera: the MIPI CSI-2 receiver (CSIS) writes RAW
   frames to memory (first frame 2026-12-21, 1024x768 RAW10 cropped, at
   half the stock link rate; then the whole 4080x3072 at a quarter). Prior art: omamobile's mainline Linux for
   the Pixel 7 Pro and 9a (`drivers/media/platform/samsung/gs201-csis`,
   CSIS + WDMA to memory without the ISP; `drivers/media/i2c/s5kgn1.c`).
   The sensor's register tables and the D-PHY/C-PHY settings come from the
   phone's camera HAL (omamobile's `tools/extract-camera-data`); they are
   Google's and stay outside this repository. With them,
   `tools/i2c_table.py` loads the sensor and `tools/csis_bringup.py` sets
   up the receive side. What was found on the way:

   - The GN2 is on CSIS link 1 (DC-PHY slave 0x1700), C-PHY, 3 trios,
     1800 Msps (`--cphy --lanes 3 --rate 1800`; 0x0114 = 0x0301). The
     DC-PHY's isolation (PMU 0x15463EBC bit 0) is released through the
     secure monitor, as the tool does.
   - The GN2 ends its C-PHY packets with LRTE delimiters. Without the
     link's EPD enable (LRTE_CONFIG 0xffff7fff, `--lrte-epd`; omamobile's
     `google,lrte-packet-delimiters`) the link sees frame starts and
     nothing else (INT_SRC1 LOST_FE, VRESOL_MISMATCH).
   - The sensor's embedded-data lines (0x0118 = 0x0104 in the HAL's mode)
     raise the link's ERR_WRONG_CONFIG: the channel takes only DT 0x2b.
     Writing 0x0118 = 0 (and PDAF 0x0720 = 0) leaves only image lines.
     Single registers such as 0x0100 (stream) are 8-bit: `i2c ... write`
     one byte, not `w16`, which also writes the next register.
   - At 1800 Msps the ISP front end overruns (link ERR_DESKEW_OVER; LoCH
     ERR_ISR 0x414, SENSOR_RESOL_MISMATCH + LATE_CONFIG + STREAM_ERROR;
     the WDMA writes part of the first line). ABL leaves its NOC clock at
     a sixth of SHARED3 (663.552 MHz / 6 = 110.6 MHz; mux 0x260410bc = 1,
     divider 0x260418b4 = 5). It is the speed of each line's burst that
     matters, not the data rate: a smaller crop, a longer frame, longer
     lines or 2 trios at 1800 Msps all still overrun. omamobile raises the
     INT DVFS domain to 533 MHz and then this clock to 331.776 MHz;
     a faster clock alone (divider 2) makes it worse. `adb shell dvfs get`
     reads the ACPM DVFS domains; at boot MIF 421, INT 356, INTCAM 111,
     CAM 111 MHz. With INT raised first (below), divider 1 works.
   - Without a voltage change: the sensor's output clock post-divider
     0x0312 = 1 with the line length doubled (0x0342 = 0x3160), and the
     link at 900 Msps, leaves no overrun (INT_SRC0 0, LoCH ERR_ISR only
     LATE_CONFIG_ERROR) and whole frames reach memory.
   - The WDMA is not coherent with the CPU's cache, and `memdump` reads
     through it: `adb shell dcinval ADDR LEN` before streaming and again
     before `memdump`, or the buffer shows what it held before. Only
     0x940000000 and up is mapped for this; gen itself has written to the
     start of it, so a buffer further in (0x940300000) is safer.
   - The HAL's mode exposes for 20 lines (0x0202 = 0x0014): the picture is
     black level (64) until the exposure goes up (0x0202 = 0x2800 here).

   - A 4080-pixel line overruns even at 900 Msps; with 0x0312 = 2, lines
     four times as long (0x0342 = 0x62c0) and the link at 450 Msps the
     whole 4080x3072 frame arrives without an error, about two a second.
   - The colour filter is GRBG: green on the diagonal of each 2x2 cell.

   - The WDMA takes one frame per enable: writing 1 to its
     WDMA_CONFIG_ENABLE again (after clearing its status) takes the next
     frame that starts. Streaming that way gives every frame, 133 ms apart
     (7.5 a second at 450 Msps), and the PHY and links stay set between
     sessions: the next one only starts the sensor again.

   - The front 3J1 is on CSIS link 6: D-PHY, four lanes on PHY slave
     0x3100 with slave 0x3600's clock lane (reset bits 5 and 6), found by
     setting every link and watching which counts frames. Its HAL mode
     1920x1368 (2x2 binned) runs at 1665 Mbps a lane stock; with the
     output clock halved (0x0312 = 2, 0x0342 doubled) and the link at
     832 Mbps it arrives without an error. Unlike the GN2's C-PHY link,
     its link takes no frame after the sensor stops and starts again
     until the PHY and link are set afresh.
   - The 3J1's tables come from the Pixel 8's HAL with omamobile's
     `tools/extract-camera-data --sensor s5k3j1`, changed for the zuma
     HAL: it is built without PAC/BTI (the model-ID function is a bare
     `mov w0, #0x30a1; ret`, the selectors forward through x1, not x16),
     its settings object is found from its virtual table rather than its
     callers, its mode records are 1256 bytes (pixel rate at 0x148), and
     one mode's record names 60 fps where the registers give 59.3. The
     init list is the one the HAL's 0x948660 returns (370 writes).

   - The ultra wide IMX386 is on CSIS link 0: D-PHY, four lanes on PHY
     slave 0x1200 (reset bit 0). Its HAL mode 2016x1508 (2x2 binned)
     arrives at its stock 1548 Mbps a lane without an error. Its colour
     filter is RGGB. Its tables come from the same extractor
     (`--sensor imx386`; on the zuma HAL its model-ID function, too, lacks
     the BTI landing pad): 139 init writes and four modes, 8-bit values.

   - Stock rates: while a camera streams at the HAL's rate, gen raises
     INT to 533 MHz through the firmware's DVFS (`zuma::Dvfs`, its
     voltage with it), checks that it reads back, and then sets the front
     end's NOC divider 0x260418b4 to 1 (331.8 MHz), as omamobile does;
     after the stream the divider goes back to 5 first, then INT to its
     earlier rate. The GN2 at 1800 Msps (the HAL's 0x0312 and 0x0342) and
     the 3J1 at 1665 Mbps then reach memory whole, with no link or WDMA
     error; the GN2 runs at 30 fps (7.5 slowed). After the clocks went
     down and up, the C-PHY link, too, takes no frame (SRC1 0x6) until it
     is set up again, so every full-speed stream sets it up. `adb shell
     camera speed slow` goes back to the slowed modes and boot clocks.
5. Done: gen develops the frame and `camera#capture` uses the main camera
   (and the front and ultra wide ones, `"camera": "front"` or `"wide"`)
   when no frame source is connected (`kernel/src/zuma_csis.rs`,
   `kernel/src/develop.rs`). The tables stay off the repository and out of
   gen's image: after each boot, `tools/camtable.py DIR` hands them over
   the debug bridge (`gn2-init.txt`, `gn2-mode.txt`, `3j1-init.txt`,
   `3j1-mode.txt`, `imx386-init.txt`, `imx386-mode.txt`,
   `zuma-dcphy.bin`), and until then a camera is not offered. `adb shell
   camera shoot front|wide` takes one with the front or ultra wide camera
   (0.15-0.25 s for the front, fixed focus; 0.5 s for the ultra wide,
   focused). `adb shell camera shoot`
   takes a photo into the album; on the first one gen powers the sensor
   and loads its lists (a few seconds), then sets the PHY and link 1,
   lets LoCH 0 write one frame to 0x941000000, and develops it: one pixel
   per 2x2 cell, sampled to 640x480 at most, black level 64 off, the
   lens's shading undone, white balance, a colour matrix, the brightest
   0.5% clipped, gamma 1/2.

   Colour (`develop::Look`): the frames are about a quarter as bright at
   the corners as in the middle (all three cameras, a ceiling), so a
   radial gain 1 + 1.2 r^2 + 0.3 r^4 (r = 1 at a corner) undoes the
   lens's part. White balance uses only cells that neither clipped
   (RAW10 1000) nor are within 16 counts of black, judged before that
   gain: the mean of the grey-world gains and of those that make the
   brightest 2% grey. A frame with under 1% such cells keeps its colours
   (balancing noise turned a dark frame green). Then a moderate, generic
   colour matrix (rows sum to 1, no calibration). `camera look plain`
   develops without these, to compare.

   Focus: the main lens is an AK7375-type VCM driver at 0x0c on the
   sensor's bus (stock "act-cornerfolk"), the ultra wide's the same type
   at 0x0f on its bus ("act-cornerfolk-sandworm"), both powered with the
   sensor; they read back one register a read. Register 0x02 = 0
   wakes it (it powers up asleep, 0x20) and 0x00-0x01 take a 12-bit
   position from bit 4; gen moves it 256 at a time, a millisecond apart.
   `camera shoot` focuses by contrast: it streams, moves the lens in steps
   of 256 and then 64 around the sharpest, scoring each frame by the
   squared green differences between neighbouring cells over the middle
   half (`develop::sharpness`), and takes the photo one settled frame
   later. About 0.85 s a photo at full speed, 3.8 s slowed (`camera focus
   N [main|wide]` fixes a position; `camera focus auto` goes back). The
   main's peak is narrow: close up, about 300 of the 4096 positions wide,
   so coarser steps miss it; the ultra wide's is broad (a ceiling: 1536).
   `camera sweep STEP [main|wide]` prints the curve, `camera burst N`
   frames in a row.

## Next

- The Pixel 8's colour: a calibrated matrix and shading per camera (the
  HAL's tuning), auto exposure and gain (each camera's exposure is fixed).
- Lean, where gen-camera's Functions are published: Cells that use the
  camera go to gen-registry like any other, with their proofs (see the
  registry's format). The camera Functions themselves are device Functions
  and are never shipped in a bundle.
- Scopes (prior-art D9): handing a Cell or an app one photo the user picked,
  not the camera.
