# Android compatibility and how gen checks it

gen is not Android, and its core does not run APKs. "Compatible with
Android" means something narrower and checkable: **the two interfaces gen
adopted from the Android world behave the way Android's own implementations
say they should.** Anything an Android agent or app sees through those
interfaces should look the same on gen.

Existing apps can still be used: an optional external provider runs them in
an isolated Android guest, outside gen, and gen calls their AppFunctions
through the same interface as its own Functions. That is level P below, and
[providers.md](providers.md) describes it.

This document defines that compatibility, level by level, and describes the
conformance harness that checks it on every push.

## What "compatible" means

| Level | Interface | gen is compatible when | Checked by |
| --- | --- | --- | --- |
| A1 | A2UI messages | The renderer processes A2UI 1.0 messages into the same surface state, and rejects the same messages with the same error category, as the reference SDKs | The upstream A2UI conformance suites (`conformance/core/*.yaml`, eight files) |
| A2 | A2UI events | Every message gen sends to an agent (`action`, `error`) validates against `renderer_to_agent.json` | _Planned_ |
| F1 | AppFunctions metadata | gen reads and writes AppFunctions metadata (the content of `app_functions_v2.xml`) without loss | Round trip of every golden file from the androidx AppFunctions compiler |
| F2 | AppFunctions execution | Executing a Function returns what `ExecuteAppFunctionResponse` would hold, and fails with the same `AppFunctionException` error codes | gen's own cases in `conformance/cases/`, written from the androidx sources |
| F3 | AppFunctions discovery | An agent can search gen's Functions the way `AppFunctionManager.searchAppFunctions` does | _Planned_ |
| P | AppFunctions of existing apps | Through an external provider, an app's AppFunctions are listed, called and fail exactly as the app answers, routed by package; gen goes on alone without a provider | `providers` suite against the stub provider, and `provider-protocol` for providers themselves ([providers.md](providers.md)) |
| I | Intents, Activities, running APKs in gen | Not a goal. gen generates what an app would have done; an app's AppFunctions are reached through level P, never by running the app in gen's core | none |

A level is never "done": each has a pass count against a fixed upstream
corpus, and the count may only go up.

### A2UI (levels A1, A2)

