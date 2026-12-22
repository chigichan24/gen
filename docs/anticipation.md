# Anticipation: Intents before the user asks

Until now every change in gen started with an Intent the user typed or
tapped. Anticipation adds the other direction: gen notices something, works
out what the user is likely to want because of it, and **offers** that
Intent. The user still decides; gen only saves them from having to say it.

> **The idea:** an Intent does not have to come from the user's words. It
> can be read from what reaches the user: their notifications and mail
> today, and further on, the state of the user themselves.

## How far it can go

The sources form a ladder. Each step reads something more personal, so
each step comes with stricter rules (see [Rules](#rules)).

| Step | What gen reads | Examples of what it could propose | State |
| --- | --- | --- | --- |
| 0 | What the user types or taps | (the Intent itself) | done |
| 1 | What reaches the user: notifications, then mail, messages, calendar | "Make a shopping list" when the fridge says milk is low; "Add the dinner to my calendar" when a friend proposes a time | **notifications done**; the rest planned |
| 2 | What is around the user: time, place, motion, camera, microphone | "Show my train home" at the usual hour at the office | planned |
| 3 | The user themselves: heart rate and its variability, sleep, skin temperature, gaze, later EEG and other brain-computer interfaces | "Move today's 9:00 meeting?" after a short night; "Take a break?" when stress stays high | idea |

At step 3 the device reads the user's own body, the human "system", not
the data of their apps. This is where anticipation becomes most useful and
most dangerous, and why the rules below exist from the first step.

## Rules

These hold for every source, from notifications to biosignals. The ones
marked *enforced* are in the code today.

1. **The user holds every source.** Each source is a package of kind
   `Sensor` (`permission::SENSORS`). Nothing reads it, not the model, not a
   Cell, not gen's own anticipation, before the user allowed it on gen's
   own prompt, and anyone may revoke it. *Enforced* by
   `function::Registry::call`; conformance suite `notifications`.
2. **Propose, never act.** The anticipation request gives the model no
   Functions, and its answer is data, not A2UI: gen draws the proposals
   itself on its system surface (`gen.system`), which the model cannot draw
   on. Nothing runs until the user taps a proposal. *Enforced*:
   `Generator::anticipate`, `tools/anticipation_check.py` ("nothing runs on
   its own").
3. **What you tap is what is sent.** A tap sends the proposal's own text,
   exactly as shown, as the user's Intent; it then goes through the same
   Generator, permission prompts and contracts as typed text. The signal's
   words never reach the conversation, so a notification written to
   steer the model can at most produce a proposal the user reads and
   declines. *Enforced*: `anticipate::accepted`, verify test
   `a_tap_sends_only_the_proposal`.
4. **Grounded or dropped.** Each proposal names the signals it comes from;
   one that names none gen gave is dropped. At most three, each at most 80
   characters on one line. *Enforced*: `anticipate::parse`, `verify/` tests.
5. **Quiet by default.** No proposal is the usual answer: the prompt tells
   the model most notifications call for nothing, and gen draws nothing
   when nothing comes back. gen asks to read notifications once per boot;
   "Don't allow" is remembered. *Enforced*.
6. **Each signal is read once.** Anticipation reads only what came in
   since it last looked; if the model could not be reached, the same
   notifications are tried again 30 seconds later instead of being lost.
   *Enforced*: `signals::considered`, `signals::reconsider`.
7. **The closer to the body, the closer to the device.** Today signals go
   to whichever model backend gen uses, and the prompt says so. Step 2
   signals should go only to an on-device model, and step 3 signals must
   not leave the device at all, not even to a registry. The on-device
   model exists ([llm.md](llm.md)) and proposals stay with it when it is
   there; refusing to use any other for these signals is *planned*.
8. **States, not streams.** Raw biosignals are reduced on the device to a
   few named states ("slept 4 h", "heart rate high for 10 min while still")
   before any model sees them. The reducer is a Cell, ideally a proved one,
   so what leaves the sensor is exactly what the user agreed to.
   *Planned*.

## How it works now

```
app ──notify──▶ inbox (signals.rs) ──notifications#list──▶ Generator::anticipate
                                     (permission check)        │
                                                               ▼
                         model, own short prompt, no Functions (anticipate.rs)
                                                               │ {"proposals": [...]}
                                                               ▼
                              gen.system surface: proposals, "Not now"
                                                               │ tap
                                                               ▼
                       Intent, as typed by the user ──▶ Generator as usual
```

- **Signals** (`kernel/src/signals.rs`): an inbox of the 16 newest
  notifications, each one line (control characters become spaces), the app
  name at most 40 characters and the text at most 200. The only way in is
  the device Function `notifications#list` (`since`: only newer ids), so
  the model may also read notifications when the user asks ("通知を見せて"),
  under the same permission.
- **Anticipation** (`kernel/src/anticipate.rs`, `Generator::anticipate`):
  when the shell is idle and a notification is new, gen first checks the
  permission. If nobody asked yet, it shows the prompt "通知を読んでよいですか?"
  and remembers why it asked; after "Allow" or "Only this time" it reads
  and proposes, after "Don't allow" it stays quiet. With the permission it
  reads the new notifications through `notifications#list`, sends them to
  the model with its own system prompt (one request, outside the
  conversation history) and shows what holds up.
- **Proposals screen**: each proposal is a button with the Intent's text
  and a caption saying why; then "gen suggests these from your
  notifications. Nothing runs until you tap one." and "Not now". Typing
  instead of tapping closes it and is handled as usual.
- **Where notifications come from**: the debug bridge, `adb shell notify
  APP TEXT`, on QEMU and on the phone; and the external provider's apps,
  through the optional `notifications` request of `gen-provider/1`
  ([providers.md](providers.md#notifications-optional)). In the Android
  guest the bridge reads them from Android's notification service, so
  real apps feed anticipation.

## Trying it

```sh
cargo build --manifest-path kernel/Cargo.toml
tools/qemu.py --model fake --bridge 5555 --interactive &
adb connect 127.0.0.1:5555
adb shell notify 冷蔵庫 牛乳が残りわずかです   # gen asks to read notifications
adb shell input tap 180 178                   # Allow: gen proposes 買い物リストを作って
adb shell input tap 180 78                    # the proposal runs, as if typed
```

The fake model proposes a shopping list for notifications about milk or
buying something, a photo when one is asked for, and nothing otherwise.

Checks: `tools/anticipation_check.py` (the flow above, "Not now", and
"Don't allow" on a fresh boot, an app's notification through the stub
provider), `tools/provider_check.py` (the provider's side), `cargo test` in `verify/` (proposal
parsing), and `tools/conformance.py -k notifications` (who may read the
inbox).

## Next steps

1. **Android apps' notifications on the Pixel 8**: works. An app in the
   Android guest posts a notification (`cmd notification post`), gen
   gets it about 5 s later, asks, and proposes about 2 s after "Allow".
2. **Mail and calendar** as their own sources (their own packages and
   permissions), through an app's AppFunctions or a connector.
3. **Learning from "Not now"**, kept on the device: what the user declines
   lowers what is proposed for that app.
4. **Only the on-device model** ([llm.md](llm.md)) for step 2 and 3 signals (rule 7).
5. **Body signals**: a heart-rate source over Bluetooth LE (the standard
   Heart Rate profile) reduced by a proved Cell to named states (rule 8).
6. **A proof of rule 2**: a Kani harness that the anticipation path can
   reach no Function but `notifications#list`.
