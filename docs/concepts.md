# gen: core concepts

gen is a mobile operating system that ships almost nothing. It has no app
store and no preinstalled apps. When the user does something, gen generates
the screen and the capability that the moment needs, keeps what proved
useful, and lets the rest go.

> **The thesis:** if everything beyond a small core is built only when it is
> needed, the system stays minimal by construction, and over time it holds
> exactly what its user needed.

This document defines the abstractions the rest of the project builds on.
It is a draft; anything marked _open_ is undecided.

## Two standards at the center

gen does not invent its own UI or capability format. It adopts two existing,
declarative ones and makes them the OS's native interfaces:

- **[A2UI](https://github.com/google/A2UI)** (Agent-to-UI, v1.0) for everything
  the user sees. An agent describes UI as JSON messages (`createSurface`,
  `updateComponents`, `updateDataModel`, `deleteSurface`), built only from
  components in a known catalog. The renderer draws it natively and sends user
  interactions back as `action` messages. No code crosses the boundary.
- **[Android AppFunctions](https://developer.android.com/ai/appfunctions)** for
  everything the system can do. An app exposes typed functions with a schema
  and natural-language instructions. The platform indexes them, and an agent
  discovers and executes them by id.

Both share the property gen needs most: **an interface is a declaration, not
code.** A screen is data that a trusted renderer draws, and a capability is a
typed signature that a trusted registry checks. That makes generated things
safe to accept and cheap to throw away.

## The seven concepts

| Concept | What it is | Standard it follows | Classic OS analogue |
| --- | --- | --- | --- |
| **Intent** | What the user wants right now: typed or spoken text, or an A2UI `action` from a surface | A2UI `action` | An interrupt / event |
| **Surface** | The only unit of display. gen has no apps or windows, only surfaces | A2UI surface | A window |
| **Function** | The only unit of capability: a typed, described operation with an id | AppFunctions descriptor | A system call |
| **Catalog** | The vocabulary a generator may use: allowed components and functions | A2UI catalog | The syscall table |
| **Cell** | A generated, isolated program that implements one or more Functions | none (gen-specific) | A process |
| **Generator** | The agent that turns an Intent into Surfaces, Function calls and, when needed, new Cells | A2UI agent | A page-fault handler |
| **Store** | Persistent memory of data models, Cells and where each came from | none (gen-specific) | The file system |

### Intent

Every change in gen starts with an Intent. A tap on a generated button is an
A2UI `action` carrying `name`, `surfaceId` and a resolved `context`; free text
from the launcher surface is an Intent with no surface. Nothing runs in the
background unless an Intent, or a Function scheduled by one, asked for it.

An Intent can also be **proposed by gen**: from what reaches the user, such
as a notification, gen may work out what they are likely to want and offer
it on its own screen. Nothing runs until the user taps the proposal, which
then becomes their Intent ([anticipation.md](anticipation.md)). The sources
reach from notifications and mail to, one day, the user's own body.

### Surface

The screen is a stack of A2UI surfaces. The core ships one native renderer for
the A2UI Basic Catalog, so it can draw any surface an agent sends, local or
remote. Because a surface is data, it can be cached, restored after a reboot,
diffed, and inspected by the user.

### Function

Every capability, from "read the clock" to "send this message", is a Function
with an AppFunctions-shaped descriptor: an id (`package#name`), a parameter
schema, a return schema, `instructions` for the model, an enabled flag, and
typed errors. Three kinds exist:

- **Device Functions** ship with the core and wrap hardware: display, touch,
  storage, network, camera, sensors.
- **Generated Functions** are implemented by Cells.
- **App Functions** are the AppFunctions of existing Android apps, reached
  through an optional **external provider** that runs the apps in an isolated
  Android guest outside gen ([providers.md](providers.md)). gen holds only
  their descriptors and calls them by id like any other Function.

When a Function an app provides exists, gen calls it; only when no Function
exists does the call fault and a Cell get generated. The provider is
optional: without it, gen is the same minimal system.

A2UI already routes function calls by catalog: a call the renderer cannot run
locally falls back to the agent via `callAgentFunction`. gen uses the same
route for every Function call, so the UI layer and the capability layer are
one mechanism.

### Catalog

A catalog lists the components and Functions a generator may use, each with
`allowedCallers` and `requiresUserActivation` (both from A2UI 1.0). The catalog
is gen's syscall table: a Cell can only reach what its catalog grants. Adding
a Function to a catalog is the only way the system grows.

Grants say what a Cell may *ask* for. Above them sits what the *user*
allows, per package: gen's own packages run unless the user revokes them,
and an existing app runs only after the user allows it on a screen gen
draws itself, never the model. Every call, whoever makes it, is checked
against both ([prior-art.md](prior-art.md), A6 and A7).

### Cell

A Cell is the only place generated code runs. It runs unprivileged (EL0 on
AArch64) in its own address space, and it holds only the handles for the
Functions it declared. Its system-call surface is tiny: call a Function,
return a result, read and write its own data model, wait, exit. A Cell that
crashes is reported back to the Generator with the fault details, so the
Generator can fix it and try again, as [Zero-App OS](https://wirelesswire.jp/2026/12/95023/)
does.

**Decided:** Cells are native AArch64 code. It is fast and needs no
interpreter in the core, as in Zero-App OS. Safety therefore comes from the
kernel alone: EL0 execution, a private address space, no access to memory it
was not given, and only the Cell system calls.

### Generator

The Generator is an A2UI agent that lives inside the OS. Given an Intent, it
emits A2UI messages and Function calls. When it needs a Function that does not
exist, the call **faults**, much like a page fault in a classic kernel:

1. A call names a Function that the registry does not hold, neither gen's
   own nor one an external provider offers.
2. The Generator writes a Cell that implements it, using only Functions that
   already exist.
3. The core assembles the Cell and test-runs it in isolation with the
   arguments of the call that faulted. A fault or a non-JSON result goes back
   to the model with the details, for up to three attempts.
4. The Function is registered and the original call is retried.

Before step 2, a **Function registry** may offer the Function: a
signed bundle that another device generated or a person wrote. gen checks
it (signature, and Lean again for a proved Cell) and the user decides on
gen's own screen whether to use it or build it here
([registry.md](registry.md)). Without a registry, or if the user prefers,
every Function is generated on the device.

This **function fault** is the heart of gen. It is how the system starts
empty and still does what the user asks.

The language model behind the Generator sits behind one small interface,
the **model backend**, so where it runs can change without touching anything
else:

```text
complete(request) -> stream of tokens
  request = { system, messages, catalog, constraints }
```

The Generator only builds requests and parses A2UI, Function calls and Cell
code out of the stream. The first backend is a remote model reached over the
network; an on-device backend replaces it later for latency, privacy and
offline use. The kernel never sees the model.

### Store

The Store keeps surfaces' data models, Cells, and the provenance of each
(which Intent created it, which model, when). Cells that are not used are
evicted, as unused pages are, so the device converges on what its user needs.
The first version keeps Cells (code, grants, instructions, use count, last
use on a logical clock) and the top surface with its data model, as one JSON
document on a virtio-blk disk. Each Cell keeps its provenance: the registry
bundle it came from, if any, the example it was tested with and, for a
proved Cell, its proof, so it can be published.

## Layers

```
+-------------------------------------------------------------+
| Generated   Surfaces (A2UI JSON)   Cells (generated code)    |
+-------------------------------------------------------------+
| Core        A2UI renderer   Function registry   Generator    |
| services    (Basic Catalog) (AppFunctions-       host        |
|                              compatible)          Store      |
+-------------------------------------------------------------+
| Kernel      boot, memory, scheduler, EL0/EL1 isolation,      |
| (Rust)      capability IPC, device Functions (display,       |
|             touch, storage, network)                         |
+-------------------------------------------------------------+
```

The kernel knows nothing about A2UI or models. It provides isolation and
capability-checked calls, and everything above it speaks the two standards.

## Compatibility goals

- **A2UI:** any A2UI 1.0 agent, local or reached over a supported transport,
  can drive gen's screen without changes.
- **AppFunctions:** gen's Function descriptors carry the same fields as
  AppFunctions metadata, so a Function can be described once and served by
  either system. The mapping to the AppFunctions metadata format is defined
  in [compatibility.md](compatibility.md).
- **Existing apps:** gen does not run APKs in its core. An optional external
  provider runs them in an isolated Android guest and offers their
  AppFunctions over a small protocol (`gen-provider/1`), so gen calls a real
  app's AppFunction where one exists ([providers.md](providers.md)). Their
  code is trusted only as far as the guest is isolated; it is never proved.

Both goals are checked on every push by a conformance harness that runs the
A2UI project's own conformance suite and Android's AppFunctions golden files
against the kernel; see [compatibility.md](compatibility.md).

## Inspirations

- [Zero-App OS](https://wirelesswire.jp/2026/12/95023/): a 113 KB x86-64 OS
  that generates and runs apps with an on-device model.
- [Omarchy](https://world.hey.com/dhh/omarchy-is-out-4666dd31): an opinionated,
  ready-to-use core that each user then grows to fit.
- [Google Generative UI](https://research.google/blog/generative-ui-a-rich-custom-visual-interactive-user-experience-for-any-prompt/),
  [AIOS](https://arxiv.org/abs/2403.16971), and unikernels such as
  [Unikraft](https://www.usenix.org/publications/loginonline/unikraft-and-coming-age-unikernels).