A2UI publishes a language-neutral conformance suite at
[google/A2UI `conformance/`](https://github.com/google/A2UI/tree/main/conformance),
which every official SDK (Python, TypeScript, Dart, Swift) runs. gen runs the
same YAML cases against its own renderer, inside the kernel. A case sends
messages, then checks which surfaces exist, their components, their data
model, or that an error was raised.

The renderer checks components against the published Basic Catalog and
common types (JSON Schema, vendored in `kernel/spec/a2ui/` and embedded in
the kernel), checks composition rules, references, cycles, depth and data
model pointers, and reports failures with the reference SDKs' categories
(`ValidationError`, `IntegrityError`, `CatalogError`, `RecursionError`,
`DataError`). The harness sets up catalogs and validation modes the way the
Python reference harness does, and grades an expected error by category
(with the same category hierarchy) and message.

Known gaps:

- gen speaks A2UI 1.0 only. The case that sends a v0.9.1 message fails.
- `validation_result.yaml` needs the client-side function evaluator
  (`checks`, `and`/`or`/`not`, ...) that computes `isValid`. gen does not
  evaluate functions yet, so all seven cases fail.
- Components are compared as the JSON the renderer holds. The reference
  SDKs compare resolved properties; the two agree for literal values.

#### Held-out suites

A harness that is tuned on the cases it is graded by can pass them without
being right. To guard against that, the suites were added in batches, and
each new batch was first run before any code was changed for it:

| Batch | Suites | First blind run | After fixes |
| --- | --- | --- | --- |
| Tuned on | `message_processor_v1_0` | 35/78 | 78/79 |
| Held out 1 | `validator_v1_0`, `error_responses` | 25/50, 16/23 (two kernel hangs on deep JSON) | 50/50, 24/24 |
| Held out 2 | `composition_constraints`, `reserved_keys`, `data_model_pointers`, `data_deletion`, `validation_result` | 10/41 | 34/41 |

New suites from upstream should be added the same way: vendor them, run once
and record the blind score here, then fix.

### AppFunctions (levels F1, F2)

Android AppFunctions has no conformance suite, so gen uses the closest
thing to a specification that is machine-readable:

- **Metadata.** The androidx compiler turns annotated Kotlin into an
  `app_functions_v2.xml` file that ships in the APK; the platform indexes it
  into AppSearch. Its tests keep golden outputs in
  `appfunctions-compiler/src/test/test-data/output/xml/`. gen imports each
  golden file into its own typed model of the metadata, exports it again, and
  checks that nothing was lost or added. The model rejects any field it does
  not know, so a new field in Android shows up as a failing case.
- **Execution.** `ExecuteAppFunctionRequest` carries a target package, a
  function identifier and parameters; `ExecuteAppFunctionResponse` carries the
  result under the property `androidAppfunctionsReturnValue`; failures are an
  `AppFunctionException` with a numeric error code. gen's cases call its own
  Functions and check the same shape and codes.

#### How gen maps onto AppFunctions

| AppFunctions | gen |
| --- | --- |
| `AppFunctionMetadata.id` (`com.example.Notes#create`) | Function id (`notes#create`), used as-is |
| `packageName` | `gen` for gen's own Functions; the app's package for an external provider's (level P). _Guess:_ a package per Cell may fit better later |
| `description` | Function `instructions` |
| `enabledByDefault` | Function `enabled` |
| `parameters[].dataTypeMetadata.type` | `Type`: String 8, Int 7, Bool 1, Object 3 |
| `response.valueType` | Function `returns` |
| `ERROR_INVALID_ARGUMENT` (1001) | `Error::InvalidArgument` |
| `ERROR_DISABLED` (1002) | `Error::Disabled` |
| `ERROR_FUNCTION_NOT_FOUND` (1003) | `Error::NotFound`, when no Cell can be generated |
| `ERROR_APP_UNKNOWN_ERROR` (3000) | `Error::Cell` (the Cell behind the Function failed), or a provider that failed or did not answer |
| Any code from an app (level P) | `Error::App`, passed on unchanged |

The XML file is a packaging detail, so the harness converts it to JSON with
the same element names (repeated elements become arrays, text stays a
string) and gen works on that JSON. The conversion is mechanical and lives in
`tools/conformance.py`.

Metadata imported from Android describes a Function without implementing it.
gen keeps it in its AppFunctions index; calling it is a function fault, so the
Generator writes the Cell. This is how an existing Android app's AppFunctions
can be "installed" on gen as declarations only.

## The harness

```
 host: tools/conformance.py                     QEMU: kernel built with
                                                --features conformance
 upstream cases ──┐                             
 gen cases ───────┼─> one case at a time ──────> conformance::run
                  │   over virtio-console         ├─ a2ui.process
 expected         │                               ├─ appfunctions.roundtrip
 failures ───> grade <── result ─────────────────┘  └─ appfunctions.execute
                  │
          report, exit status
```

- The kernel is built with the `conformance` Cargo feature. It boots as usual
  up to the Function registry, then asks the host for cases over the same
  virtio-console link the model backend uses, runs each one, sends back what
  it observed, and exits QEMU. It never grades anything itself.
- `tools/conformance.py` loads the cases, serves them, and grades the
  results. Grading on the host keeps the kernel small and lets the grading
  logic follow the reference harness in the A2UI repository.
- `conformance/expected_failures.txt` lists every case gen fails today. The
  run fails if a case outside that list fails (a regression) or if a case in
  the list passes (update the list with `--update-baseline`). The list is the
  to-do list for compatibility.
- Upstream files are vendored under `conformance/upstream/` at a pinned
  commit, with their licenses (Apache 2.0), so a run is reproducible and
  works offline. `conformance/upstream/README.md` says where each came from.
- CI runs the harness on every push (`.github/workflows/conformance.yml`).

```sh
tools/conformance.py                  # build, run, grade
tools/conformance.py -k appfunctions  # only cases whose name matches
tools/conformance.py --update-baseline
```

## Later

- A2 and F3, above. F3 should cover gen's and apps' Functions together.
- Level P against a real app: run `tools/provider_check.py` and the
  `providers` cases against the bridge in
  [gen-AppFunctions](https://github.com/chigichan24/gen-AppFunctions).
- Evaluate A2UI functions on the client, for `validation_result.yaml`.
- Write `app_functions_v2.xml` byte for byte, so gen's Functions can be read
  by Android tooling directly.
- Check against a real device: run the same AppFunctions cases on an Android
  emulator through `AppFunctionManager`, to confirm the cases themselves.
- androidx now has a Jetpack A2UI library (`androidx/a2ui`); its tests may
  become a second A2UI reference.
