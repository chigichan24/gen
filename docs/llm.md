# The model on the device

gen can run its own language model, on its own cores, with no computer and
no network behind it. It is one more backend behind the
[Generator](concepts.md#generator)'s model interface; the bridge to a
larger model on a computer stays, and is still what writes Cells.

```
user's Intent
  -> Generator (generator.rs)
       -> system prompt for sketches (sketch.rs), conversation
            -> Local (local_model.rs) -> gen-llm (llm/), on every core
       <- "# Shopping\n- [ ] milk" or "@clock#now {}"
       <- expanded to A2UI / callFunction (sketch.rs)
  -> the same checks, permissions and renderer as for any model
```

## The model

**Gemma 4 E2B**, the version trained for 4-bit weights (`Q4_0`), 2.6 GB.
Of the small models tried it wrote gen's screens best, and it suits a phone:

- half of the weights are a table that is only looked up, so each token
  costs about as much as in a model half the size;
- only the first 15 of its 35 layers remember anything, so reading a prompt
  stops there;
- most layers look back 512 tokens, so the memory it needs beside the
  weights is a few hundred MB.

It can also hear: `tools/ears.py` adds its audio encoder, and then gen takes
speech ([voice.md](voice.md)).

`tools/fetch_model.py` downloads it and checks its SHA-256. The weights are
Google's, under their own terms; gen's repository does not contain them.

## Sketches

A2UI is JSON with ids that refer to each other. A model of this size does
not write it reliably, and a screen takes hundreds of tokens. So it writes a
**sketch**, a few lines of Markdown, and gen makes the A2UI:

```
# Push-ups
3
[+1](add count=3)
```

A Function call is one line, `@package#name {"key": value}`. Everything
behind `sketch.rs` sees ordinary A2UI and `callFunction`, so catalogs,
permissions and tests do not depend on which model wrote the screen. The
screen is drawn while it is being written, line by line.

![A shopping list the local model wrote](images/local-model-shopping.png)

*"買い物リストを作って", written by gen's own model in QEMU.*

What the sketch cannot say, the small model cannot draw: images, text
fields, and layouts beyond rows of buttons.

### How well it does

Three sets of short requests in five languages, answered through llama.cpp
with gen's prompt and graded by a pattern (and by eye where the pattern was
too kind):

| Set | First prompt that was tried on it | Now |
| --- | --- | --- |
| 16 cases the prompt was written with | 11 | 15 |
| 14 more | 8 | 12 |
| 14 more | 9 | 11 |

The prompt was changed after looking at each set, so "now" flatters it;
expect something like the 8 and 9 of 14 on requests it has not met, and
better on taps, which were most of the failures. It still answers from
memory where it should call a Function (a BMI, the weekday of a date), and
does not try a Function it was not told about (taking a photo).

## The runtime

`llm/` (the crate `gen-llm`) reads GGUF and runs this one architecture. It
is `no_std`, allocates nothing while computing, and takes the cores as a
trait, so the same code runs in the kernel and on a computer:

```sh
cd llm
cargo run --release --target aarch64-apple-darwin --example run -- MODEL.gguf 4 SYSTEM.txt "日本の首都は？"
```

- Matrix products use `SDOT`, or `SMMLA` where the core has it, which reads
  prompts about 1.4 times as fast. Both are chosen at run time, and a test
  compares every path with plain arithmetic.
- It agrees with llama.cpp as well as llama.cpp agrees with itself. On two
  prompts the token ids are identical, and the log probabilities of the
  likeliest tokens differ by up to 0.2 and 0.5, as they do between
  llama.cpp's own settings (`-ub 32`, `--no-repack`): activations are rounded
  to 8 bits on the way. Against the same arithmetic without that rounding,
  gen's error on the shorter prompt lies inside the range of llama.cpp's.
  Small differences can still tip a close choice: 5 of 8 replies were the
  same to the letter. `GEN_TOP=1` prints the numbers.
- gen always takes the likeliest token: the same request gives the same
  screen.
- The part of a prompt that was already read is not read again. gen reads
  the system prompt at boot, and a conversation only grows at its end.

On the other cores the kernel runs only this arithmetic (`smp.rs`); they
have no heap and touch nothing but the weights and the model's memory.

| | Reads | Writes |
| --- | --- | --- |
| Apple M4, 4 cores | 207–225 tokens/s | 29 tokens/s |
| Apple M4, 1 core | 78 tokens/s | 13 tokens/s |
| Pixel 8, 5 cores (Cortex-X3 at 2.0 GHz, four A715 at 1.8 GHz) | 77 tokens/s | 9.5 tokens/s |
| Pixel 8, at the bootloader's clocks | 51 tokens/s | 2.2 tokens/s |

On the Pixel 8 a shopping list takes 4.6 s, its first word 0.2 s. From
`fastboot boot` to a model that has read its instructions it takes 45 s: 2 s
to read the weights, 3 s to check them, 20 s for the instructions.

## Where the weights are

The weights live in the high RAM that an Android guest would otherwise have
(`isolation::GUEST_HIGH_START`), so for now gen runs either a guest or its
own model.

At boot gen copies them from storage. `tools/model_image.py` writes a header
with the SHA-256 of each 64 MiB of the file, and gen knows the SHA-256 of the
header (`local_model.rs`, `DIGESTS`): it runs these weights and no others, and
says so if a byte differs. On the Pixel 8 they are in the last 4 GiB of
`userdata`, far behind the Android guest's disk at its start.

```sh
tools/fetch_model.py model.gguf

# QEMU, from a disk as on the phone (slow: every instruction is emulated)
tools/model_image.py model.gguf --out model.disk
tools/qemu.py --model-disk model.disk --control tmp/ctl

# QEMU, straight into RAM
tools/qemu.py --local-model model.gguf --control tmp/ctl

# Pixel 8: the last 4 GiB of userdata, nothing else (the size in blocks is
# this phone's; `adb shell ufs gpt` or `fastboot getvar partition-size:userdata`)
tools/model_image.py model.gguf --partition-blocks 28746261 --out model.simg
fastboot flash userdata model.simg
```

Reading, checking and warming up happen in steps of about 200 ms while the
shell is idle, so the screen and the debug bridge work from the start; a
request that comes earlier waits for the rest.

| Boot argument | |
| --- | --- |
| `gen.model=host` | leave the model off |
| `gen.model=later` | load it only on `adb shell model load` |
| `gen.clocks=boot` | on the Pixel 8, compute at the clocks the bootloader left |
| `gen.utc_offset=540` | minutes from UTC, for `clock#now` |

On the Pixel 8 gen raises the clocks of memory and cores while the model
computes and puts them back afterwards (`zuma::Fast`): the bootloader leaves
memory at its lowest rate, and each token reads more than a gigabyte.

## What goes where

| | Local model | Model on the host |
| --- | --- | --- |
| Screens, Function calls | yes | when there is no local model |
| Speech to text ([voice.md](voice.md)) | yes, if it has its ears; the sound stays on the device | when there is no local model |
| Proposals from notifications ([anticipation.md](anticipation.md)) | yes, they stay on the device | when there is no local model |
| Cells and proofs | no | if one is connected |

Without a host, a Function that does not exist yet cannot be built, and gen
says so.
