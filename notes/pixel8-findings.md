# Pixel 8 (zuma / shiba): register-level findings for touch and buttons

Research for gen's Goodix Berlin-D touchscreen (spi@111D0000) and gpio-keys drivers.

Sources, cloned shallow (`--depth 1`) under `~/gen-pixel8/src/` from android.googlesource.com:

| dir | repo | branch |
|---|---|---|
| `soc-gs` | kernel/google-modules/soc/gs | android-gs-shusky-6.1-android15-qpr2 |
| `goodix_touch` | kernel/google-modules/touch/goodix_touch | android-gs-shusky-6.1-android15-qpr2 |
| `touch-common` | kernel/google-modules/touch/common | android-gs-shusky-6.1-android15-qpr2 |

(`kernel/google-modules/touch/goodix` does not exist; the Goodix driver lives in `touch/goodix_touch`.)
`file:line` references are into those trees, or into `vkb.dts` / `dtbo_18.dts` in this directory.
Verbatim copies of the key files are in `src/` (see `src/README.txt`).
Facts are marked as read from source, read from the DT, or inferred; check the inferred ones on hardware.

## Quick reference

**Keys** (all on ALIVE pinctrl 0x154D0000, function 0xf = EINT, active-low; exynos7 wakeup EINT chip,
so EINT CON/MASK/PEND = base + 0x700/0x900/0xA00 + bank eint_offset; one GIC SPI per pin):

| key | pin | CON / DAT / PUD | EINT CON / MASK / PEND | GIC SPI | pull |
|---|---|---|---|---|---|
| power | gpa4-0 | 0x154D0080 / 0x154D0084 / 0x154D0088 | 0x154D0710 / 0x154D0910 / 0x154D0A10 | 0x1c | internal up (pud 3) |
| vol-down | gpa4-1 | same bank | same bank | 0x1d | none |
| vol-up | gpa6-2 | 0x154D00A0 / 0x154D00A4 / 0x154D00A8 | 0x154D0714 / 0x154D0914 / 0x154D0A14 | 0x20 | none |

Pin field widths (bank_type_7, alive): CON 4 bits/pin, DAT 1, PUD 4, DRV 4. EINT CON 4 bits/pin
(0 low, 1 high, 2 falling, 3 rising, 4 both); MASK 1 = masked; PEND write-1-to-clear.
The power key is a SoC GPIO, not an S2MPG14 pwrkey interrupt.

**Touch pins**: IRQ gpn0-0 (pinctrl 0x15060000, a *wakeup* bank: CON 0x15060000, DAT +4, PUD +8,
EINT CON/MASK/PEND 0x15060700/0x15060900/0x15060A00, GIC SPI 0, falling edge = 2).
RESET gpp21-2 (pinctrl 0x10C40000, bank_type_6: CON 0x10C40040, DAT 0x10C40044, PUD 0x10C40048).

**Bring-up order for touch** (each step detailed below):
1. pd_hsi0: read PMU 0x15462A84 bit0; it is very likely already on (fastboot uses USB in HSI0).
   If off: set bit0 of 0x15462A80 (kernel writes via SMC 0x82000504), poll 0x15462A84 bit0.
2. CMU_HSI0 (0x11000000): USI2 mux 0x1100101C bit0 = 0 (400 MHz), div 0x1100181C [3:0] = 9 → 40 MHz ipclk
   (controller divides by 4 → 10 MHz SCLK). Gates at 0x11002120 / 0x110020FC / 0x11002100 (enable bit 21).
3. USI mode: sysreg 0x1102101C [2:0] = 0x2 (SPI). Then USI_CON (0x111D00C4) = 0 to release reset.
4. SPI (0x111D0000, spi-s3c64xx): 64-byte FIFO, mode 0, 8-bit, manual CS (CS_REG bit0: 0 = asserted).
5. PMIC via ACPM IPC channel 2 (mailbox 0x15110000, SRAM 0x15700000, framework at 0x1570A000):
   LDO25M (reg 0x43) = 0xAC (1.8 V + enable), wait 3 ms, LDO4M (reg 0x2E) = 0xBC (3.3 V + enable), wait 15 ms.
6. Reset gpp21-2 high, wait 4 ms; optional dev-confirm at 0x10000; wait 100 ms.
7. Read IC info at 0x10070 to get `touch_data_addr`; on each falling edge of gpn0-0, read the event
   (`F1 addr[4] FF FF FF` + data, payload at rx[8]), then write 0x00 to `touch_data_addr` to ack.
   The IC runs from its own flash; no firmware or config download is needed.

## 1. Buttons in the device tree

Source: `vkb.dts` (base) and `dtbo_18.dts` (SHIBA MP overlay).

The base tree has an empty `gpio_keys` node (`vkb.dts:13680`, `compatible = "gpio-keys"`).
The overlay fills it in at `dtbo_18.dts:1374-1403` (fragment@6) and sets the pins at
`dtbo_18.dts:1346-1371` (fragment@5, which targets `pinctrl_0` = `pinctrl@154D0000`; see the
`__fixups__` line `dtbo_18.dts:5454`).

| key | linux,code | pin | controller | pin-function | pin-pud | GIC SPI (from bank node) |
|---|---|---|---|---|---|---|
| KEY_VOLUMEDOWN | 0x72 | gpa4-1 | pinctrl@154D0000 (ALIVE) | 0xf (EINT) | 0 (none) | 0x1d |
| KEY_VOLUMEUP | 0x73 | gpa6-2 | pinctrl@154D0000 (ALIVE) | 0xf (EINT) | 0 (none) | 0x20 |
| KEY_POWER | 0x74 | gpa4-0 | pinctrl@154D0000 (ALIVE) | 0xf (EINT) | 3 (pull-up) | 0x1c |

- `gpios = <&gpa4>, <0x01 0x0f>` etc. (`dtbo_18.dts:1385,1392,1399`). The flags cell 0x0f has bit 0
  (`GPIO_ACTIVE_LOW`) set, so **all three keys are active-low** (pressed = 0). All three are
  `wakeup-source`.
- The volume keys have no internal pull (`pin-pud = 0`): the board must pull them up externally.
  The power key uses the SoC's internal pull-up (`pin-pud = 3`).
- **The power key is a plain SoC GPIO (gpa4-0) handled by gpio-keys, not an S2MPG14 "pwrkey"
  interrupt.** No `pwrkey`/`onkey` node exists in `vkb.dts` or `dtbo_18.dts`. (The PMIC still sees
  the key for long-press hard reset, but Linux reads it through gpa4-0.)
- The ALIVE banks are wakeup-EINT banks with one GIC interrupt per pin:
  `gpa4` has `interrupts = <0 0x1c 4 0>, <0 0x1d 4 0>` (`vkb.dts:7842-7850`) → gpa4-0 = SPI 0x1c
  (INTID 60), gpa4-1 = SPI 0x1d (INTID 61).
  `gpa6` has SPI 0x1e..0x23 (`vkb.dts:7852-7859`) → gpa6-2 = SPI 0x20 (INTID 64).
  The DT lists them as level-high (flag 4) at the GIC; the edge is chosen in the pinctrl EINT_CON.
- Controller addresses: `pinctrl_0: pinctrl@154D0000` (`vkb.dts:7796`, reg 0x154d0000 size 0x1000,
  "google,zuma-pinctrl").

Touch pins, for reference (`dtbo_18.dts:4698-4725`): `ts-irq` = gpn0-0 on pinctrl@15060000
(`vkb.dts:7685`, gpn0 has GIC SPI 0x00, `vkb.dts:7691-7697`), pud 0; `ts-reset` = gpp21-2 on
pinctrl@10C40000 (`vkb.dts:7166`), pud 0, con-pdn 3 (keep state in power-down).

Other DT facts used below:
- `spi_20: spi@111D0000` (`vkb.dts:9271-9287`): fifosize 0x40, swap-mode, clocks
  `<&clock 0x238>` ipclk_spi, `<&clock 0x233>` gate_spi_clk, GIC SPI 0x198, usi-phandle =
  `sysreg_hsi0@11020000` (`vkb.dts:10403-10408`), usi-offset 0x101c, power-domains = pd_hsi0.
  Overlay (`dtbo_18.dts:4727-4795`): touchscreen@0, 10 MHz, `spi-chip-select-mode = 0`,
  `spi-feedback-delay = 0`; fragment@98 turns on `dma-mode` (pdma1 0x12/0x13), swap-mode = 1.
- `clock: clock-controller@26040000` "samsung,zuma-clock", acpm-ipc-channel 0 (`vkb.dts:13512-13518`).
- `pd_hsi0: pd-hsi0@15462A80` (`vkb.dts:10866-10877`): cal_id 0xb1380018, need_smc 0x11010204,
  cmu_id 0x11000000.
- `acpm_ipc` (`vkb.dts:13726-13740`): reg 0x15110000/0x1000, 0x15700000/0x58000, 0x1542048c/0x14,
  initdata-base 0xa000. `s2mpg14mfd@0` (`dtbo_18.dts:31-37`): reg 0x1f, acpm-ipc-channel 2,
  acpm-speedy-channel 0.

## 2. pinctrl, CMU and pd_hsi0



All paths are relative to `~/gen-pixel8/src/soc-gs` unless they start with `DT:`. `DT:` paths are relative to `~/src/github.com/chigichan24/gen/kernel/target/pixel8-dt`.
Labels used below:
- **[src]**: read directly from source.
- **[DT]**: read directly from the decompiled DT.
- **[inf]**: my inference.

---

### a. pinctrl

### a.1 Bank macros and bank types (`drivers/pinctrl/gs/pinctrl-gs.c`)

**Macros [src]**
- `EXYNOS9_PIN_BANK_EINTN/EINTG/EINTW` are defined at lines 23–52.
- `EINTG(types, pins, reg, id, offs, fltcon_offs)` sets `eint_type = EINT_TYPE_GPIO`.
- `EINTW(types, pins, reg, id, offs, fltcon_offs, eint_n)` sets `eint_type = EINT_TYPE_WKUP` and `eint_num = eint_n`.

**Bank types [src]**

| type | used for | fld_width {CON,DAT,PUD,DRV,CONPDN,PUDPDN} | reg_offset |
|---|---|---|---|
| `bank_type_6` (l.59–62) | non-alive banks | {4,1,4,4,2,4} | {0x00,0x04,0x08,0x0c,0x10,0x14} |
| `bank_type_7` (l.67–70) | alive banks | {4,1,4,4} (no PDN registers) | {0x00,0x04,0x08,0x0c} |

**Per-pin field positions [src]**
- Each pin `n` has a field at `n*fld_width` in each register:
  - CON: bits `[4n+3:4n]`
  - DAT: bit `n`
  - PUD: bits `[4n+3:4n]`
  - DRV: bits `[4n+3:4n]`
  - CONPDN: bits `[2n+1:2n]`
- CON values: `PIN_CON_FUNC_INPUT 0x0` and `PIN_CON_FUNC_OUTPUT 0x1` (`pinctrl-samsung.h:61-62`), and `EXYNOS_PIN_CON_FUNC_EINT 0xf` (`pinctrl-exynos.h:20`).
- When an IRQ is requested, `exynos_irq_request_resources` (`pinctrl-exynos.c:172`) writes 0xf into the pin's CON field. Releasing it writes back INPUT.
- DRV values in `include/dt-bindings/pinctrl/zuma.h:12-17`: `ZUMA_PIN_DRV_X1..X6 = 0..5` [src].
- PUD encoding is not defined in the driver; the value comes straight from DT. The usual Exynos convention is 0=none, 1=pull-down, 3=pull-up [inf].

**Register bases [src]**
- `pinctrl-samsung.c:1169-1170`: `bank->eint_base = virt_base[0]` and `bank->pctl_base = virt_base[pctl_res_idx]`. pctl_res_idx is 0 here.
- So both the pin registers and the EINT registers are relative to the controller's own `reg` base. There is no separate wake-up block.

### a.2 Bank tables

**GPIO_ALIVE = 0x154D0000** — `zuma_pin_alive[]`, `pinctrl-gs.c:217-228`. All banks are EINTW with bank_type_7.

| bank | pins | pctl off | eint_offset | fltcon_offset | eint_num |
|---|---|---|---|---|---|
| gpa0 | 4 | 0x0 | 0x00 | 0x00 | 0 |
| gpa1 | 6 | 0x20 | 0x04 | 0x04 | 4 |
| gpa2 | 4 | 0x40 | 0x08 | 0x0c | 10 |
| gpa3 | 4 | 0x60 | 0x0c | 0x10 | 14 |
| **gpa4** | 2 | 0x80 | 0x10 | 0x14 | 18 |
| **gpa6** | 6 | 0xa0 | 0x14 | 0x18 | 20 |
| gpa7 | 8 | 0xc0 | 0x18 | 0x20 | 26 |
| gpa8 | 4 | 0xe0 | 0x1c | 0x28 | 34 |
| gpa9 | 7 | 0x100 | 0x20 | 0x2c | 38 |
| gpa10 | 5 | 0x120 | 0x24 | 0x34 | 45 |

gpa5 is not on this controller: it is on GPIO_FAR_ALIVE 0x154E0000 (l.245-247).

**GPIO_CUSTOM_ALIVE = 0x15060000** — `zuma_pin_custom[]`, `pinctrl-gs.c:231-242`. All banks are EINTW with bank_type_7, one pin each.

| bank | pins | pctl off | eint_offset | fltcon_offset | eint_num |
|---|---|---|---|---|---|
| **gpn0** | 1 | 0x0 | 0x00 | 0x00 | 0xC0 |
| gpn1 | 1 | 0x20 | 0x04 | 0x04 | 0xC1 |
| gpn2 | 1 | 0x40 | 0x08 | 0x08 | 0xC2 |
| gpn3 | 1 | 0x60 | 0x0c | 0x0c | 0xC3 |
| gpn4 | 1 | 0x80 | 0x10 | 0x10 | 0xC4 |
| gpn5 | 1 | 0xa0 | 0x14 | 0x14 | 0xC5 |
| gpn6 | 1 | 0xc0 | 0x18 | 0x18 | 0xC6 |
| gpn7 | 1 | 0xe0 | 0x1c | 0x1c | 0xC7 |
| gpn8 | 1 | 0x100 | 0x20 | 0x20 | 0xC8 |
| gpn9 | 1 | 0x120 | 0x24 | 0x24 | 0xC9 |

