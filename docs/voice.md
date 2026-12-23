# Talking to gen

Voice is gen's main input. A phone that generates what you need on demand
starts from what you want, and saying it is shorter than typing it. Where
gen has a microphone and a model that can hear, a button to talk is at the
bottom of every screen.

![gen listening](images/voice-listening.png)

```
tap on the button
  -> microphone on (mic.rs, gen-mic/1)
  -> where the speech begins and ends (speech.rs)
  -> the model's ears, while the user still speaks (llm/src/ears.rs)
  -> one line of text -> Intent::Spoken -> Generator, as if typed
```

- A tap turns the microphone on and the button red. The bars show how loud
  it is.
- 0.9 s of quiet ends the sentence, and so does a second tap on the bar. A
  tap anywhere else cancels it. If nobody speaks for 7 s gen gives up.
- What gen heard stays on the bar while the model answers, so a strange
  answer explains itself.
- One utterance is at most 30 s long.

## Whose voice, and who hears it

- **The microphone is not a Function.** There is no `mic#listen`, so neither
  the model nor a Cell can ask for sound, and there is no permission to
  grant by mistake. Only the user's tap on gen's own button opens it. The bar
  belongs to gen: surfaces get the screen above it and cannot draw there.
- **On only while you talk.** It opens on the tap and closes at the end of
  the sentence, before the model answers. There is no wake word.
- **The sound stays on the device** when gen's own model hears it. It is
  not stored, and is gone when the words are there. Only a device without a
  model of its own sends the utterance to the model on the host, if that one
  says it can hear (today only the fake model for tests does).
- **A voice never answers gen's prompts.** Permissions, contracts and
  registry offers take a tap: a voice may be anybody's, or a loudspeaker's.
  Speaking at such a prompt counts as asking for something else.

## The ears

Gemma 4 E2B, the model gen already runs ([llm.md](llm.md)), was trained to
hear. Its audio encoder turns sound into 25 vectors a second, which the
language model reads like tokens; gen asks it to write down what was said,
and then handles that line as text. So no second model for speech is needed,
only the encoder: 165 MB.

The encoder never looks ahead, so gen runs it while the user speaks. The
transcript has a memory of its own beside the conversation's: listening does
not make gen read its instructions again.

```sh
tools/fetch_model.py model.gguf
tools/ears.py model.gguf talk.gguf      # the model with its ears behind it
tools/qemu.py --local-model talk.gguf --mic /tmp/mic.sock --control tmp/ctl
```

`talk.gguf` goes wherever `model.gguf` went, the Pixel 8 included
(`tools/model_image.py`). gen accepts both; without ears there is no button.

How well it hears, on 12 short Japanese requests read by a synthetic voice,
half of them with noise added: 7 were written down right. The other five had
a wrong word or particle ("写真を撮って" became "写真の取って"). llama.cpp makes
nearly the same mistakes with the encoder's original 16-bit weights, so they
come from the model or the synthetic voice, not from gen's arithmetic or the
4-bit weights. Because a word may be wrong, the Generator tells a larger
model that the text was spoken. Real voices have not been measured yet.

## The link and `gen-mic/1`

The sound comes from a **sound source** on the other end of a link, as the
camera's frames do ([camera.md](camera.md)). The sources, and a checker for
them, live in [gen-mic](https://github.com/gen-mobile/gen-mic).

| Where gen runs | Link |
| --- | --- |
| QEMU | A virtio-console on a bus with exactly three ports (`virtio-serial-device,max_ports=3`); `tools/qemu.py --mic SOCKET` |
| Pixel 8 | The debug bridge's stream `localabstract:gen-mic` (`adb forward tcp:7003 localabstract:gen-mic`, then a gen-mic source connects to `tcp:127.0.0.1:7003`) |

One JSON line each way, one request at a time; every line carries the
request's `id`:

```
gen:    {"type": "hello", "protocol": "gen-mic/1"}
source: {"type": "hello", "protocol": "gen-mic/1", "source": "name"}
gen:    {"type": "start", "rate": 16000}
source: {"type": "started"}                     (the microphone is on)
gen:    {"type": "read"}
source: {"type": "sound", "format": "s16le", "data": "<base64, mono>", "over": false}
gen:    {"type": "stop"}
source: {"type": "stopped"}                     (the microphone is off)
source: {"type": "error", "error": "text"}      (for any request it cannot answer)
```

gen asks for sound when it is ready for more, so a slow device loses none:
the source keeps what gen has not asked for. `over` says that nothing follows
(the end of a recording). A source also turns its microphone off when the
link closes.

## Checks

| What | How |
| --- | --- |
| Where an utterance begins and ends, however the sound is cut up; clicks and a noisy room are not speech; tidying the text | host tests in `verify/` (`speech_tests`) |
| A sound source speaks `gen-mic/1` and turns the microphone off | gen-mic's `tools/mic_check.py` |
| Tap, microphone on, off, heard, screen | gen-mic's `tests/run_tests.py --gen ../gen`: gen on QEMU with the fake model |
| The ears alone, on recordings | `cargo run --release --example listen -- MODEL.gguf EARS.gguf 4 a.wav` in `llm/` (`tools/ears.py --ears` writes `EARS.gguf`) |

## Not done yet

- **The Pixel 8's own microphones.** They are probably wired to a separate
  processor (the "always-on compute" block), for which gen has no driver.
  Until then a computer's microphone stands in, over the debug bridge.
- Trying it on the phone, and with real voices.
- Answering by voice.
