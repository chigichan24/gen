# External providers: calling the AppFunctions of existing apps

gen generates what is needed when it is needed. Some of what a user needs
already exists, though: the AppFunctions of Android apps they already use.
An **external provider** lets gen call those, so a function fault becomes
"call it if it exists, generate it if it does not".

The provider is optional and lives outside gen. gen holds only the hook and
the protocol defined here; the Android side (the guest, the bridge that calls
AppFunctions, and their build) lives in
[gen-AppFunctions](https://github.com/chigichan24/gen-AppFunctions). Without
a provider, gen behaves exactly as it does today.

## What changes and what does not

| | Without a provider | With a provider |
| --- | --- | --- |
| How a Function is called | By id, through the registry | The same. An app's AppFunction is a Function whose implementation is "external" |
| A call to a missing Function | Function fault: a Cell is generated | The same, but Functions an app provides are no longer missing |
| Grants, catalogs, user activation | Apply to every Function | Apply to app Functions too: a Cell reaches one only if granted |
| What gen trusts | Its kernel, Kani-checked isolation, Lean proofs for proved Cells | Also the provider's isolation. An app's code cannot be proved; it is trusted only as far as the guest is isolated |
| Size of gen | Minimal | Unchanged. The guest is large, but it is not part of gen |

## Shape

```
          gen (this repository)                       gen-AppFunctions
 +------------------------------------+      +-------------------------------+
 | Generator, Cells                   |      | bridge                        |
 |      | call by id                  |      |   gen-provider/1 <-> Android  |
 | Function registry                  |      |   AppFunctions (list, execute)|
 |   Device | Cell | ProvedCell |     |      |                               |
 |   External --> provider.rs --------+------+-> Android guest: ART, Binder, |
 |                 gen-provider/1     | link |   AppSearch, installed APKs   |
 +------------------------------------+      +-------------------------------+
```

The link is a second virtio-console today. Where the other end runs changes
in stages; the protocol does not:

1. **Now: a process on the host.** QEMU connects the second console to a
   Unix socket. `tools/provider_stub.py` (a fake notes app, for tests) or the
   bridge from gen-AppFunctions listens on it. The first real bridge drives
   an Android emulator with `cmd app_function list-app-functions` and
   `execute-app-function`
   ([adb interaction testing](https://developer.android.com/agents/skills/device-ai/appfunctions/references/adb-interaction-testing)),
   so it needs no app of its own.
2. **Next: a bridge inside the guest.** A service in the Android guest that
   calls `AppFunctionManager` directly, holding the permission to execute
   AppFunctions, and answers over the same link.
3. **Later: the guest under gen.** gen's kernel gains an EL2 hypervisor,
   like Android's own AVF and pKVM, and runs the Android guest as a
   protected VM. The link becomes a virtqueue between gen and the guest. gen
   then needs nothing from a host, and the guest can reach nothing in gen
   except this link.

Stage 3 is under way ([hypervisor.md](hypervisor.md)): gen's hypervisor
runs a Linux guest whose provider answers over a virtio console and passes
the `providers` suite. The Android guest is next. The protocol has not
changed; the only difference is at the start: a guest needs time to boot,
so gen repeats `hello` until the guest's boot deadline (60 s).

## Protocol: gen-provider/1

Framing is the same as gen's host link: UTF-8 JSON, one object per line,
each way. gen sends one request at a time and waits for its reply. Every
request carries an integer `id`; the reply carries the same `id`, and gen
ignores lines with any other `id`.

### hello

```json
{"id": 1, "type": "hello", "protocol": "gen-provider/1"}
{"id": 1, "type": "hello", "protocol": "gen-provider/1", "provider": "android-emulator"}
```

gen sends this first, at boot. If the reply does not come within 2 seconds,
or names another protocol, gen ignores the link for the rest of the boot.
`provider` is a name for logs.

### list

```json
{"id": 2, "type": "list"}
{"id": 2, "type": "list", "packages": [
  {"packageName": "com.example.notes", "document": {"appfunction": [ ... ]}}
]}
```

One entry per app. `document` is the app's AppFunctions metadata in the
JSON form of `app_functions_v2.xml` that gen already uses
([compatibility.md](compatibility.md#appfunctions-levels-f1-f2)): the same
element names, a repeated element as an array, every text value a string.
gen checks it as strictly as any metadata, and skips a package whose
document it does not accept. The reply is due within 10 seconds.

### execute

```json
{"id": 3, "type": "execute", "request": {
  "targetPackageName": "com.example.notes",
  "functionIdentifier": "com.example.notes.NoteFunctions#createNote",
  "parameters": {"title": "groceries"}}}
{"id": 3, "type": "execute", "response": {"androidAppfunctionsReturnValue": {"id": 1, "title": "groceries"}}}
{"id": 3, "type": "execute", "response": {"errorCode": 1500, "errorMessage": "no note 9"}}
```

`request` is an `ExecuteAppFunctionRequest` and `response` an
`ExecuteAppFunctionResponse`, in the same JSON shapes gen's conformance
cases use. A failure of the app is an `AppFunctionException`: its
`errorCode` reaches the caller unchanged. The reply is due within 30
seconds (120 for a provider in a guest under gen's hypervisor, whose
first call of an app starts that app on an emulated CPU).

### error

```json
{"id": 4, "type": "error", "error": "the guest is not running"}
```

The request itself could not be handled. This is not an app's failure: gen
reports it to the caller as `ERROR_APP_UNKNOWN_ERROR` (3000), as it does a
missing or malformed reply. An unknown request type must be answered with
`error`, so later versions can add requests.

### Versions

The version is in the hello. A provider answers only versions it speaks;
anything that changes the meaning of a message gets a new version.

## How gen uses it

- **Registration.** At boot, after its device Functions, gen attaches the
  provider and registers each listed AppFunction as a Function: id as
  `AppFunctionMetadata.id`, `description` as instructions, parameters and
  return type mapped to gen's types, `enabledByDefault` as the enabled flag.
  An app's Functions are listed again on every boot and never stored.
- **Packages.** gen's own Functions belong to the package `gen`; an app's
  belong to its package. A provider may not use the package `gen`, and an
  app Function whose id gen already has is skipped: what gen holds is never
  replaced from outside. `ExecuteAppFunctionRequest` routes by package, so an
  app's Function cannot be reached under another package.
- **What the model reads.** The Function list in the model's prompt gives
  each Function's arguments with their types, from the app's metadata:
  `- com.example.notes.NoteFunctions#createNote(title: string (The note's
  title)): Create a note with a title. Returns {id: int, title: string}.`
  Object, list, enum and shared (referenced) types are written out, and a
  name ending in `?` is optional. Without this a model has only the
  description and guesses the argument names.
- **Calls.** The Generator and Cells call an app's Function by id like any
  other. A disabled one fails with `ERROR_DISABLED` without reaching the
  app. Argument checks are the app's.
- **Export.** gen describes only its own Functions as AppFunctions; an
  app's stay the app's.

The code is `kernel/src/provider.rs`.

## Trust

An app's code is neither generated by gen nor proved. gen trusts it no
further than this:

- The provider is untrusted input. Its metadata is checked like any
  imported metadata, every reply is checked for shape, and every request has
  a deadline, so a provider that stops answering costs a timeout, not a hang.
- An app has no privilege until the user gives it one. Its Functions run
  only after the user allows its package on a prompt gen draws itself
  (Allow, Only this time, Don't allow), and the user or the model can revoke
  that at any time, with effect on the next call. Until then every caller
  gets a denial: the model `DENIED`, a Cell `ERR_DENIED`, an outside
  AppFunctions caller `ERROR_DENIED` (1000). The design follows GrapheneOS's
  sandboxed Google Play; see [prior-art.md](prior-art.md) A6 and A7.
- On top of that, a Cell reaches an app's Function only if it was granted
  it. Grants are what the model asked for; permissions are what the user
  allows, and the first never exceeds the second.
- What the app does inside the guest is bounded by the guest's isolation,
  not by gen. In stage 1 that is whatever separates the emulator from the
  host; in stage 3 it is gen's own hypervisor.

_Open:_ asking again before each call of a Function whose `behaviorHints`
say `isDestructive`, even for an allowed app; scoping what an app receives
to items the user picks (prior-art.md D9); and which apps the provider
exposes at all.

## How it is checked

All of this runs in `tools/conformance.py`, on every push:

| Suite | What it checks |
| --- | --- |
| `providers` | gen against the stub provider: registration, results, error codes passed through, disabled Functions, routing by package, no export, no replacement of gen's Functions. Two cases boot with no provider link and with a provider that never answers, and check that gen goes on alone |
| `provider-protocol` | `tools/provider_check.py` against the stub provider |
| `permissions` | The user's permissions over the stub app: denied before the user's yes, allow then revoke, only this time, taps on other surfaces, model messages that touch gen's surfaces, and a Cell granted an app Function |
| `appfunctions-describe` | Every androidx golden metadata file described for the model: one line per Function, recursive types cut off |

`tools/provider_check.py` checks any provider's side of the protocol
without booting gen: the hello, the shape of the list and of every reply,
`ERROR_FUNCTION_NOT_FOUND` for a missing Function, `ERROR_INVALID_ARGUMENT`
for a Function called without its required parameters, and `error` for an
unknown request. It never calls a Function in a way that could succeed, so
it is safe to run against real apps. gen-AppFunctions runs it against its
bridge.

```sh
tools/conformance.py -k provider                # gen's side, with the stub
tools/provider_check.py --socket /tmp/p.sock    # a provider's side
tools/qemu.py --model fake --provider stub      # run gen with the stub
```

## Later

- The bridge in gen-AppFunctions, against an Android emulator (stage 1).
- `searchAppFunctions`-style discovery over gen's and apps' Functions
  together (level F3 in [compatibility.md](compatibility.md)).
- Ask before destructive app Functions (see Trust).
- Stages 2 and 3 above.