> **Correction to the brief:** gpn0 is a **wake-up (EINTW) bank**, not a GPIO-interrupt bank. It uses bank_type_7, so it has no CONPDN or PUDPDN registers. Its eint_num 0xC0 is beyond the 96-bit wake bitmap, so `set_wake` just prints a message and does nothing (`pinctrl-exynos.c:428-433`).

**GPIO_PERIC1 = 0x10C40000** — `zuma_pin_peric1[]`, `pinctrl-gs.c:315-322`. All banks are EINTG with bank_type_6. The rows are listed in table order; note that gpp24 sits before gpp22.

| bank | pins | pctl off | eint_offset | fltcon_offset |
|---|---|---|---|---|
| gpp19 | 8 | 0x0 | 0x00 | 0x00 |
| gpp20 | 4 | 0x20 | 0x04 | 0x08 |
| **gpp21** | 8 | 0x40 | 0x08 | 0x0c |
| gpp24 | 4 | 0x60 | 0x0c | 0x14 |
| gpp22 | 4 | 0x80 | 0x10 | 0x18 |
| gpp23 | 4 | 0xa0 | 0x14 | 0x1c |

**Controller hooks** (`zuma_pin_ctrl[]`, l.325-413) [src]:
- ALIVE and CUSTOM_ALIVE use `.eint_gpio_init = exynos_eint_gpio_init` and `.eint_wkup_init = exynos_eint_wkup_init`.
- PERIC1 uses only `.eint_gpio_init`.

### a.3 EINT register offsets (`drivers/pinctrl/gs/pinctrl-exynos.h:23-33`) [src]

```
EXYNOS_GPIO_ECON_OFFSET   0x700   EXYNOS_GPIO_EFLTCON_OFFSET 0x800
EXYNOS_GPIO_EMASK_OFFSET  0x900   EXYNOS_GPIO_EPEND_OFFSET   0xA00
EXYNOS7_WKUP_ECON_OFFSET  0x700   EXYNOS7_WKUP_EMASK_OFFSET  0x900
EXYNOS7_WKUP_EPEND_OFFSET 0xA00   EXYNOS_SVC_OFFSET          0xB08
(legacy EXYNOS_WKUP_* 0xE00/0xF00/0xF40 are NOT used here)
```

**Which irq_chip each bank type uses [src]**
- The DT `wakeup-interrupt-controller` child of both 0x154D0000 and 0x15060000 has `compatible = "samsung,exynos7-wakeup-eint"` (DT: vkb.dts ~7756 and ~7946).
- So wake-up banks use `exynos7_wkup_irq_chip` (`pinctrl-exynos.c:536-552`): con=0x700, mask=0x900, pend=0xA00.
- GPIO banks use `exynos_gpio_irq_chip` (l.234-249), which has the same 0x700/0x900/0xA00 offsets.
- **Both bank types therefore use the same register layout.** Each register address is `ctrl_base + {0x700|0x900|0xA00} + bank->eint_offset`.
- FLTCON is always at `ctrl_base + 0x800 + bank->fltcon_offset`. This is the GPIO offset even for wake-up banks (`exynos_eint_flt_config`, l.300-341).

**Register semantics [src]**
- **CON** (`exynos_irq_set_type`, l.129-170): 4 bits per pin, at shift `4*hwirq`.
  - `EXYNOS_EINT_LEVEL_LOW 0`
  - `LEVEL_HIGH 1`
  - `EDGE_FALLING 2`
  - `EDGE_RISING 3`
  - `EDGE_BOTH 4` (`pinctrl-exynos.h:43-47`)
- **MASK**: bit `hwirq`; 1 = masked (l.53-63, 96-127).
- **PEND**: write `1<<hwirq` to clear it (ack, l.86-94).
- **FLTCON**: 8 bits per pin.
  - bit7 = `FLTCON_EN`, bit6 = `FLTCON_SEL`, bits[5:0] = width (`pinctrl-exynos.h:50-54`).
  - Banks with more than 4 pins: pins 0-3 are in FLTCON0 and pins 4-7 in FLTCON0+4.
  - Wake-up banks are set to `EN|SEL` = 0xC0 per pin (`exynos_eint_wkup_init`, l.643-645).
  - GPIO banks are set to `EN` only = 0x80 (l.392-395).

**How interrupts are delivered [src/DT]**
- **Wake-up banks:** every pin has its **own GIC SPI**, taken from the bank node's `interrupts` property (`exynos_eint_wkup_init`, l.666-690). There is no demux register.
  - gpa4: SPI 0x1c, 0x1d
  - gpa6: SPI 0x1e..0x23
  - gpn0: SPI 0x00
  - All are flag 4 (level-high), in GIC-v3 four-cell format [DT].
- **GPIO banks** (PERIC1): one combined IRQ, SPI 0x289 [DT]. The handler `exynos_eint_gpio_irq` (l.271-292) reads `SVC = base+0xB08` and decodes:
  - `group = (svc>>3)&0x1f`
  - `pin = svc&7`
  - bank = `pin_banks[group-1]`
  - group 0 means no pending interrupt.

### a.4 Computed absolute addresses [src offsets + arithmetic]

| pin regs | CON | DAT | PUD | DRV | CONPDN/PUDPDN |
|---|---|---|---|---|---|
| gpa4 (0x154D0000+0x80) | 0x154D0080 | 0x154D0084 | 0x154D0088 | 0x154D008C | none |
| gpa6 (+0xa0) | 0x154D00A0 | 0x154D00A4 | 0x154D00A8 | 0x154D00AC | none |
| gpn0 (0x15060000+0x0) | 0x15060000 | 0x15060004 | 0x15060008 | 0x1506000C | none |
| gpp21 (0x10C40000+0x40) | 0x10C40040 | 0x10C40044 | 0x10C40048 | 0x10C4004C | 0x10C40050 / 0x10C40054 |

| EINT | CON | FLTCON | MASK | PEND |
|---|---|---|---|---|
| gpa4 (eint 0x10, flt 0x14) | 0x154D0710 | 0x154D0814 | 0x154D0910 | 0x154D0A10 |
| gpa6 (eint 0x14, flt 0x18) | 0x154D0714 | 0x154D0818 (pins 0-3), 0x154D081C (pins 4-5) | 0x154D0914 | 0x154D0A14 |
| gpn0 (eint 0x00, flt 0x00) | 0x15060700 | 0x15060800 | 0x15060900 | 0x15060A00 |
| gpp21 (eint 0x08, flt 0x0c) | 0x10C40708 | 0x10C4080C / 0x10C40810 | 0x10C40908 | 0x10C40A08 (SVC 0x10C40B08) |

**Key-pin details**
- power = gpa4-0: CON bits [3:0]; EINT CON bits [3:0]; MASK/PEND bit 0.
- voldown = gpa4-1: CON bits [7:4]; bit 1.
- volup = gpa6-2: CON bits [11:8]; EINT CON bits [11:8]; MASK/PEND bit 2.
- **GIC numbers for the keys [DT]:**
  - gpa4-0 is SPI 0x1c (28), INTID 60.
  - gpa4-1 is SPI 0x1d (29), INTID 61.
  - gpa6-2 is the 3rd entry of gpa6's list, SPI 0x20 (32), INTID 64.
  - gpn0-0 is SPI 0, INTID 32.
- Polarity is not set by the pinctrl driver. If the keys are active-low, use falling edge (2) or both edges (4) [inf].

---

### b. CMU for spi@111D0000

### b.1 Clock ID mapping [src]

**`include/dt-bindings/clock/zuma.h`**
- `CLK_HSI0_BASE (550)` (l.91).
- 0x238 = 568 = 550+18 = **`VDOUT_CLK_HSI0_USI2_USI`** (l.110) → `ipclk_spi`.
- 0x233 = 563 = 550+13 = **`GATE_HSI0_USI2_USI`** (l.105) → `gate_spi_clk`.
- So spi_20 is **USI2 in the HSI0 block**.

**`drivers/clk/gs/clk-zuma.c`**
- `HWACG_VCLK(GATE_HSI0_USI2_USI, USI2_HSI0_QCH, "GATE_HSI0_USI2_USI", NULL, 0, VCLK_GATE, NULL)` (l.390-396, in `zuma_hsi0_hwacg_vclks`).
- `VCLK(VDOUT_CLK_HSI0_USI2_USI, VCLK_DIV_CLK_HSI0_USI2, ..., 0, 0, NULL)` (l.1082-1087, in `zuma_hsi0_vclks`).

**cal-if zuma**
- `cmucal-qch.c:598`: `CLK_QCH(USI2_HSI0_QCH, QCH_CON_USI2_HSI0_QCH_ENABLE, _CLOCK_REQ, _IGNORE_FORCE_PM_EN)`.
- `cmucal-vclk.c:260-263`: `cmucal_vclk_div_clk_hsi0_usi2[] = { DIV_CLK_HSI0_USI2, MUX_CLK_HSI0_USI2 }`.
- `cmucal-vclk.c:5584`: `CMUCAL_VCLK(VCLK_DIV_CLK_HSI0_USI2, cmucal_vclk_div_clk_hsi0_usix_lut, ...)`.

**Clock tree [src: cmucal-node.c]**

```
CMU_TOP: MUX_CLKCMU_HSI0_PERI (l.1421; parents l.791-796: 0 PLL_SHARED0_D4, 1 PLL_SHARED2_D2, 2 PLL_SHARED3_D2, 3 PLL_SPARE_D1)
  -> GATE_CLKCMU_HSI0_PERI (l.2059) -> DIV CLKCMU_HSI0_PERI (l.1638)
CMU_HSI0: MUX_CLKCMU_HSI0_PERI_USER (l.1502; parents l.1137-1140: 0 OSCCLK_HSI0, 1 CLKCMU_HSI0_PERI)
  -> MUX_CLK_HSI0_USI2 (l.1447; parents l.923-926: 0 MUX_CLKCMU_HSI0_PERI_USER, 1 OSCCLK_HSI0)
  -> GATE_CLK_HSI0_USI2 (l.2734) -> DIV_CLK_HSI0_USI2 (l.1688)
  -> CLK_BLK_HSI0_UID_USI2_HSI0_IPCLKPORT_IPCLK (l.2740)              [ipclk]
     CLK_BLK_HSI0_UID_RSTNSYNC_CLK_HSI0_USI2_IPCLKPORT_CLK (l.2744)
  CLK_BLK_HSI0_UID_USI2_HSI0_IPCLKPORT_PCLK (l.2741) parent MUX_CLK_HSI0_NOC   [APB pclk]
```

### b.2 Registers [src: cmucal-sfr.c]

**Block bases**
- `SFR_BLOCK(CMU_TOP, 0x26040000, 0x8000)` (l.11).
- `SFR_BLOCK(CMU_HSI0, 0x11000000, 0x8000)` (l.17). This is confirmed as CMU_HSI0 = 0x11000000.

| register (sfr.c line) | block | offset | absolute | fields (SFR_ACCESS line) |
|---|---|---|---|---|
| CLK_CON_MUX_MUX_CLKCMU_HSI0_PERI (186) | TOP | 0x1098 | 0x26041098 | SELECT [1:0], BUSY 16, AUTO_CG 28 (4579-4581) |
| CLK_CON_DIV_CLKCMU_HSI0_PERI (481) | TOP | 0x1890 | 0x26041890 | DIVRATIO [3:0], BUSY 16, AUTO_CG 28 (5209-5211) |
| CLK_CON_GAT_GATE_CLKCMU_HSI0_PERI (898) | TOP | 0x20c0 | 0x260420C0 | CG_VAL 21, MANUAL 20, AUTO_CG 28 (6450-6452) |
| PLL_CON0_MUX_CLKCMU_HSI0_PERI_USER (300) | HSI0 | 0x680 | 0x11000680 | MUX_SEL bit4, BUSY 16 (4816-4817) |
| PLL_CON1_MUX_CLKCMU_HSI0_PERI_USER (301) | HSI0 | 0x684 | 0x11000684 | AUTO_CG 28 (4818) |
| CLK_CON_MUX_MUX_CLK_HSI0_USI2 (212) | HSI0 | 0x101c | 0x1100101C | SELECT bit0 (width 1), BUSY 16, AUTO_CG 28 (4657-4659) |
| CLK_CON_DIV_DIV_CLK_HSI0_USI2 (531) | HSI0 | 0x181c | 0x1100181C | DIVRATIO [3:0], BUSY 16, AUTO_CG 28 (5359-5361) |
| CLK_CON_GAT_GATE_CLK_HSI0_USI2 (1573) | HSI0 | 0x2120 | 0x11002120 | CG_VAL 21, MANUAL 20, AUTO_CG 28 (8475-8477) |
| CLK_CON_GAT_CLK_BLK_HSI0_UID_USI2_HSI0_IPCLKPORT_IPCLK (1579) | HSI0 | 0x20fc | 0x110020FC | CG_VAL 21, MANUAL 20, AUTO_CG 28 (8493-8495) |
| CLK_CON_GAT_CLK_BLK_HSI0_UID_USI2_HSI0_IPCLKPORT_PCLK (1580) | HSI0 | 0x2100 | 0x11002100 | same (8496-8498) |
| CLK_CON_GAT_CLK_BLK_HSI0_UID_RSTNSYNC_CLK_HSI0_USI2_IPCLKPORT_CLK (1583) | HSI0 | 0x20bc | 0x110020BC | same (8505-8507) |
| QCH_CON_USI2_HSI0_QCH (3421) | HSI0 | 0x30cc | 0x110030CC | ENABLE bit0, CLOCK_REQ bit1, IGNORE_FORCE_PM_EN bit2 (14011-14013) |
| HSI0_CMU_HSI0_CONTROLLER_OPTION (4188) | HSI0 | 0x800 | 0x11000800 | ENABLE_POWER_MANAGEMENT 29, ENABLE_AUTOMATIC_CLKGATING 28 (16292-16293) |

