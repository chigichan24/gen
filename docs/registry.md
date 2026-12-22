# Function registries

gen starts empty and generates what it needs. A **Function registry** lets
what one device generated, or what a developer wrote, reach other devices,
without giving up gen's rule that nothing runs unchecked.

> The loop that extends a device and the loop that develops gen are one
> loop. A Cell a phone generated on a function fault and a Cell a person
> wrote by hand are published the same way, checked the same way and
> pulled the same way.

Both ways of living with it are first-class:

- **Pull.** A function fault first asks the registry. If it has the
  Function, gen shows where it comes from and the user decides.
- **Build.** The user can answer "Build it here" for one Function, or
  "Never use registries" for all of them. Then every Function is generated
  on the device, as before. gen without a registry is the same minimal
  system.

The official registry is [gen-registry](https://github.com/chigichan24/gen-registry).
Anyone can run another: a registry is a directory of static files.

## Where Lean checks

The user's rule is that tampering must be caught by proof, not by trust.
For a proof-carrying Cell ([verification.md](verification.md)) Lean checks
three times:

| When | Who runs Lean | What it checks |
| --- | --- | --- |
| Generated | the device that made it | the program meets its spec; the compiled Cell returns Lean's value |
| Published | `tools/registry.py publish` and `verify` (gen-registry's CI) | the proof again, that the proved program compiles to exactly the bundle's code, and that Lean's value of the program is each example's result |
| Pulled | the device that pulls it | the same as at publishing, before the Function is registered |

A proved Cell's language has no system calls: it cannot reach any other
Function, the network or storage. So its proof is also the evidence that
it is harmless; it can only compute integers from integers.

Cells written in AArch64 assembly carry no proof. gen-registry does not
accept them (`--proved-only`). A personal registry may; gen then says "It
has no proof" on the offer screen, and the Cell still runs only with the
grants the bundle names, inside the isolation the Kani proofs cover.

## The bundle: `gen-function/1`

One JSON file per published Function:

```json
{
  "format": "gen-function/1",
  "function": {
    "id": "money#split",
    "kind": "proved",
    "instructions": "Splits total between people. Result: {\"shares\": [integer]}.",
    "params": ["total", "people"],
    "spec": null,
    "code": "f30300aa..."
  },
  "examples": [{"args": {"total": 1000, "people": 3}, "result": {"shares": [334, 333, 333]}, "exact": true}],
  "publisher": {"name": "gen", "key": "<Ed25519 public key, hex>"},
  "digest": "<SHA-256, hex>",
  "signature": "<Ed25519 signature, hex>",
  "proof": {"program": "<Lean>", "proof": "<Lean>"},
  "note": {"published": "2026-12-21", "source": "generated on a device"}
}
```

- `function.kind` is `proved` (with `params`, the integer arguments, and
  `spec`, the accepted contract or `null` for a spec kept in
  [proofs/](../proofs)) or `cell` (with `grants`, the Functions the Cell
  may call). `code` is the machine code gen runs, in hex.
- `examples` are run on the device before the Function is kept. A proved
  Cell's results must match exactly; a plain Cell's must have the same
  shape (keys and types), since it may read the clock or roll a die.
- `digest` is the SHA-256 of the canonical JSON (keys sorted, no spaces,
  UTF-8, no floats) of `{"function", "examples", "publisher"}`.
  `signature` signs the ASCII text `gen-function/1:<digest>`.
- `proof` is required for `proved`. `note` is not signed and gen ignores it.

## The registry layout: `gen-registry/1`

```text
index.json               {"format": "gen-registry/1",
                          "functions": {"money#split": ["<digest>", ...]}}
functions/<digest>.json  one bundle each
```

Newest first. Grouping belongs to the registry's index, not to the
bundle, so gen needs no abstraction layer over, say, cameras and sensors:

```json
"collections": {
  "camera": {"title": "Camera", "needs": ["camera#info", "camera#capture"], "functions": []},
  "money": {"title": "Money", "functions": ["money#split"]}
}
```

`needs` names the device Functions the collection's Cells expect; a
bundle itself states only what its Cell needs, through its grants.

## What gen checks, in order

On a function fault, with registries on (kernel/src/registry.rs,
kernel/src/generator.rs):

1. The bundles for the id are fetched. A device with a network does it
   itself, from the official registry over its own HTTPS
   (kernel/src/registry_net.rs), after the user allowed that server on
   gen's own screen. If they say no, nothing is sent and the Function is
   built here. If the host was given a registry (`--registry`), that one
   is used instead (`registry_find` over the model bridge). Neither the
   host nor the network is trusted: they only carry bytes.
2. gen checks each bundle: format, id, digest, signature, publisher name,
   code size, grants that this device has (a Cell cannot bring a device
   Function along: `camera#capture` must already exist), a proof for a
   proved Cell, 1 to 8 examples. A bundle that fails is logged and skipped.
3. gen shows the first bundle that passed on its own screen
   (`gen.system`, which the model cannot draw):

   ![The offer screen](images/registry-offer.png)

   - **Use it**: Lean re-checks a proved Cell (step "Pulled" above), the
     examples run in isolation, and the Function is registered with its
     origin. Then the call that faulted runs.
   - **Build it here**: the function fault generates the Cell on the
     device, for this request.
   - **Always from this publisher**: as Use it, and later bundles signed
     by this key install without the screen (still checked by Lean and the
     examples).
   - **Never use registries**: generate everything here from now on.

   Examples run only after the user agreed, because a Cell's grants may
   reach Functions that change things.
4. If any check fails after the user agreed, gen builds the Function on
   the device instead.

![The pulled Function at work](images/registry-pulled.png)

The Store keeps each Cell's provenance (its origin, if pulled, its
examples and a proved Cell's proof), the mode and the trusted keys.
`registry#settings` lists them; `registry#set` turns registries on or off
and removes trust. Nothing but the user's tap adds trust.

## Publishing

```sh
tools/registry.py keygen                      # ~/.config/gen/publisher.key (keep it private)
tools/qemu.py --model fake --disk tmp/gen.img --type "split the bill" --wait 60
tools/registry.py publish --store tmp/gen.img --id 'money#split' \
    --to ../gen-registry --publisher gen --proved-only
tools/registry.py verify ../gen-registry --proved-only
```

`--store` publishes a Function from a device's Store, with the example it
was tested with. `--asm` publishes a hand-written Cell with `--example`s.
`publish` refuses a bundle Lean does not accept.

## Pulling

```sh
tools/qemu.py --model fake --registry ../gen-registry --type "split the bill" --wait 30
tools/qemu.py --model fake --registry https://raw.githubusercontent.com/chigichan24/gen-registry/main ...
```

A device with a network needs neither: without `--registry`, gen asks the
official registry itself. The server learns which bundle was taken. It does
not learn the name of a Function it lacks, because gen reads the whole index
and searches it on the device.

On the Pixel 8 `money#split` came this way over the phone's own Wi-Fi: the
user is asked about the server, then about the Function, and Lean on the
computer re-checks the proof before the first call.

`--registry` (or `GEN_REGISTRY` for `tools/model_bridge.py`) is a
directory or an https URL. Proved Cells need Lean on the host
(`tools/pcc.py`); without it gen refuses them and builds instead.

## Tests

`tools/conformance.py -k registry` signs bundles with a throwaway key and
checks that gen installs the honest one and refuses each broken one:
changed code, a recomputed digest without the key, a renamed publisher,
someone else's key, the wrong Function, a grant the device lacks, a proved
Cell without its proof, no examples, an example that does not hold.

`tools/network_check.py` runs the whole way on gen's own screens, with a
registry on this machine: the user takes a Function, refuses the server
(which then sees no request), does something else (nothing is fetched or
generated), and is offered nothing when the bundle was changed.

## Not yet

- Lean on the phone itself: a proved Cell's proof is re-checked by the host
  at the other end of the model link.
- Choosing another registry on the device: the official one is built in.
- Publishing from the device's own screen; today `tools/registry.py` reads
  the Store.
- Pulling a Cell's missing grants along with it.
- A Lean proof for assembly Cells (that they reach only their grants).