**Field semantics [src: ra.c]**
- A divider is written as `reg = clear(field) | params<<shift` (`ra_set_div_mux`, `drivers/soc/google/cal-if/ra.c:190-213`). The code then polls the BUSY bit until it reads 0, for up to 100 µs.
- Output rate = parent / (DIVRATIO+1). This is the standard CMU convention and is consistent with the LUT below [inf].
- To force a gate on with no automatic gating: set MANUAL(20)=1 and CG_VAL(21)=1 [inf, from field names and the usual Exynos CMU convention].

**Frequencies [src]**
- `cmucal-node.c:4000-4005`:
  - PLL_SHARED0_D4 = 534000000
  - PLL_SHARED2_D2 = 400000000
  - PLL_SHARED3_D2 = 333000000
- `cmucal-node.c:4037`: `FIXEDRATE(OSCCLK_HSI0, 26000000, ...)`.
  - **This disagrees with** DT `ext_24_5m` = 0x1770000 = 24.576 MHz (DT: vkb.dts:13520-13523).
  - The LUT labels the OSC path "24mhz".
  - Treat the oscillator as 24.576 MHz [inf]; do not rely on the 26 MHz figure in the CAL table.
- `cmucal-vclk.c:5289-5292`: the `CLKCMU_HSI0_PERI` LUT is {533250 "uud", 400000 "nm"}. Both entries have DIVRATIO 0 (`cmucal-vclklut.c:312-317`).
  - So CMU_TOP's DIV is ÷1, and the 400 MHz "nm" level requires MUX_CLKCMU_HSI0_PERI = 1 (PLL_SHARED2_D2) [inf].
  - That mux is not in the vclk list, so the kernel never sets it; the bootloader does [inf].
- `cmucal-vclk.c:5293-5304` with `cmucal-vclklut.c:282-311`: the USI rate LUT. Params are in vclk-list order {DIV_CLK_HSI0_USI2 divratio, MUX_CLK_HSI0_USI2 select}:

  | rate (kHz) | params |
  |---|---|
  | 400000 | {0,0} |
  | 200000 | {1,0} |
  | 100000 | {3,0} |
  | 80000 | {4,0} |
  | 50000 | {7,0} |
  | 40000 | {9,0} |
  | 24000 | {0,1} |
  | 12000 | {1,1} |
  | 8000 | {2,1} |
  | 4000 | {5,1} |

  - So the USI mux = 0 path is 400 MHz (HSI0_PERI_USER with MUX_SEL=1) and the mux = 1 path is OSC.
- Default/reset values of these registers are **not visible** in the source.
- The PMU save/restore list for pd_hsi0 does save and restore 0x101c, 0x181c, 0x30cc and 0x680 across power cycles (`flexpmu_cal_local_zuma.h:2318, 2328, 2340, 2382`). So whatever the bootloader programmed persists [inf].

### b.3 How the kernel drives these clocks [src]

- `ipclk_spi` (VDOUT_CLK_HSI0_USI2_USI) has vclk_flags 0, so it uses `samsung_vclk_ops` (`drivers/clk/gs/composite.c:1614-1626`, ops at ~l.1568-1575).
- Call chain: `cal_vclk_set_rate` → `cal_clk_setrate` (`cal-if/cal-if.c:169-176`) → `vclk_set_rate` → `__vclk_set_rate` (`cal-if/vclk.c:134-182`).
- It looks up the LUT by `rate/1000` and calls `transition()` (l.101-114). That function does **direct SFR writes** via `ra_set_clk_by_type`: DIV if raising the rate, then MUX, then DIV if lowering it.
- **No ACPM/DVFS is involved.** ACPM is used only for `VCLK_DFS` or `IS_ACPM_VCLK` ids, and this clock is neither.
- `gate_spi_clk` (GATE_HSI0_USI2_USI) is `VCLK_GATE` without `VCLK_QCH_EN/DIS`:
  - `cal_vclk_enable`/`disable` return immediately (`composite.c:1247-1248, 1282-1283`), so the gate is a no-op.
  - `cal_vclk_qch_init` does nothing either (l.1494-1504).
  - Gating is left to hardware (HWACG via QCH_CON 0x110030CC).

**USI mode (not asked, but required for SPI)**
- Write `USI_SPI_SW_CONF = BIT(1)` (mask 0x7) to `sysreg_hsi0 (0x11020000) + samsung,usi-offset 0x101c` = **0x1102101C**.
  - Sources: DT vkb.dts:9282-9283, 10403-10406; `drivers/spi/spi-s3c64xx.c:151-152, 1593-1594`.
- Then clear `USI_RESET` by writing 0 to `spi_base + USI_CON (0xC4)` (`spi-s3c64xx.c:141, 1439`).
- spi_20's GIC interrupt is SPI 0x198 [DT].

---

### c. pd_hsi0

**PD identity [src]**
- `cal_id 0xb1380018`: the magic is 0xB138 and the index is 0x18 = 24 = `PD_HSI0` (`flexpmu_cal_local_zuma.h:2530-2557`).
- PD entry: `PMUCAL_PD_DESC(PD_HSI0, "blkpwr_hsi0", hsi0_on, hsi0_save, hsi0_off, hsi0_status)` (l.2587).
- `include/soc/google/exynos-pd.h:33`: `HSI0_CAL_PDID 0xB1380018` for zuma.

**PMU base [src]**
- `PMU_ALIVE_BASE_ADDR 0x15460000` (`cal-if/pmucal_rae.c:5-7`).
- The DT `reg` 0x15462a80 is exactly HSI0_CONFIGURATION.

**Sequences [src: `flexpmu_cal_local_zuma.h`]**

```
hsi0_on (l.2296-2299):
  WRITE "HSI0_CONFIGURATION" 0x15460000+0x2a80 mask 0x1 value 0x1
  WAIT  "HSI0_STATUS"        0x15460000+0x2a84 mask 0x1 value 0x1
hsi0_status (l.2431-2433): READ 0x15462a84 & 0x1  (on == 1)
hsi0_off (l.2435-2439):
  WRITE "HSI0_CMU_HSI0_CONTROLLER_OPTION" 0x11000000+0x800 mask 1<<24 value 0
  WRITE HSI0_CONFIGURATION bit0 = 0 ; WAIT HSI0_STATUS bit0 == 0
hsi0_save (l.2301-2429): PLL_USB regs, HSI0 DIV/MUX regs (incl. USI2 0x181c/0x101c),
  PLL_CON0_*_USER muxes (incl. PERI_USER 0x680), QCH_CON 0x3000-0x30d4,
  CONTROLLER_OPTION 0x800, sysreg_hsi0 0x11020104 (BUS_COMPONENT_DRCG_EN) and 0x11020108 (MEMCLK).
  Most entries are conditional on HSI0_STATUS bit0 == 1.
```

**Write mechanics [src]**
- WRITE with mask ≠ 0xffffffff is a read-modify-write: `readl`, then `pmucal_write_reg` (`pmucal_rae.c:149-168`).
- Any address whose upper 16 bits equal 0x1546 is written **through EL3**: `set_priv_reg(pa, val)`. That is `arm_smccc_smc(SMC_CMD_PRIV_REG = 0x82000504, pa, PRIV_REG_OPTION_WRITE = 1, val, 0, 0, 0, 0)`.
  - Sources: `exynos-pd_el3.c:39-50`, `include/linux/soc/samsung/exynos-smc.h:45`, `include/soc/google/exynos-el3_mon.h:21-23`.
  - Reads are plain `readl`.
- WAIT polls every 1 µs and times out after 5000 iterations (`pmucal_rae_wait`, l.115-138).
- Whether a direct EL1 or EL2 store to 0x15462A80 works on production fused parts is unknown. The kernel always uses the SMC, which suggests the PMU is write-protected from the non-secure world [inf].

**Full power-on order** (`pmucal_local_enable`, `cal-if/pmucal_local.c:17-80`, reached from `cal_pd_control`, `cal-if/cal-if.c:231-268`) [src]:
1. `exynos_pd_power_on_pre` (`exynos-pd.c:93-105`).
   - For HSI0 it calls `exynos_pd_hsi0_vdd_hsi_manual_control(1)`. This is a stub returning 0 on zuma (`include/soc/google/exynos-pd_hsi0.h:30-37`).
   - It then calls `exynos_pd_hsi0_ldo_manual_control(1)`. This enables the regulators vdd075 = S2MPG14 LDO8M, vdd12 = LDO9M and vdd33 = LDO19M (DT: dtbo_18.dts:1415-1422, 309-329, 428-437; all named "*_EUSB", subsys USB). It also calls `eusb_repeater_update_usb_state(on)` (`exynos-pd_hsi0.c:29-69, 96-112`).
   - These are USB/eUSB PHY supplies. They are almost certainly not needed for USI/SPI [inf].
2. `hsi0_on`: set HSI0_CONFIGURATION bit0 = 1 via the SMC 0x82000504, then poll HSI0_STATUS bit0 == 1.
3. `need_smc`: `exynos_pd_tz_restore(0x11010204)` = `arm_smccc_smc(SMC_CMD_PREPARE_PD_ONOFF = 0x82000410, EXYNOS_WAKEUP_PD_DOWN = 1, 0x11010204, RUNTIME_PM_TZPC_GROUP = 2, 0, 0, 0, 0)`. The return value a0 must be 0.
   - Sources: `exynos-pd_el3.c:28-37`, `exynos-smc.h:42`, `exynos-el3_mon.h:16-19`.
   - 0x11010204 lies inside HSI0's D_TZPC block, which is near 0x11010000. The SMC asks EL3 to restore the TZPC protection settings for that block after power-up [inf].
4. `pmucal_rae_restore_seq(hsi0_save)`: rewrites the saved CMU_HSI0 registers. On the first power-on nothing was saved, so `need_restore` is false and nothing is written.
5. `exynos_pd_power_on_post`: `exynos_usbdrd_s2mpu_manual_control(1)`, which is USB S2MPU only (`exynos-pd.c:107-111`).
- Power-off is the reverse:
  - save the registers
  - `exynos_pd_tz_save` = SMC 0x82000410 with x1 = 0 (EXYNOS_GET_IN_PD_DOWN), x2 = 0x11010204, x3 = 2
  - run `hsi0_off`
  - disable the LDOs

**Default state at boot [src + inf]**
- At probe, `exynos_pd_probe` reads `cal_pd_status`. If the domain is on, it sets `need_sync = 1`, so genpd will not turn it off before sync (`exynos-pd.c:443-458`).
- `exynos_pd_hsi0_probe` says "vote on due to the regulators already turned on" (`exynos-pd_hsi0.c:199-203`). So the bootloader leaves the HSI0 LDOs on.
- The bootloader's fastboot runs over USB32DRD, which lives in HSI0. So **pd_hsi0 is very likely already on at kernel handoff** [inf].
  - The DT has `power-down-ok = <0x03>` and `skip-idle-ip`, but no `pd-always-on`.
- **Recommendation:** read 0x15462A84 bit0 first. If it is 1, skip the power-on sequence and the TZPC SMC entirely [inf].

---

### Files most worth copying verbatim

The base directory for the soc-gs files is `~/gen-pixel8/src/soc-gs/`.

**pinctrl**
- `~/gen-pixel8/src/soc-gs/drivers/pinctrl/gs/pinctrl-gs.c` (l.23-70 macros and bank types; l.216-413 zuma tables)
- `~/gen-pixel8/src/soc-gs/drivers/pinctrl/gs/pinctrl-exynos.h` (l.19-56 offsets and encodings)
- `~/gen-pixel8/src/soc-gs/drivers/pinctrl/gs/pinctrl-exynos.c` (l.53-292 irq ops and SVC demux; l.300-341 FLTCON; l.536-552 and l.620-720 wake-up init)

**DT bindings**
- `~/gen-pixel8/src/soc-gs/include/dt-bindings/pinctrl/zuma.h`
- `~/gen-pixel8/src/soc-gs/include/dt-bindings/clock/zuma.h`

**Clocks**
- `~/gen-pixel8/src/soc-gs/drivers/clk/gs/clk-zuma.c` (l.305-400, 1063-1095)
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/cal-if/zuma/cmucal-sfr.c` (the SFR/SFR_ACCESS lines listed in b.2)
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/cal-if/zuma/cmucal-node.c` (l.791-796, 923-926, 1137-1140, 1421, 1447, 1502, 1638, 1688, 2059, 2734-2744, 3998-4037)
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/cal-if/zuma/cmucal-vclk.c` (l.260-266, 5289-5304)
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/cal-if/zuma/cmucal-vclklut.c` (l.282-317)
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/cal-if/ra.c` (l.22-38, 190-213, 460-505)

**Power domain**
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/cal-if/zuma/flexpmu_cal_local_zuma.h` (l.2296-2440, 2530-2590)
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/cal-if/pmucal_rae.c` (l.5-14, 115-168)
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/cal-if/pmucal_local.c` (l.17-80)
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/exynos-pd_el3.c`
- `~/gen-pixel8/src/soc-gs/include/linux/soc/samsung/exynos-smc.h`
- `~/gen-pixel8/src/soc-gs/include/soc/google/exynos-el3_mon.h`
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/exynos-pd.c` (l.93-186, 400-460)
- `~/gen-pixel8/src/soc-gs/drivers/soc/google/exynos-pd_hsi0.c`

**SPI (USI mode and reset)**
- `~/gen-pixel8/src/soc-gs/drivers/spi/spi-s3c64xx.c` (l.141-153, 1430-1440, 1580-1600)

## 3. USI and SPI controller

Sources (abbreviations used below):
- `SPI` = ~/gen-pixel8/src/soc-gs/drivers/spi/spi-s3c64xx.c
- `SPIH` = ~/gen-pixel8/src/soc-gs/include/linux/platform_data/spi-s3c64xx-gs.h
- `TTY` = ~/gen-pixel8/src/soc-gs/drivers/tty/serial/exynos_tty.c
- `I2C` = ~/gen-pixel8/src/soc-gs/drivers/i2c/busses/i2c-exynos5.c
- `GTS` = ~/gen-pixel8/src/goodix_touch/goodix_brl_spi.c (the touch client driver)
- `DTS` = ~/src/github.com/chigichan24/gen/kernel/target/pixel8-dt/vkb.dts, `DTBO` = .../dtbo_18.dts
- `CAL` = ~/gen-pixel8/src/soc-gs/drivers/soc/google/cal-if/zuma/

DT facts that matter (checked):
- `spi20 = "/spi@111D0000"` alias (DTS:8077), so `port_id = 20` (SPI:1631-1638, `of_alias_get_id`). Shares 0x111D0000 with `hsi2c@111D0000` (i2c17, DTS:8467) and `serial@111D0000` (uart22, DTS:9164). All three use `samsung,usi-offset = <0x101c>`.
- `samsung,usi-phandle = <0x183>` is `sysreg_hsi0@11020000`, compatible `"samsung,sysreg-hsi0", "syscon"`, reg 0x11020000 size 0x10000 (DTS:10403-10407). In this dump that node has **no** `clock-frequency` property.
- Clocks: `<0x2e 0x238>` = 568 = CLK_HSI0_BASE(550)+18 = `VDOUT_CLK_HSI0_USI2_USI`; `<0x2e 0x233>` = 563 = 550+13 = `GATE_HSI0_USI2_USI` (include/dt-bindings/clock/zuma.h:91,105,110). So this port is **HSI0 USI2**.
- Touch child (DTBO fragment@97, ~4727-4783): `spi-max-frequency = <0x989680>` (10,000,000). No `spi-cpol`/`spi-cpha`/`spi-cs-high`, no `cs-gpios` on the controller. `controller-data { samsung,spi-feedback-delay = <0>; samsung,spi-chip-select-mode = <0>; }`. No `cs-clock-delay`, no `cs-init-state`.
- Overlay fragment@98: `dma-mode; dmas = <&pdma1 0x12>, <&pdma1 0x13>; swap-mode = <1>;`. fragment@97 sets `pinctrl-0;` (empty) on the controller, so the SPI driver itself does no pinmux for this port. **Inference:** the bootloader leaves the pins muxed, or something else does it. Check GPIO setup separately.

### c. USI

### c.1 Sysreg USI mode select: 0x11020000 + 0x101c = **0x1102101C**

| Constant | Value | Where |
|---|---|---|
| `USI_SW_CONF_MASK` | `0x7 << 0` | SPI:151, TTY:298, I2C:225 |
| `USI_UART_SW_CONF` | `BIT(0)` = **0x1** | TTY:299 |
| `USI_SPI_SW_CONF` | `BIT(1)` = **0x2** | SPI:152 |
| `USI_I2C_SW_CONF` | `BIT(2)` = **0x4** | SPI:153, I2C:226 |

Bits [2:0] form a one-hot mode field. Every driver does `regmap_update_bits(usi_reg, usi_offset, 0x7, MODE)`, a read-modify-write that touches only bits [2:0].

What the SPI driver writes, in order:
- **Probe** (SPI:1581-1599): reads `samsung,usi-offset` (0x101c). If `secure_mode != SECURE_MODE`, writes `regmap_update_bits(0x7, USI_SPI_SW_CONF)` (= 0x2), then reads it back and logs `"set usi mode - 0x%x"`. This happens **before** any controller register access.
- **runtime_resume** (SPI:1949-1981). The order is:
  1. Enable the clocks: `clk_prepare_enable(src_clk)` (ipclk), then `clk_prepare_enable(clk)` (gate) (SPI:1967-1968).
  2. If the node has `power-domains` (it does: `pd_hsi0`, so `sci->domain = 1`, SPI:1525), write **I2C mode (0x4)** first, with the comment "To avoid SW RESET make CS low, change to I2C" (SPI:1969-1973).
  3. `exynos_usi_init()`, which writes USI_CON = 0 (SPI:1974).
  4. Write **SPI mode (0x2)** (SPI:1975-1976).
  5. `s3c64xx_spi_hwinit()` (SPI:1977).

  **Inference:** the I2C-mode detour stops a glitch on the CS pad while USI is pulled out of reset. Bare metal can do the same: set mode 0x4, clear USI_CON, then set mode 0x2.
- The UART driver (TTY:2648-2649, 2982-2984) writes 0x1. The I2C driver (I2C:1169-1170, 1412-1413) writes 0x4.

### c.2 USI registers inside the USI block (relative to 0x111D0000)

| Reg | Offset | Bits | Where |
|---|---|---|---|
| `USI_CON` | **0xC4** | bit0 `USI_RESET`. It is active high and **resets to 1**. SPI/I2C name the value-0 constant `USI_RESET (0<<0)`; UART also has `USI_SET_RESET BIT(0)`. | SPI:141,144; TTY:288,291-292; I2C:216,219 |
| `USI_OPTION` | **0xC8** | bit1 `USI_HWACG_CLKREQ_ON`, bit2 `USI_HWACG_CLKSTOP_ON` | SPI:142,145-146; TTY:289,293-294; I2C:217,220-221 |

The comment repeated in all three drivers (SPI:1430-1434, TTY:2271-2274, I2C:618-621) says USI_RESET's reset value is 1, so that the pad sees a stable value. **It must be cleared to 0 before any transaction.** So yes, USI_CON must be cleared.

What each driver writes:
- **SPI** `exynos_usi_init` (SPI:1425-1440): returns early if secure mode. Otherwise it does `writel(0, regs + 0xC4)`, a whole-register write of 0. **It never writes USI_OPTION.** The constants are defined, but grep finds no other use in SPI. So USI_OPTION stays at its reset value or whatever earlier firmware left.
- **UART** `exynos_usi_init` (TTY:2267-2288):
  1. If not the debug console port: `USI_CON = 1` (USI_SET_RESET), then `udelay(1)`.
  2. `USI_CON = 0`, then `udelay(1)`.
  3. `USI_OPTION = USI_HWACG_CLKREQ_ON` (0x2). The comment reads "CLKREQ_ON = 1, CLKSTOP_ON = 0 (set USI_OPTION[2:1] = 2'h1)".

  `exynos_usi_stop` (TTY:2290-2297) writes `USI_OPTION = USI_HWACG_CLKSTOP_ON` (0x4). Its comment says this sends the Q-channel to STOP by driving IP_CLKREQ and IP_BUSACTREQ low.
- **I2C** `exynos_usi_init` (I2C:616-624) writes `USI_CON = 0` only. The I2C driver also defines USI_OPTION but does not write it in this tree.

**Bare-metal recommendation (inference).** Combine the UART and SPI sequences:
1. Set sysreg 0x1102101C[2:0] = 0x2. Optionally go through 0x4 first.
2. Write `USI_CON = 1`, wait about 1 µs, write `USI_CON = 0`, wait about 1 µs.
3. Write `USI_OPTION = 0x2` (CLKREQ_ON, which keeps the IP clock requested and avoids HWACG gating it under you).

The pulse to 1 and the USI_OPTION write follow UART practice; the Linux SPI driver itself only writes `USI_CON = 0`. Do not set `USI_OPTION` bit2 (CLKSTOP_ON) while you are using the block.

### d. SPI controller (spi-s3c64xx.c)

### d.1 Port configuration for this node

`compatible = "samsung,exynos-spi"` matches `exynos_spi_port_config` (SPI:2233-2235, 2176-2182):
- `fifo_lvl_mask = {0,}`. It is filled at probe from the DT (see below).
- `rx_lvl_offset = 15`
- `tx_st_done = 25`
- `high_speed = true`
- `clk_from_cmu = true`

FIFO handling (SPI:1772-1784): `fifo_lvl_mask[port_id] = (fifosize << 1) - 1`. With `samsung,spi-fifosize = <0x40>`, that gives `(0x40<<1)-1` = **0x7F**. Usable FIFO bytes are `fifo_lvl = (FIFO_LVL_MASK >> 1) + 1` = **64** (SPI:970; the same formula is in the probe log at SPI:1832).

Field macros (SPI:118-123):
- `TX_FIFO_LVL(v) = (v >> 6) & 0x7F`, which is **STATUS[12:6]**.
- `RX_FIFO_LVL(v) = (v >> 15) & 0x7F`, which is **STATUS[21:15]**.
- `S3C64XX_SPI_ST_TX_DONE(v) = v & (1<<25)`, which is **STATUS[25]**.

**Inference:** the hardware field is probably 9 bits wide (6..14 and 15..23), since 256-byte ports use mask 0x1FF with the same offsets. With mask 0x7F the driver reads only the low 7 bits, which is fine for a 64-deep FIFO. That gives a level range of 0..64, and 64 = 0x40 fits in 7 bits.

### d.2 Register map (offsets from 0x111D0000; SPI:40-51) and bitfields

| Off | Name | Bits used by the driver |
|---|---|---|
| 0x00 | `CH_CFG` | 6 `CH_HS_EN`, 5 `CH_SW_RST`, 4 `CH_SLAVE`, 3 `CPOL_L`, 2 `CPHA_B`, 1 `RXCH_ON`, 0 `TXCH_ON` (SPI:53-59) |
| 0x04 | `CLK_CFG` | [10:9] `CLKSEL_SRC`, 8 `ENCLK_ENABLE`, [7:0] `PSR` (SPI:61-64). **Not touched on this port** because `clk_from_cmu = true` (SPI:783, 846, 1290, 1458). |
| 0x08 | `MODE_CFG` | [30:29] `CH_TSZ` (0 byte, 1 halfword, 2 word); [28:19] `TRAILCNT` (`TRAILCNT_OFF` 19, max 0x3ff); [18:17] `BUS_TSZ` (0/1/2 as above); 3 `SELF_LOOPBACK`; 2 `RXDMA_ON`; 1 `TXDMA_ON`; 0 `4BURST` (SPI:66-77, 124-127) |
| 0x0C | `SLAVE_SEL` (CS_REG) | [5:4] `NSC_CNT` (`NSC_CNT_1` = 1<<4, `NSC_CNT_2` = 2<<4), 1 `SLAVE_AUTO`, 0 `SIG_INACT` (nSS output level: 1 = inactive/high) (SPI:79-82) |
| 0x10 | `INT_EN` | 6 TRAILING, 5 RX_OVERRUN, 4 RX_UNDERRUN, 3 TX_OVERRUN, 2 TX_UNDERRUN, 1 RX_FIFORDY, 0 TX_FIFORDY (SPI:84-90) |
| 0x14 | `STATUS` | 5 RX_OVERRUN_ERR, 4 RX_UNDERRUN_ERR, 3 TX_OVERRUN_ERR, 2 TX_UNDERRUN_ERR, 1 RX_FIFORDY, 0 TX_FIFORDY (SPI:92-97); TX_LVL [12:6], RX_LVL [21:15], TX_DONE 25 (d.1) |
| 0x18 | `TX_DATA` | one write = one FIFO entry |
| 0x1C | `RX_DATA` | one read = one FIFO entry |
| 0x20 | `PACKET_CNT` | [15:0] count (in words of `bpw`), 16 `PACKET_CNT_EN` (SPI:99, 148) |
| 0x24 | `PENDING_CLR` | 4 TX_UNDERRUN_CLR, 3 TX_OVERRUN_CLR, 2 RX_UNDERRUN_CLR, 1 RX_OVERRUN_CLR, 0 TRAILING_CLR (SPI:101-105). Clear by writing the bits, then writing 0 (SPI:1468-1474, 1419-1420). |
| 0x28 | `SWAP_CFG` | 7 RX_HALF_WORD, 6 RX_BYTE, 5 RX_BIT, 4 RX_EN, 3 TX_HALF_WORD, 2 TX_BYTE, 1 TX_BIT, 0 TX_EN (SPI:107-114) |
| 0x2C | `FB_CLK_SEL` | [1:0] feedback delay (SPI:116). Written as `cs->fb_delay & 0x3` (SPI:992) = **0** here. |
| 0xC4 | `USI_CON` | see c.2 |
| 0xC8 | `USI_OPTION` | see c.2 |

### d.3 Init sequence (`s3c64xx_spi_hwinit`, SPI:1442-1484), run after `exynos_usi_init`

1. `SLAVE_SEL = SIG_INACT (0x1)`, so CS is deasserted (high).
2. `INT_EN = 0` (polling). Note that probe later sets `INT_EN = 0x3C` (RX/TX over/underrun, SPI:1800-1805) for the error IRQ. A bare-metal PIO driver can leave it at 0.
3. CLK_CFG is skipped (clk_from_cmu).
4. `MODE_CFG = 0`, `PACKET_CNT = 0`.
5. `PENDING_CLR = 0x1E`, then `PENDING_CLR = 0`.
6. `SWAP_CFG = 0`.
7. `MODE_CFG`: clear 4BURST, set `TRAILCNT = 0x3ff << 19`. With MODE_CFG at 0, the result is 0x1FF80000.
8. `flush_fifo()`.

### d.4 `flush_fifo` / reset (SPI:258-304)

1. Clear `CH_CFG` bits RXCH_ON and TXCH_ON.
2. `PACKET_CNT = 0`.
3. Set `CH_CFG |= SW_RST`, `&= ~HS_EN`.
4. Spin up to about 1 ms while `TX_FIFO_LVL != 0`.
5. Drain RX: while `RX_FIFO_LVL != 0`, read `RX_DATA` (about 1 ms bound).
6. Clear `CH_CFG &= ~SW_RST`.
7. Clear `MODE_CFG` TXDMA_ON and RXDMA_ON.

The driver calls this after **every** chunk (SPI:1122), on error (SPI:1103), and from hwinit.

### d.5 Per-message config (`s3c64xx_spi_config`, SPI:775-882)

- **CH_CFG:** clear SLAVE, CPOL and CPHA. Set CPOL_L if `SPI_CPOL`, and CPHA_B if `SPI_CPHA`.
  - Touch mode is **SPI_MODE_0**. GTS:334 sets `spi->mode = SPI_MODE_0` and `bits_per_word = 8` (GTS:335). The DT has no cpol/cpha either.
  - So CPOL=0, CPHA=0, and CH_CFG[4:2] = 0 (master).
- **MODE_CFG:** clear BUS_TSZ and CH_TSZ, then by bpw:
  - **8:** BYTE/BYTE (both 0). With swap_mode on, `SWAP_CFG = 0` (SPI:831-836).
  - **16:** HALFWORD/HALFWORD, and with swap `SWAP_CFG = TX_EN|TX_BYTE|RX_EN|RX_BYTE` = **0x55** (SPI:820-829).
  - **32:** WORD/WORD, and with swap `SWAP_CFG = TX_EN|TX_BYTE|TX_HALF_WORD|RX_EN|RX_BYTE|RX_HALF_WORD` = **0xDD** (SPI:808-819). This byte-reverses each 32-bit word so the on-wire order equals memory byte order (MSB-first per byte).
- **swap-mode parsing** (SPI:1500-1504): it is `SWAP_MODE` only if `of_property_read_u32("swap-mode")` succeeds **and** is non-zero. The base DT has an empty `swap-mode;`, so the read fails and it is NO_SWAP. The overlay `swap-mode = <1>` makes it **SWAP_MODE** in the final tree.
- **Clock** (SPI:846-863): `clk_from_cmu`, so the driver calls `clk_set_rate(src_clk /*ipclk_spi*/, cur_speed * 4)`. The comment is "There is a quarter-multiplier before the SPI". **For SCLK = 10 MHz you need ipclk = 40 MHz.** There is no internal prescaler use: CLK_CFG and its PSR are only for `!clk_from_cmu` (SPI:864-875), and setup's PSR math (SPI:1290-1330) is skipped too. The controller divides ipclk by a fixed 4.
- **CMU side** (inference from the CAL tables, for whoever programs CMU_HSI0 at 0x11000000, `CAL/cmucal-sfr.c:17`):
  - The chain is `MUX_CLK_HSI0_USI2` (parents `{MUX_CLKCMU_HSI0_PERI_USER, OSCCLK_HSI0}`, `CAL/cmucal-node.c:923-926`), then `GATE_CLK_HSI0_USI2`, then `DIV_CLK_HSI0_USI2` (`CAL/cmucal-node.c:1447,1688,2734`).
  - The vclk LUT `cmucal_vclk_div_clk_hsi0_usix_lut` (`CAL/cmucal-vclk.c:5293-5304`) lists {DIV, MUX} = **{9, 0} for 40000 kHz** (`CAL/cmucal-vclklut.c:297-299`). That is PERI_USER (400 MHz, the "nm" entry {0,0} = 400000) ÷ 10.
  - SFR offsets in CMU_HSI0:

    | Register | Offset | Field |
    |---|---|---|
    | MUX_CLK_HSI0_USI2 | 0x101c | SELECT bit0 |
    | DIV_CLK_HSI0_USI2 | 0x181c | DIVRATIO [3:0] |
    | GATE_CLK_HSI0_USI2 | 0x2120 | |
    | UID_USI2_HSI0 IPCLK gate | 0x20fc | |
    | UID_USI2_HSI0 PCLK gate | 0x2100 | |

    Source lines: `CAL/cmucal-sfr.c:212,531,1573,1579-1580,4657,5359`.
  - Note: the CMU MUX offset 0x101c is a coincidence. It is a different block from the sysreg USI offset 0x101c.
- **HS_EN** (SPI:619-622) is only set for RX when `speed >= 30 MHz && !CPHA`. It is **not set at 10 MHz**.

### d.6 Chip select (`spi-chip-select-mode = 0` gives MANUAL_CS_MODE; SPIH:38-42, SPI:1229-1236)

- The default with no controller-data would be AUTO_CS_MODE (SPI:1211-1212). Here the DT sets 0, so it is **MANUAL**.
- There is no `cs-gpios`, so the controller's own nSS pin is driven through `SLAVE_SEL[0]` (`SIG_INACT`).
- **Assert** (`enable_cs`, SPI:638-677, manual branch): `SLAVE_SEL = 0` (CS low; it would be `SIG_INACT` if `SPI_CS_HIGH`).
- **Deassert** (`disable_cs`, SPI:756-773): `SLAVE_SEL = SIG_INACT (0x1)`. The AUTO path would instead OR in `SLAVE_AUTO | NSC_CNT_2` (0x22).
- **Ordering** (SPI:1065-1076): with MANUAL, `cs_delay == 0` and no GPIO, the driver calls `enable_datapath()` **first**, which fills the TX FIFO and turns the channel on, and only **then** `enable_cs()`.
  - **Inference:** this source does not show why it is safe for the clock to start before CS goes low. Bare metal should assert CS (`SLAVE_SEL = 0`) **before** setting TXCH_ON/RXCH_ON. That is the order the driver uses when `cs_delay != 0` (SPI:1068-1072).
- CS stays asserted across all 64-byte chunks of one message. `flush_fifo` between chunks does not touch SLAVE_SEL. CS is released only at `out:` (SPI:1172-1174), unless `cs_change` is set on the last transfer.

### d.7 Polling (PIO) transfer path, used for chunks of 64 bytes or less

In DMA mode, transfers with `len <= fifo_lvl (64)` are still done by polling (SPI:1050-1057). In CPU mode every transfer is split into chunks of at most 64 bytes (SPI:1018-1028, 1124-1143, `goto try_transfer` at 1041).

`enable_datapath(..., dma_mode=0)` (SPI:543-636):
1. `chcfg = CH_CFG & ~TXCH_ON`; `MODE_CFG &= ~4BURST`.
2. **Always** set `RXCH_ON`, even for TX-only. The comment says this makes PACKET_CNT generate exactly the needed clocks.
3. PACKET_CNT: clear EN, then write `(len*8/bpw) & 0xffff`, then set EN (bit16). The result is `PACKET_CNT = 0x10000 | nwords`.
4. Write MODE_CFG, then clear TXDMA_ON and RXDMA_ON in it.
5. If there is a tx_buf, set `TXCH_ON` and push the data into TX_DATA:
   - bpw 8: one `__raw_writel(byte)` per byte (`writesb_32`, SPI:519-529);
   - bpw 16: one 32-bit write per u16 (SPI:531-541);
   - bpw 32: `iowrite32_rep` (SPI:597-608).
6. Write MODE_CFG, then **CH_CFG last** (SPI:634-635).
7. **TX-only transfers still set RXCH_ON.** RX data then piles up in the FIFO and is discarded by the following `flush_fifo`.

`wait_for_xfer(..., dma_mode=0)` (SPI:679-754):
1. The timeout is `ms = len*8*1000/speed; ms = ms*10 + 30; max 100`.
2. Spin while `RX_FIFO_LVL(STATUS) < xfer->len`.
3. If TX-only, return. Otherwise read RX_DATA by bpw (`ioread8_rep` / `ioread16_rep` / `ioread32_rep`).

After that the driver calls `flush_fifo()` (SPI:1122).

**Caveat (inference):** the polling loop compares the RX level with `xfer->len` **in bytes**. That only matches when bpw = 8, or when the level counts bytes. For a bare-metal driver, **use bpw = 8**, chunks of at most 64 bytes, and the loop below.

**Minimal bare-metal PIO loop** (derived from the above). For each chunk of up to 64 bytes:
1. `flush_fifo`.
2. `PACKET_CNT = 0`, then `PACKET_CNT = n | 0x10000`.
3. `MODE_CFG = 0x1FF80000` (TRAILCNT, byte/byte).
4. Write the n bytes to TX_DATA, as 32-bit writes of one byte each.
5. `SLAVE_SEL = 0`, if not already asserted.
6. `CH_CFG = TXCH_ON | RXCH_ON` (CPOL/CPHA = 0).
7. Poll `((STATUS >> 15) & 0x7F) >= n`.
8. Read n times from RX_DATA, taking `& 0xff`.

Repeat for each chunk, then set `SLAVE_SEL = 1` at the end of the message.

### d.8 Bits-per-word usage by the touch driver

- The controller accepts 8, 16 and 32 (SPI:1276-1283, 1652).
- The Goodix driver sets `bits_per_word = 8` at probe (GTS:335).
- Per transfer, if `dma_mode_enabled`, it uses `xfers.bits_per_word = buf_len >= 64 ? 32 : 8` (GTS:176, 245, 311) and `ALIGN(buf_len, 4)` when `buf_len >= 64` (GTS:133, 213, 284).
  - `dma_mode_enabled = goog_check_spi_dma_enabled()`, which is true when the controller node has `dmas` (touch-common/goog_touch_interface.c:2426-2437). The overlay has `dmas`, so on stock firmware **large transfers use 32-bit words with SWAP_CFG = 0xDD**, and small ones use 8-bit.
- The driver rejects `len % (bpw/8) != 0` (SPI:1004-1009).
- A PIO bare-metal driver can use 8-bit throughout. The on-wire byte order is the same as 32-bit with swap 0xDD (inference from the swap bit names: byte + halfword swap reverses each word).

### d.9 Misc

- `secure-mode` is absent from the node, so all register writes are allowed.
- `num-cs` is absent, so it defaults to 1 (SPI:1518-1523).
- `spi-clkoff-time` is absent, so it is 0. Autosuspend is 100 ms because of the power domain (SPI:1820-1826).
- The IRQ handler only logs and clears over/underrun errors (SPI:1393-1423).

## 4. ACPM and S2MPG14

### e. ACPM and S2MPG14 LDOs

Sources: `SG=~/gen-pixel8/src/soc-gs` (android-gs-shusky-6.1-android15-qpr2),
`DT=~/src/github.com/chigichan24/gen/kernel/target/pixel8-dt`.
"[inference]" marks things not stated by the code.

### e.1 ACPM IPC mailbox (AP <-> APM)

#### Register windows (`DT/vkb.dts:13726-13740`, parsed in `SG/drivers/soc/google/acpm/acpm_ipc.c:1043-1071`)

| reg index | address / size | kernel variable | meaning |
|---|---|---|---|
| 0 | `0x15110000` / `0x1000` | `acpm_ipc->intr` (acpm_ipc.c:1043-1046) | AP<->APM mailbox SFRs (INTGR/INTCR/INTMR/INTSR) |
| 1 | `0x15700000` / `0x58000` | `acpm_ipc->sram_base` (acpm_ipc.c:1048-1051) | APM SRAM (firmware, initdata, IPC queues, logs) |
| 2 | `0x1542048c` / `0x14` | `frc_ctrl` (acpm_ipc.c:1053-1056) | ALIVE_FRC free-running counter: write `0x10` then `0x00` to +0 to capture, LSB at +0xC, MSB at +0x10 (`get_frc_time`, acpm_ipc.c:59-89). Debug/timestamps only, not needed for IPC. |

Other DT properties: `interrupts = <0 0x50 4>` (SPI 80, level-high, AP mailbox IRQ; not needed when polling); `initdata-base = <0xa000>` -> `struct acpm_framework` lives at **`0x15700000 + 0xA000 = 0x1570A000`** (acpm_ipc.c:1058-1066); `acpm-ipc-channel = <0x0c>` on acpm_ipc = async error-log channel (acpm_ipc.c:1092-1096); `acpm { acpm-ipc-channel = <4> }` = framework channel used for STOP/WFI and debug commands (acpm.c:284-295); `fvmap_addr = 0x31000` (DVFS table, irrelevant here).

#### Mailbox SFR offsets (`SG/drivers/soc/google/acpm/acpm_ipc.h:102-120`)

```
INTGR0 0x20  INTCR0 0x24  INTMR0 0x28  INTSR0 0x2c  INTMSR0 0x30   <- "0" = APM->AP direction
INTGR1 0x40               INTMR1 0x48  INTSR1 0x4c  INTMSR1 0x50   <- "1" = AP->APM direction
APM_INTGR = INTGR1 (0x40)   AP_INTMR = INTMR0 (0x28)   AP_INTCR = INTCR0 (0x24)   AP_INTSR = INTSR0 (0x2c)
SR0..SR3 = 0x80..0x8C (unused by the driver)
```

- **Doorbell to APM**: `writel(1 << ch_id, intr + 0x40)` (`apm_interrupt_gen`, acpm_ipc.c:429-432). Bit number = IPC channel id.
- **Ack / clear AP pending**: `__raw_writel(1 << ch_id, intr + 0x24)` (acpm_ipc.c:467, 545).
- **Status**: `intr + 0x2c`, bit `ch_id` (acpm_ipc.c:540).
- **Mask**: `intr + 0x28`; at init the kernel writes `mask = OR(ap_poll << id)` for all AP channels, i.e. polling channels are **masked** (bit=1 -> masked) (acpm_ipc.c:961, 1000; also `acpm_ipc_set_ch_mode` acpm_ipc.c:319-327). For a no-IRQ bare-metal driver this is irrelevant except that you should still clear INTCR0 after consuming responses, as the kernel does.

#### SRAM layout

`struct acpm_framework` (`SG/drivers/soc/google/acpm/fw_header/framework.h:36-83`). The module build (`CONFIG_GS_ACPM_MODULE`, gs_acpm.ko) uses `u32` for the pointer fields, which matches the 32-bit APM firmware. All fields are u32; byte offsets from `0x1570A000` [offsets computed by hand from the struct]:

| off | field | off | field |
|---|---|---|---|
| 0x00 | plugins (SRAM offset) | 0x30 | ktime_index |
| 0x04 | num_plugins | 0x34 | log_buf_rear |
| **0x08** | **ipc_channels** (SRAM offset of `struct ipc_channel[]`) | 0x38 | log_buf_front |
| 0x0C | num_ipc_channels | 0x3C | log_data |
| 0x10 | pid_framework | 0x40 | log_entry_size |
| 0x14 | pid_max | 0x44 | log_entry_len |
| **0x18** | **ipc_ap_max** (= number of AP channels; kernel uses this, acpm_ipc.c:929) | 0x48 | ipc_base |
| 0x1C | ipc_cp_max | 0x4C | ipc_buf_tx_size |
| 0x20 | ipc_gnss_max | 0x50 | fw_size |
| 0x24 | ipc_wlbt_max | 0x54 | intr_to_skip |
| 0x28 | ipc_max | 0x58 | intr_flag_offset |
| 0x2C | irq_max | 0x5C | build_info {char build_version[48]; char major; char minor;} (50 B, ends 0x8D) |
| 0x90 | preempt_irq_max ... | 0xB8 | fvmap; 0xBC reserved[62]; 0x1B4 err_log_async_channel |

`struct ipc_channel` (framework.h:120-129) with embedded `struct channel_info` (framework.h:99-111). Size **0x48 (72 B)**, element `i` at `sram + ipc_channels + i*0x48` [offsets computed by hand]:

| off | field | kernel use (acpm_ipc.c:934-956) |
|---|---|---|
| 0x00 | id | `channel[i].id` |
| 0x04 | field:30, late_init_source:1, use_sacpm:1 | - |
| 0x08 | owner (s32) | - |
| 0x0C | type (1=TYPE_QUEUE, 2=TYPE_BUFFER; framework.h:298-301) | `channel[i].type` |
| 0x10 | ch.rx_rear | **AP TX queue rear** (APM advances when it consumes) |
| 0x14 | ch.rx_front | **AP TX queue front** (AP writes after enqueue) |
| 0x18 | ch.rx_base | **AP TX queue base** |
| 0x1C | ch.rx_indr_buf | tx_ch.direction (indirection, unused by mfd) |
| 0x20 | ch.rx_indr_buf_base | - |
| 0x24 | ch.rx_indr_buf_size | tx_ch.d_buff_size |
| 0x28 | ch.tx_rear | **AP RX (response) queue rear** (AP writes after dequeue) |
| 0x2C | ch.tx_front | **AP RX queue front** (APM advances when it posts a response) |
| 0x30 | ch.tx_base | **AP RX queue base** |
| 0x34 | ch.q_len | number of slots, both queues |
| 0x38 | ch.q_elem_size | slot size in **bytes**, both queues (used as `base + size*idx` and as byte count to `memcpy_align_4`, acpm.c:257-271) |
| 0x3C | ch.credit | - |
| 0x40 | ch.mbox_addr | - |
| 0x44 | ap_poll | `channel[i].polling` |

Naming is from the APM's point of view: the firmware's `rx_*` is the AP's TX queue, the firmware's `tx_*` is the AP's RX queue (acpm_ipc.c:941-952). All `*_rear`, `*_front` and `*_base` values are byte offsets from SRAM base `0x15700000`. rear/front values are slot indices (0..q_len-1).

The kernel indexes `acpm_ipc->channel[]` by array index but looks it up by `id` (acpm_ipc.c:349-352, 691). It assumes index == id. Verify that `ipc_ch[2].id == 2`, or scan for id 2.

#### Command word 0 protocol bits (`SG/include/soc/google/acpm_ipc_ctrl.h:20-31`)

`OWN=31, RSP=30, INDIRECTION=29, ID=26 (IDX = 0x7<<26), DP_ATTACH=25, DP_DETACH=24, TEST=23, STOP=22, SEQ_NUM=16 (6 bits, [21:16]), SETTINGS=13`. The MFD path only sets SEQ_NUM. The client payload sits in the low 16 bits of cmd[0] and in cmd[1..3].

#### Kernel send path (`__acpm_ipc_send_data`, acpm_ipc.c:673-850)

1. Back-pressure loop (acpm_ipc.c:707-722): spin while `((tx_front + 2) % len) == rx_front`, where `tx_front` = `*(rx_front field)` (AP TX front) and `rx_front` = `*(tx_front field)` (AP RX front). It panics after ~500 ms.
2. `tmp = (tx_front + 1) % len`. Panic if `tmp == tx_rear` (TX queue full) (acpm_ipc.c:724-731).
3. `check_response(channel, NULL)` drains stale responses (acpm_ipc.c:742).
4. seq_num = next value in 1..63 not in use (acpm_ipc.c:745-748). `cmd[0] |= (seq & 0x3f) << 16` (acpm_ipc.c:757).
5. Copy `q_elem_size` bytes of `cmd[]` as 32-bit words to `tx_base + q_elem_size*tx_front` (acpm_ipc.c:761-763).
6. `writel(tmp, tx_front_ptr)` (acpm_ipc.c:769). Then doorbell `writel(1<<id, 0x15110040)` (acpm_ipc.c:771).
7. If the channel is polling and `response` is set (acpm_ipc.c:774-846): loop `check_response(channel, cfg)` every 10 us. It stops when the seq bit is cleared. Timeout is 100 ms (IPC_TIMEOUT = 100000000 ns, or SW_CNT_TIMEOUT_100MS = 10000 x 10 us), with up to 5 retries (IPC_NB_RETRIES) (acpm_ipc.c:34-40).

`check_response` (acpm_ipc.c:434-484) works like this. It reads `i = rx_rear` and `f = rx_front`. For each slot, it takes `seq = (word0 >> 16) & 0x3f`. It panics if `seq == 0` or `seq >= 64`, and copies the slot if a response is wanted. It then sets `rx_rear = f` and writes `1<<id` to INTCR0 (0x24). Finally it matches the caller's seq and copies the response back into `cfg->cmd`. **The response overwrites cmd[0..3] in place.** The firmware echoes word 0, including the seq [inference from the matching logic].

Note: `acpm_mfd.c` calls `acpm_ipc_send_data` (not `_sync`). That call only waits when `channel->polling` is true. The MFD reads then use `config.cmd[1]` straight away. **So the PMIC channel (2) must have `ap_poll = 1` in SRAM** [inference]. Read 0x44 to confirm. It does not matter for a polling bare-metal driver.

#### Bare-metal recipe (one command, polled, no IRQ)

Map `0x15110000` (4 KiB) and `0x15700000` (0x58000) as Device-nGnRE. Use 32-bit accesses only (the kernel uses `__raw_readl/writel` and `memcpy_align_4`).

```
SRAM = 0x15700000; MBOX = 0x15110000; FW = SRAM + 0xA000
n_ap   = r32(FW + 0x18)                    // ipc_ap_max
chtab  = SRAM + r32(FW + 0x08)             // ipc_channels
d      = chtab + CH*0x48   (CH = 2; check r32(d+0x00) == 2, else scan 0..n_ap-1 for id 2)
len    = r32(d + 0x34);  esz = r32(d + 0x38)      // expect esz = 16 [inference: acpm_mfd uses cmd[4]]
TXR = SRAM + r32(d+0x10)  TXF = SRAM + r32(d+0x14)  TXB = SRAM + r32(d+0x18)   // AP -> APM
RXR = SRAM + r32(d+0x28)  RXF = SRAM + r32(d+0x2C)  RXB = SRAM + r32(d+0x30)   // APM -> AP

send(cmd[4]):
 1. drain: w32(RXR, r32(RXF)); w32(MBOX+0x24, 1<<CH)
 2. tf = r32(TXF); wait while ((tf+2)%len == r32(RXF))      // kernel back-pressure rule
    if ((tf+1)%len == r32(TXR)) -> queue full, wait/abort
 3. seq = next in 1..63;  cmd[0] = (cmd[0] & ~(0x3f<<16)) | (seq<<16)
 4. for k in 0..esz/4-1: w32(TXB + esz*tf + 4k, k<4 ? cmd[k] : 0)
 5. dsb sy;  w32(TXF, (tf+1)%len);  dsb sy;  w32(MBOX+0x40, 1<<CH)      // INTGR1 doorbell
 6. poll (timeout >=100 ms, kernel retries 5x):
      rr = r32(RXR); rf = r32(RXF)
      while rr != rf:
          s = RXB + esz*rr; w0 = r32(s)
          if ((w0>>16)&0x3f) == seq: resp[0..3] = r32(s..s+12); found = 1
          rr = (rr+1) % len
      w32(RXR, rr); w32(MBOX+0x24, 1<<CH)                    // ack INTCR0
      until found
 7. result: ret = (resp[1] >> 24) & 0xff  (0 = OK);  read data = (resp[1] >> 8) & 0xff
```

### e.2 PMIC path (acpm_mfd)

- **ACPM IPC channel = 2.** It comes from the `acpm-ipc-channel` property of the s2mpg14mfd node itself: `DT/dtbo_18.dts:33`. `of_s2mpg14_dt` stores that node as `acpm_mfd_node` (`SG/drivers/mfd/s2mpg14-core.c:243`), and `acpm_ipc_request_channel` reads `acpm-ipc-channel` from it (acpm_ipc.c:345-354). s2mpg15mfd also uses channel 2 (`dtbo_18.dts:638`), and so does acpm_mbox_test (`dtbo_18.dts:1331`).
- `acpm-speedy-channel = <0>` (`dtbo_18.dts:34`) is not read by any driver. The bus channel is **hard-coded**: `u8 channel = 0` for S2MPG14 (main PMIC) in s2mpg14-core.c:53,69,85,103,119, and `channel = 1` for S2MPG15 (sub PMIC) in s2mpg15-core.c:49,65,93. **Main vs sub is selected by the CHANNEL field (cmd[0] bits [15:12]), not by an I2C address.**
- `reg = <0x1f>` (`dtbo_18.dts:36`) is only the dummy I2C-client address on the fake `google,i2c-acpm` adapter (`SG/drivers/i2c/busses/i2c-acpm.c`). The probe overwrites it with `i2c->addr = I2C_ADDR_TOP` (0x00) (s2mpg14-core.c:407). Sub-blocks are dummy clients whose `addr` is the **block "type"** (`SG/include/linux/mfd/samsung/s2mpg14-register.h:22-30`): TOP=0x00, **PMIC=0x01**, RTC=0x02, METER=0x0A, WLWP=0x0B, GPIO=0x0C, MT_TRIM=0x0D, PM_TRIM2=0x0E, PM_TRIM1=0x0F. The regulator driver uses `s2mpg14->i2c = iodev->pmic` (s2mpg14-regulator.c:947), so **TYPE = 0x1** for the LDO registers.
- Field packing (`SG/include/soc/google/acpm_mfd.h:11-48`). The command builders are in `SG/drivers/soc/google/acpm/acpm_mfd.c`:

```
cmd[0] = (reg & 0xFF) | ((type & 0xF) << 8) | ((channel & 0xF) << 12)   [| seq<<16 added by ipc]
READ   (acpm_mfd.c:24-28): cmd[1] = 0x00 (FUNC_READ)
WRITE  (acpm_mfd.c:144-147): cmd[1] = 0x01 | (val  << 8)
UPDATE (acpm_mfd.c:237-242): cmd[1] = 0x02 | (val  << 8) | (mask << 16)      // RMW done by APM
BULK_READ/WRITE: func 3/4, count<<8 (max 8), data bytes in cmd[2] (bytes 0-3) and cmd[3] (bytes 4-7), byte n at bits 8n
cmd[2] = 0; cmd[3] = sched_clock ms (debug timestamp only; 0 is fine)
response: cmd[1] bits[31:24] = RETURN (0 ok; for update 1=rx fail, 2=tx fail, acpm_mfd.c:252-257);
          cmd[1] bits[15:8]  = DEST (read value) (acpm_mfd.c:37-38)
```

`enum mfd_func` is defined at acpm_mfd.h:63-69 (READ=0, WRITE=1, UPDATE=2, BULK_READ=3, BULK_WRITE=4).

### e.3 S2MPG14 LDO25M and LDO4M

DT constraints (`DT/dtbo_18.dts`):

| node | lines | regulator-name | min/max uV | initial-mode | always-on / boot-on | schematic | ODPM mux |
|---|---|---|---|---|---|---|---|
| LDO4M | 266-275 | S2MPG14_LDO4 | `0x325aa0` = **3300000** / 3300000 | 3 (SEC_OPMODE_ON) | **none** | L4M_TS_AVDD | 0x24 |
| LDO25M | 492-501 | S2MPG14_LDO25 | `0x1b7740` = **1800000** / 1800000 | 3 | **none** | L25M_TSP_DVDD | 0x39 |

Consumer: `touchscreen@0` "goodix,brl-d", `vdd-supply = LDO25M` (iovdd, `goodix,iovdd-name = "vdd"`) and `avdd-supply = LDO4M` (`dtbo_18.dts:4744-4751`). No `regulator-ramp-delay` is set on either node.

Driver descriptors (`SG/drivers/regulator/s2mpg14-regulator.c:219-227, 238-239, 280-281`) and constants (`SG/include/linux/mfd/samsung/s2mpg14-register.h`):

| | LDO4M | LDO25M |
|---|---|---|
| CTRL reg (PMIC block, type 0x1) | `S2MPG14_PM_L4M_CTRL = 0x2E` (register.h:99) | `S2MPG14_PM_L25M_CTRL = 0x43` (register.h:120) |
| vsel_reg = enable_reg | same reg | same reg |
| voltage group | 5: MIN5 = 1800000, STEP5 = 25000 (register.h:572-573) | 4: MIN4 = 700000, STEP4 = 25000 (register.h:569-570) |
| n_voltages / vsel_mask | 64 / `0x3F` (bits [5:0]) | 64 / `0x3F` |
| enable_mask | `S2MPG14_REG_ENABLE_MASK_7` = `BIT(7)` = `0x80` (register.h:587) | `0x80` |
| enable_time | `S2MPG14_ENABLE_TIME_LDO` = 128 us (register.h:590) | 128 us |
| target sel | (3300000-1800000)/25000 = **60 = 0x3C** | (1800000-700000)/25000 = **44 = 0x2C** |
| final CTRL value (bits 7 and 5:0) | **0xBC** | **0xAC** |

Enable semantics. `s2mpg14_of_map_mode` maps modes 1/2/3 to 0x1/0x2/0x3 (regulator.c:34-46). `s2m_set_mode` sets `opmode = (mode << shift(enable_mask)) & enable_mask` (regulator.c:48-73). The probe default is `opmode = enable_mask` (regulator.c:965). For these single-bit LDOs this gives `(3<<7)&0x80 = 0x80`. So enable = `update(reg, 0x80, 0x80)` (s2m_enable, regulator.c:75-82) and disable = `update(reg, 0x00, 0x80)` (regulator.c:84-96). For 2-bit-enable LDOs ([7:6]) the field means 1 = on by PWREN (suspend), 2 = PWREN_MIF, 3 = always on (dt-bindings `samsung,s2mpg-regulator.h:8-24`). LDO4M and LDO25M have only bit 7. **Bit 6 of these CTRL regs is not described in the source**, so always use masked updates.

Voltage set = `update(reg, sel, 0x3F)` (s2m_set_voltage_sel, regulator.c:128-136). Ramp: the descriptor has no `ramp_delay` and DT sets none, so `s2m_set_voltage_time_sel` warns and returns -EINVAL (regulator.c:151-168). Only `enable_time` = 128 us applies.

External control: the driver never touches PCTRLSEL1-11 (0x97-0xA1) or DCTRLSEL1-7 (0xA2-0xA8). Those registers select PWREN/AP_ACTIVE/etc. pin control (register.h:161-178, 593-606), and the source does not say whether they map to L4M/L25M. Read them if the LDO does not respond to bit 7 [unknown].

Concrete IPC commands on channel 2 (plus seq<<16 in cmd[0]; cmd[2] = cmd[3] = 0):

```
read  L25M:   cmd0=0x00000143 cmd1=0x00000000   -> value = (resp1>>8)&0xff
vsel  L25M:   cmd0=0x00000143 cmd1=0x003F2C02   (UPDATE val 0x2C mask 0x3F)
en    L25M:   cmd0=0x00000143 cmd1=0x00808002   (UPDATE val 0x80 mask 0x80)
vsel  L4M :   cmd0=0x0000012E cmd1=0x003F3C02
en    L4M :   cmd0=0x0000012E cmd1=0x00808002
check: (resp1>>24)&0xff == 0
```

Power-on order used by the touch driver (`~/gen-pixel8/src/goodix_touch/goodix_brl_hw.c:204-233`): iovdd (LDO25M) on, wait 3 ms, avdd (LDO4M) on, wait 15 ms, reset GPIO high, wait 4 ms. The regulator core sets the voltage before enabling.

### e.4 Gotchas

1. **No handshake in the kernel.** `acpm_ipc_probe` only reads initdata from SRAM, builds the channel table, and writes the INTMR0 mask (acpm_ipc.c:927-1001, 1030-1103). It sends no "hello", nop, or logbuf command. `acpm_probe` sends nothing (acpm.c:325-352). The only framework commands are STOP/WFI at reboot (acpm.c:274-304) and debug commands. APM is up before the AP kernel. The bootloader already relies on it, and the kernel reaches it with no init [inference]. So writing the queue and ringing the doorbell should be enough, provided APM was not stopped (do not send `1<<22` STOP on channel 4).
2. **Bootloader leftovers.** ABL/LK may have used channel 2 already. The rear/front indices are not 0, and stale responses may sit in the RX queue. Always use the indices read from SRAM, and drain RX (`rx_rear = rx_front`) first, as `check_response(ch, NULL)` does (acpm_ipc.c:742). Seq numbers can start at 1; the firmware just echoes them [inference]. Never send seq 0: the kernel panics on 0 in a response (acpm_ipc.c:452-453).
3. **Back-pressure rule.** Do not enqueue while `(tx_front+2)%len == rx_front` (acpm_ipc.c:711-712). Channels with `q_len < 3` cannot be used (acpm_ipc.c:695-696).
4. **Element size.** Copy exactly `q_elem_size` bytes as 32-bit words and zero-pad beyond cmd[3]. The kernel copies `tx_ch.size` bytes from a 4-word array (acpm_mfd.c:22; acpm_ipc.c:761-763), which implies the value is 16 for this channel [inference]. Read it; do not hard-code it.
5. **Mailbox mask/IRQ.** INTMR0 bits for polling channels are set (masked) by Linux, and the reset or bootloader state is unknown. With pure polling of SRAM, only the doorbell (INTGR1, 0x40) and the INTCR0 clear (0x24) matter. INTSR0 (0x2c) bit 2 can serve as a "response pending" hint.
6. **Security/access.** The kernel touches these windows from EL1 non-secure without SMC (devm_ioremap only), so they should be NS-accessible from EL1 [inference; verify that a read of `FW+0x18` gives a small non-zero count and that `ipc_ch[2]` has a sane `q_len` and `q_elem_size`].
7. **Concurrency.** ACPM firmware also reads and writes these SRAM words. Use Device memory, put `dsb` between the data writes, the front update, and the doorbell, and poll with at least ~1-10 us spacing (the kernel uses udelay(1) and udelay(10)).
8. LDO4M and LDO25M are not always-on and not boot-on in DT. Expect them to be off at handoff unless the bootloader enabled them; read CTRL first (expect bit7 = 0).

## 5. Goodix Berlin-D

### f. Goodix Berlin-D SPI protocol

Source tree: `~/gen-pixel8/src/goodix_touch` (google-modules/touch/goodix_touch, android-gs-shusky-6.1-android15-qpr2).
All refs are `file:line` in that directory unless a path is given. "INFERENCE" marks things not stated in code.

DT `compatible = "goodix,brl-d"` -> `goodix_get_ic_type()` sets `IC_TYPE_BERLIN_D` (goodix_ts_utils.c:207-210).
Everything that is "not BERLIN_A" applies to BRL-D.

### f.1 SPI framing

Constants (goodix_brl_spi.c:26-36):
`SPI_TRANS_PREFIX_LEN 1`, `REGISTER_WIDTH 4`, `SPI_READ_DUMMY_LEN 4` (used only by Berlin-A),
`SPI_WRITE_FLAG 0xF0`, `SPI_READ_FLAG 0xF1`, prealloc buffers 4096 + prefix.

Read routine selection (goodix_brl_spi.c:355-360): BERLIN_A -> `goodix_spi_read_bra` (4 dummy bytes);
everything else, including BRL-D -> `goodix_spi_read` / `goodix_spi_read_fast` (**3 dummy bytes**).

**Read (BRL-D)** - one full-duplex transfer, CS held for the whole thing (goodix_brl_spi.c:120-197):
```
TX: F1 | A31..24 A23..16 A15..8 A7..0 | FF FF FF | (len bytes, driver sends 00)
RX: [8 bytes garbage]                              | data[0..len-1]
total = 8 + len   (buf_len = SPI_READ_PREFIX_LEN - 1 + len, :132)
data copied from rx_buf[8]  (:189)
```
- Address is 4 bytes, **big-endian** on the wire (:162-166). Dummy = `0xFF 0xFF 0xFF` (:167-169).
- The pad bytes after the dummies are 0x00 (tx_buf memset, :143).
- `goodix_spi_read_fast` (:205-262) is the same frame, but receives straight into `struct goodix_rx_package { u8 header[8]; u16 data[]; }` (goodix_ts_core.h:730-733), i.e. payload starts at byte 8.
- Berlin-A for contrast: 4 dummy bytes, payload at rx[9] (:87-96, :107).

**Write** (goodix_brl_spi.c:272-322):
```
TX: F0 | A31..24 A23..16 A15..8 A7..0 | data[0..len-1]      total = 5 + len
```
No dummy, no readback, single transfer.

**SPI controller setup** (goodix_brl_spi.c:333-335): `spi->mode = SPI_MODE_0` (CPOL=0, CPHA=0), `bits_per_word = 8`, `spi->rt = true`.
DT: `spi-max-frequency = 10 MHz`, `controller-data { samsung,spi-feedback-delay = 0; samsung,spi-chip-select-mode = 0; }` (dtbo_18.dts:4776-4779).

**DMA / 32-bit words (Android only)**: if the SPI controller node has `dmas` (`goog_check_spi_dma_enabled`, touch-common/goog_touch_interface.c:2426-2437), `dma_mode_enabled` is set (goodix_brl_spi.c:376-380). Then for transfers with `buf_len >= 64` the length is rounded up to a multiple of 4 (`ALIGN(buf_len, 4)`, :134-135, :217-218, :286-287) and `bits_per_word = 32` (:176-177, :245-246, :305-306). On Pixel 8 this is active: dtbo_18.dts fragment@98 (lines 4785-4793) adds `dma-mode; dmas = <&pdma1 0x12>, <&pdma1 0x13>; swap-mode = <1>;` to spi_20. INFERENCE: Exynos `swap-mode` byte-swaps the 32-bit words so the byte stream on the wire is unchanged; a bare-metal PIO driver using 8-bit words needs neither the padding nor the swap. Padding a read with extra trailing clock bytes is harmless.

**Max size / chunking**: none in the bus layer. Buffers > 4096+prefix are kmalloc'd on the fly (:61-80, :137-156); one `spi_transfer` per call. The only size limit visible is the Exynos FIFO (`samsung,spi-fifosize = <0x40>` = 64 bytes, vkb.dts:9276) which the Linux Exynos SPI driver handles; a bare-metal PIO loop must keep CS asserted across FIFO refills (INFERENCE: the frame must be one CS-low window since the address/dummy prefix is only sent once).

### f.2 Power-on / reset sequence

GPIO request at probe (goodix_ts_core.c:2081-2089): reset GPIO `GPIOF_OUT_INIT_LOW`, IRQ GPIO `GPIOF_IN`.
Pinctrl (dtbo_18.dts:4702-4723): gpn0-0 pud=0 (no pull), drv=0; gpp21-2 pud=0, pin-con-pdn=3, pud-pdn=0.

`brl_power_on(on=true)` (goodix_brl_hw.c:204-246), BRL-D path:
1. reset already low (from gpio request).
2. enable **iovdd** (DT `vdd` = LDO25M, 1.8 V) (:213-220)
3. `usleep_range(3000, 3100)` - **3 ms** (:221)
4. enable **avdd** (LDO4M, 3.3 V) (:222-229)
5. `usleep_range(15000, 15100)` - **15 ms** (:231)
6. reset GPIO **high** (:232)
7. `usleep_range(4000, 4100)` - **4 ms** (:233)
8. `brl_dev_confirm()` (:234) - result is ignored on Google's build (:235-240, deliberately skipped so FW recovery can run)
9. `brl_reset_after()` - returns 0 immediately for non-Berlin-A (:117-118)
10. `msleep(goodix_get_normal_reset_delay(cd))` = **100 ms** for BRL-D (`GOODIX_NORMAL_RESET_DELAY_MS_DEFAULT 100`, goodix_ts_core.h:72, :991-999; 150 ms is Berlin-B only)

**Dev confirm** (`brl_dev_confirm`, goodix_brl_hw.c:74-110; constants :35-36):
write 8 bytes of `0xAA` to `BOOTOPTION_ADDR 0x10000`, read 8 bytes back from 0x10000, success when equal;
up to 3 tries (`GOODIX_RETRY_3`), 5 ms between tries. (Berlin-A instead does an SPI-mode select at 0xC900; not BRL-D.)
INFERENCE: 0x10000 is also `HW_REG_CPU_RUN_FROM` in goodix_brl_fwupdate.c:43, so this write is probably the boot-option handshake as well as a bus check; replicate it exactly. It is also exposed as the "ping" op (goodix_brl_hw.c:2060).

**Hardware reset** (`brl_reset`, goodix_brl_hw.c:309-326): reset low, `usleep_range(2000, 2100)` (2 ms), reset high, then delay (callers pass 100 ms), then `brl_select_spi_mode` (no-op for BRL-D, :60-62). Resume from sleep on Pixel uses this reset, not the resume command (goodix_ts_core.c:2571-2579).

Power off (goodix_brl_hw.c:248-259): reset low, iovdd off, avdd off (no delays).

Order at probe/init (goodix_ts_core.c): power_on (:3097) -> later-init thread (:2931-2992): `read_version` (:2941) -> `get_ic_info` (:2948) -> config lookup (:2955) -> fw update check (:2972) -> `goodix_send_ic_config` (:2981; returns 0 immediately for use-one-binary, :2900-2901) -> `goodix_ts_stage2_init` (IRQ request at :2852, ESD start at :2781).

No separate wake-up handshake exists beyond dev-confirm.

### f.3 Registers

Fixed addresses for BRL-D (goodix_brl_hw.c:33-42 and elsewhere):

| Name | Addr | Ref |
|---|---|---|
| Boot option / dev confirm | `0x10000` | goodix_brl_hw.c:36 |
| FW version info | `0x10014` (Berlin-A: 0x1000C) | goodix_brl_hw.c:37-38 |
| IC info | `0x10070` (Berlin-A: 0x10068), max len 1024 | goodix_brl_hw.c:40-42 |
| Scan mode (read 1 byte) | `0x10219` | goodix_brl_hw.c:1530 |
| Feature status (palm/grip/...) | `0x1021A` | goodix_brl_hw.c:1600 |
| Status event data | `0x1021C` | goodix_ts_core.c:1936 |
| Config ID (fw update use) | `0x10076` | goodix_brl_fwupdate.c:55 |

Everything else (command, touch data, ESD) comes from IC info; **no hard-coded touch address in this driver** (e.g. no 0x10308 constant).

**FW version** (`brl_read_version`, goodix_brl_hw.c:667-715): read `sizeof(struct goodix_fw_version)` = 28 bytes from 0x10014, valid if U8 checksum ok (retry 3). Layout (goodix_ts_core.h:200-210, packed):
`rom_pid[6] @0, rom_vid[3] @6, rsv @9, patch_pid[8] @10, patch_vid[4] @18, rsv @22, sensor_id @23, reserved[2] @24, checksum u16 LE @26`.
"NOCODE" in rom_pid or patch_pid means no firmware in flash (goodix_brl_fwupdate.c:324-329).

**IC info** (`brl_get_ic_info`, goodix_brl_hw.c:913-976):
1. read 2 bytes at 0x10070 -> `length` (LE16); must be < 1024.
2. read `length` bytes at 0x10070 (the buffer includes the length field itself).
3. reject if all 0x00 / all 0xFF (`is_risk_data`, goodix_ts_utils.c:96-115) or U8 checksum bad.
4. retry 3 times, 5 ms apart; then require `cmd_addr`, `fw_buffer_addr`, `touch_data_addr` non-zero (:970-974).

Layout parsed by `convert_ic_info` (goodix_brl_hw.c:717-833); all multibyte fields LE; structs in goodix_ts_core.h:212-312 (packed, `#pragma pack(1)` :187/:325):
```
@0   u16 length
@2   version (16 B): info_customer_id, info_version_id, ic_die_id, ic_version_id,
                     u32 config_id, config_version, frame_data_customer_id,
                     frame_data_version_id, touch_data_customer_id,
                     touch_data_version_id, reserved[3]
@18  feature (10 B): u16 freqhop, calibration, gesture, side_touch, stylus
@28  param (VARIABLE):
       u8 drv_num, sen_num, button_num, force_num
       u8 active_scan_rate_num (n<=8);  u16 rate[n]
       u8 mutual_freq_num (n<=8);       u16 freq[n]
       u8 self_tx_freq_num (n<=8);      u16 freq[n]
       u8 self_rx_freq_num (n<=8);      u16 freq[n]
       u8 stylus_freq_num (n<=8);       u16 freq[n]
then misc (122 B, offsets relative to misc start):
   0 u32 cmd_addr          4 u16 cmd_max_len
   6 u32 cmd_reply_addr   10 u16 cmd_reply_len
  12 u32 fw_state_addr    16 u16 fw_state_len
  18 u32 fw_buffer_addr   22 u16 fw_buffer_max_len
  24 u32 frame_data_addr  28 u16 frame_data_head_len
  30 u16 fw_attr_len      32 u16 fw_log_len
  34 u8 pack_max_num      35 u8 pack_compress_version
  36 u16 stylus_struct_len 38 u16 mutual_struct_len
  40 u16 self_struct_len  42 u16 noise_struct_len
  44 u32 touch_data_addr  48 u16 touch_data_head_len
  50 u16 point_struct_len 52 u16 reserved1  54 u16 reserved2
  56..91 u32 x9: mutual_raw, mutual_diff, mutual_ref, self_raw, self_diff,
                 self_ref, iq_raw, iq_ref, im_raw
  92 u16 im_readata_len   94 u32 noise_rawdata_addr  98 u16 noise_rawdata_len
 100 u32 stylus_rawdata_addr 104 u16 stylus_rawdata_len
 106 u32 noise_data_addr 110 u32 esd_addr
 114 u32 auto_scan_cmd_addr 118 u32 auto_scan_info_addr
then other (20 B): u16 normalize_k_version, u32 irrigation_data_addr,
   u32 algo_debug_data_addr, u16 algo_debug_data_len, u32 update_sync_data_addr,
   u16 screen_max_x @+16, u16 screen_max_y @+18
last 2 bytes of the whole blob: U8 checksum (LE16)
```
The param block is variable-length, so misc must be located by walking the five counts (as convert_ic_info does). Minimum needed: `cmd_addr`, `touch_data_addr`, `point_struct_len`, `esd_addr`.

### f.4 Touch event format

IRQ: `goodix,irq-flags = 2` = falling edge (IRQF_TRIGGER_FALLING), threaded + ONESHOT (goodix_ts_core.c:1967-1974).

`brl_event_handler` (goodix_brl_hw.c:1198-1293): one `read_fast` from `misc.touch_data_addr` of `touch_frame_size` bytes. On Pixel that size includes the heatmap frame (goodix_ts_core.c:2651-2657, 2806-2816); **for touch only you need `8 + point_struct_len * N + 2`** (cf. the GT7986 case, goodix_ts_core.c:2809-2812: `touch_data_head_len + point_struct_len * GOODIX_MAX_TOUCH + 2`). GOODIX_MAX_TOUCH = 10 (goodix_ts_core.h:62).

**Header, 8 bytes** (`IRQ_EVENT_HEAD_LEN 8`, :1012; struct goodix_ts_touch_event_data, goodix_ts_core.h:672-692, bitfields LSB-first on arm64 GCC/Clang):
```
byte0: bit1 status_changed, bit3 fp_flag, bits7:4 type
       type nibble: 0x8 touch (GOODIX_TOUCH_EVENT 0x80>>4), 0x4 request (0x40),
                    0x2 gesture (0x20)   (:1017-1019, tested as type & (X>>4) :1262-1290)
byte1: int_count
byte2: bits3:0 touches (finger count), bit4 large_touch, bit5 hover_approach,
       bit6 edge_flag, bit7 reset_int
byte3: bit0 custom_coor_info_flag, bits7:4 clear_count1
byte4: reserved
byte5: bits7:4 clear_count2
byte6-7: checksum LE16 = (sum of bytes 0..5) & 0xFFFF
```
Validation: `type == 0` -> invalid (:1221-1224); header checked with `checksum_cmp(head, 8, U8_LE)` (:1226-1231), which also fails if all 8 bytes are 0x00 or 0xFF.

**Points** start at byte 8 (`event_data->data`). Each point is `misc.point_struct_len` bytes (driver define `BYTES_PER_POINT 14`, :1013; stylus 16 bytes, :1014). `goodix_parse_finger` (:1024-1041) and loop (:1139-1184):
```
+0  bits7:4 track id (tid = (b0>>4)&0x0F, must be < 10), bits3:0 point type
    (0x01 stylus hover, 0x03 stylus; others = finger; see goodix_parse_pen :1052)
+1  (unused by driver)
+2  u16 x  (LE)
+4  u16 y  (LE)
+6  u16 w  (LE)
--- only if point_struct_len > 8:
+8  u8  p (pressure)
+9  u16 major (LE)
+11 u16 minor (LE)
+13 s8  angle
```
NOTE: the driver's stylus check compares the header type nibble, not the per-point nibble (:1162-1166), so in practice every point is parsed as a finger.
Coordinates are reported unchanged as pixels (no swap/scale; goodix_ts_core.c:1656-1704), range 0..1079 x 0..2399 per DT.

**Point checksum**: after the N points, a 2-byte LE U8-sum over the point bytes: `checksum_cmp(data, N*point_struct_len + 2, U8_LE)` (:1179-1184).

Checksum algorithms (goodix_ts_utils.c:36-91):
- U8_LE: sum of bytes [0..size-3], &0xFFFF, compared with LE16 in last two bytes.
- U16_LE: sum of LE16 words over [0..size-5], compared with LE32 in last 4 bytes (used for config body / frame body).

**IRQ acknowledge**: `brl_after_event_handler` writes **one byte 0x00 to `misc.touch_data_addr`** (goodix_brl_hw.c:1295-1305). On Pixel it runs after reporting, from `goodix_ts_post_threadirq_func`, and only when the event was valid (`event_type != EVENT_INVALID`, goodix_ts_core.c:1925-1945). The same "write 0 then poll for bit 0x80 at byte 0" pattern is used for raw data (goodix_brl_hw.c:1327-1335, 1480-1487), which confirms byte 0 is the sync/flag byte. INFERENCE: without the clear the FW will not produce a new edge / will keep stale data; always ack after reading.

Request event (type 0x4) layout (goodix_ts_core.h:657-670): byte2 = request_type: 0x01 config, 0x02 ref err, 0x03 reset, 0x04 clock, 0x05 update, 0x10 pen freq hop (goodix_brl_hw.c:44-51). Host reaction (goodix_ts_core.c:1751-1773): config -> send config (no-op with one-binary), reset -> hw reset + 100 ms, update -> flash FW. A minimal driver can handle 0x03 by resetting and ignore others.

Status event (byte0 bit1): driver reads status struct from `0x1021C` (goodix_ts_core.c:1934-1937); optional.

### f.5 Firmware / config

- The IC runs from its **own flash**. FW "update" is ISP flashing: hold CPU (write `01 00` to 0x0002, read 0x2000), misctl clock `0x20700000` -> 0xD804, watchdog 0xD040 = 0, load ISP to RAM 0x23800, flash via cmd reg 0x12400 / buffer 0x12410 (goodix_brl_fwupdate.c:37-63, 120-131, 477-556). Not needed for normal operation.
- Update is attempted automatically at boot (`goodix_later_init_thread`, goodix_ts_core.c:2931-2972) with `UPDATE_MODE_BLOCK | UPDATE_MODE_SRC_REQUEST`; `UPDATE_MODE_FORCE` is added only if `read_version` or `get_ic_info` failed (:2941-2952). Without FORCE, `goodix_fw_version_compare` (goodix_brl_fwupdate.c:315-367) skips flashing when: rom/patch PID not "NOCODE", patch_pid == file fw_pid (8 B), patch_vid == file fw_vid (4 B), and (use-one-binary) `ic_info.version.config_id` == config id embedded in the file's config subsystem at flash addr `0x3E000` (bytes 30..33 of that subsystem, :270-283). Only on mismatch does it flash (goodix_brl_fwupdate.c:833-891).
- **Config**: with `goodix,use-one-binary` the config is part of the firmware image (flash 0x3E000) and **no config is sent at boot**: `goodix_get_config_proc` returns 1 (goodix_cfg_bin.c:349-352) and `goodix_send_ic_config` returns 0 immediately (goodix_ts_core.c:2900-2901). (The interactive config path - cmd 0x04/0x05/0x06 + write to fw_buffer_addr, goodix_brl_hw.c:464-563 - is not used on Pixel 8.)
- **Conclusion**: if Android has run on the phone (FW + config already flashed), power-on + reset (+ dev confirm + 100 ms) is sufficient for the IC to scan and report touches. INFERENCE (high confidence): nothing in the init path sends a "start scanning" command; the driver only reads version/ic_info and then enables the IRQ. A "NOCODE" version string or ic_info failure would indicate missing flash FW.

### f.6 Commands, sleep, ESD

**Command block** (`struct goodix_ts_cmd`, goodix_ts_core.h:410-423, 16 bytes): `buf[0] state, buf[1] ack, buf[2] len, buf[3] cmd, buf[4..13] data`.
`brl_send_cmd` (goodix_brl_hw.c:388-439):
- `state = ack = 0`; checksum = U8 sum of `buf[2 .. len-1]` (i.e. `len - 2` bytes: len, cmd, data), stored LE16 at `buf[len]`, `buf[len+1]` (goodix_append_checksum, goodix_ts_utils.c:36-60).
- write all 16 bytes to `misc.cmd_addr`; poll by reading 16 bytes from cmd_addr: `ack == 0x80` OK; `0x00` or `0x02` (busy) -> wait 1 ms and re-read; `0x03` overflow -> wait 10 ms then rewrite; others -> rewrite. 6 reads x 6 writes (`GOODIX_CMD_RETRY 6`, :380-387).
- `len` counts state+ack+len+cmd+data, i.e. `len = 4 + data_len` (e.g. cmd 0x90 with 1 data byte uses len 5).

Known commands:
| Cmd | len | data | Meaning | Ref |
|---|---|---|---|---|
| `0xC4` | 5 | `01` | sleep; raw write `00 00 05 C4 01 CA 00` (7 bytes) to cmd_addr, no ack poll | goodix_brl_hw.c:262-268 |
| `0xA7` | 4 | - | resume; raw `00 00 04 A7 AB 00` (unused on Pixel, reset instead) | :270-276, core.c:2576 |
| `0xA6` | 6 | `FF, mask` | gesture mode (mask 0x0F tap+FOD, 0x2F tap, 0x1F FOD, 0xFF none) | :278-307 |
| `0x00` | 4 | - | coordinate mode (back from rawdata) | :1516-1520 |
| `0x02` | 4 | - | rawdata mode (non-BRL-D path) | :1466-1467 |
| `0x90` | 5 | `81`/`82`/`00` | frame data raw/diff/off (BRL-D) | :1391-1430 |
| `0x9F` | 5 | scan mode | set scan mode (0 auto, 2 active, 3 idle) | :1544-1565 |
| `0xC6` | 5 | `0`=continuous on, `1` off | continuous report | :1567-1579 |
| `0xC9` | 5 | 1/0 | heatmap enable | :1582-1597 |
| `0xC7` | 6 | type, en | custom mode (0 palm, 3 grip) | :1601-1660 |
| `0x72` | 5 | 1/0 | screen protector mode | :1668-1681 |

No "switch to normal mode"/"screen on" command is needed after reset: FW boots into coordinate mode (INFERENCE from the init path, which sends none).

**ESD** (`brl_esd_check`, goodix_brl_hw.c:982-1010; worker goodix_ts_core.c:2312-2356): only if `misc.esd_addr != 0`; every 2 s (`2 * HZ`, :2355/:2373) read 1 byte at esd_addr; expect `0xFF` (FW writes it); then host writes `0xAA`. If not 0xFF -> full power cycle: reset low, regulators off, 5 ms, iovdd on, 3 ms, avdd on, 15 ms, reset high (:2329-2345). Skipped once after every IRQ (:1873) and on every hw reset (goodix_brl_hw.c:317). This is host-side liveness detection, not a heartbeat the IC requires (INFERENCE: FW keeps running if the host never writes 0xAA; optional for a minimal driver).

**Other Pixel-only items, not needed bare-metal**: DT `goog,tbn-enabled` + `tbn,mode = <2>` (AOC channel; dtbo_18.dts:4690-4694, touch-common/touch_bus_negotiator.h:19-22) - SPI bus arbitration with the AOC co-processor. INFERENCE: with no Linux/AOC firmware running, the AP owns the bus. `goog,offload-*`, heatmap, motion filter are GTI features.

### Minimal bare-metal sequence (derived)
1. Reset GPIO gpp21-2 output low; IRQ gpn0-0 input, no pull.
2. LDO25M (1.8 V) on, 3 ms, LDO4M (3.3 V) on, 15 ms, reset high, 4 ms.
3. Write `AA x8` to 0x10000 via `F0 00 01 00 00 AA..AA`; read 8 bytes via `F1 00 01 00 00 FF FF FF` + 8 clocks; compare (retry 3, 5 ms).
4. Wait 100 ms.
5. Read FW version (28 B @0x10014, check U8 checksum, not "NOCODE").
6. Read IC info (2 B then `length` B @0x10070, U8 checksum); take `touch_data_addr`, `point_struct_len`, `cmd_addr`, `esd_addr`.
7. On IRQ falling edge (or polling byte 0 at touch_data_addr for nonzero type): read `8 + 10*point_struct_len + 2` bytes from touch_data_addr; check header checksum; if type&0x8, parse `touches` points + checksum; then write `00` to touch_data_addr.
