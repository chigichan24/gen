# Verification

gen runs code that a model wrote a moment ago. Tests can show that such code
worked once; proofs show that it works for every input. gen uses proofs in
two places:

1. **The kernel's isolation rules**, model-checked with
   [Kani](https://github.com/model-checking/kani): what a Cell can reach,
   whatever it does.
2. **Generated Cells**, as proof-carrying code: for a Function that has a
   spec, the model has to hand in a [Lean 4](https://lean-lang.org) proof
   together with the program, and the Cell runs only if Lean accepts it.

The first says a bad Cell cannot hurt the system. The second says a Cell
gives the right answer, by the spec. A third piece, **contracts** (section
3), is about where the spec comes from when nobody wrote one: the user
accepts it, on one screen, after Lean has checked it against examples.

## 1. Isolation, model-checked

The rules live in [`kernel/src/isolation.rs`](../kernel/src/isolation.rs) as
pure functions: the page-table entries, the check on buffers a Cell passes to
a system call, how a trap from EL0 is classified, and the grant decision in
`call`. `mmu.rs` and `cell.rs` call these functions, so the proofs are about
the code the kernel runs, not a copy.

[`verify/`](../verify) builds the same file for the host. `cargo kani` there
explores every value of the symbolic inputs (every address, every buffer,
every exception syndrome), so a passing harness holds for all of them.

| Harness | What it proves |
| --- | --- |
| `cell_reaches_only_the_user_window` | A Cell can read, write or execute an address only inside the 2 MiB user window, and it reaches that same physical address, never device memory. |
| `user_window_is_usable` | Every address in the window is readable, writable and executable by the Cell. |
| `kernel_never_executes_cell_memory` | The kernel cannot execute from the user window (PXN). |
| `kernel_keeps_ram_and_devices` | The kernel still has all RAM and MMIO, identity mapped; MMIO is device memory and never executable. |
| `nothing_else_is_mapped` | Nothing above RAM is mapped for anyone. |
| `user_range_check_is_exact` | `user_range_ok(ptr, len)` accepts exactly the buffers inside the window, including where `ptr + len` overflows. |
| `checked_buffers_are_cell_memory` | Every byte of an accepted buffer is memory the Cell itself may write, so the kernel copying into it cannot touch kernel memory. |
| `only_svc_is_a_system_call` | Any exception other than `svc` stops the Cell. |
| `call_respects_grants` | `call` never runs a Function missing from the Cell's grants, and returns either an error or a length that fits the Cell's buffer. |
| `errors_are_recognisable` | Error codes are distinct and at or above `0xffff_ffff_ffff_fff0`, as the Cell prompt promises. |
| `cell_layout_fits_the_window` | Code, arguments, result and stack fit in the window without overlapping. |
| `cell_time_is_bounded` | A Cell is stopped exactly when it has run for its CPU budget (2 s), whatever tick it started on, even if the tick counter wraps. |
| `cells_cannot_use_fp_registers` | With the kernel's `CPACR_EL1`, FP/SIMD instructions trap at EL0 but not at EL1, and that trap stops the Cell. |
| `cells_start_with_a_clean_window` | Whatever the previous Cell left in the window, the next one starts with every byte zero except its code and arguments. |

The user's permissions ([`kernel/src/permission.rs`](../kernel/src/permission.rs),
[prior-art.md](prior-art.md) A6, A7) are checked the same way:

| Harness | What it proves |
| --- | --- |
| `only_system_taps_answer` | Only a tap on gen's own surface, on one of its three buttons, answers a permission prompt, and only about the package it asks about. |
| `apps_run_only_with_the_users_yes` | An app's Function never runs unless the user allowed its package, whatever revocations, other prompts and ended requests came before. |
| `revoking_is_immediate_and_sticks` | After a revocation, from any state, the package's next call is denied until the user allows it again; the permissions package cannot be revoked. |
| `once_ends_with_the_request` | "Only this time" ends when the request is answered; the app is asked about again. |
| `defaults` | On a new device gen's own Functions run and an app's wait for the user. |

What the Wi-Fi chip can reach in memory
([kernel/src/s2mpu.rs](../kernel/src/s2mpu.rs), against a model of the
unit's table walk; [hardware.md](hardware.md) says how the unit was tried):

| Harness | What it proves |
| --- | --- |
| `devices_reach_exactly_the_pool` | For any pool the code accepts and any address, a device's read or write passes exactly when the address is in the pool. |
| `devices_cannot_reach_the_table` | The table that says so lies outside the pool, so a device cannot change it. |

The permission harnesses check one package's state machine (`permission::Entry`);
`cargo test` in `verify/` checks that `Policy` changes only the package an
event names, for every sequence of three events over three packages, and
that saving and restoring keeps every standing decision.

**No vacuous proofs.** A harness whose `kani::assume` rules out every input,
or that never reaches the branch it is about, passes without proving
anything, and Kani still reports success. Every harness therefore has
`kani::cover!` conditions for the cases it is about (the first and last byte
of the window, a granted call that is invoked, an `svc` and a non-`svc`
trap, ...), and `tools/kani_check.py` fails unless every one of them is
reachable. 31 harnesses, every condition reached (on each board); three more,
about URLs, are in [gen-https](https://github.com/chigichan24/gen-https).

**No endless proofs.** A SAT solver may never decide a harness that compares
products of two unknowns. `tools/kani_check.py` fails a harness that has no
answer after 10 minutes. `develop::proofs::pixels_stay_inside` (a camera
frame's pixels are read inside its buffer) leaves its one such step, that a
line starts no later than the last line, to Lean:
[`proofs/Gen/Layout.lean`](../proofs/Gen/Layout.lean). That the Lean
statement is about the kernel's `line_start` is by reading, not checked.

**Checked on the hardware, at every boot.** Kani proves the rules; the boot
self-test (`isolation_self_test` in `main.rs`) checks that the CPU, as the
kernel configures it, enforces them. It runs Cells that break rules
and panics unless each is stopped the documented way: `snoop` reads kernel
memory (data abort, class 0x24), `fpu` reads `v0` (FP trap, class 0x07),
`spin` never exits (stopped by its budget), and `scan` looks for what
`stash`, the Cell before it, left in the window (it must find nothing). Every CI job that boots the
kernel runs it. Setting `CPACR_EL1.FPEN` back to `0b11` makes it panic.

```sh
cargo install --locked kani-verifier && cargo kani setup   # once
tools/kani_check.py            # cargo kani in verify/ plus the cover check, a few minutes
cd verify && cargo test        # the same functions on concrete values
```

**What is trusted.** `walk` in `isolation.rs` is a model of how the AArch64
MMU reads these tables (stage 1, 4 KiB granule, 39-bit addresses, starting at
level 1, no hierarchical permissions). It is written from the Arm
Architecture Reference Manual, not proved against it. The proofs also do not
cover the assembly that switches to EL0 and back (`cell.rs`,
`exceptions.rs`), the TLB and cache maintenance, or the register settings in
`mmu::init` (MAIR, TCR, SCTLR). Changing an isolation rule and running
`cargo kani` shows at once which property breaks; we checked that by
breaking the rules on purpose (opening a kernel block to EL0, widening the
buffer check by one byte).

## 2. Proof-carrying Cells

A Function can have a **spec**: a Lean proposition about what it returns.
Specs are trusted and live in [`proofs/Gen/Specs/`](../proofs/Gen/Specs),
one file per Function, marked with `-- function: package#name`. The spec of
`money#split`:

```lean
def spec (p : Program) : Prop :=
  p.params = ["total", "people"] ∧
  ∀ total people : Int, 0 ≤ total → 0 < people →
    ∃ shares : List Int,
      p.run [total, people] = [("shares", .list shares)] ∧
      shares.length = people.toNat ∧
      shares.sum = total ∧
      ∀ a ∈ shares, ∀ b ∈ shares, a ≤ b + 1
```

One share per person, the shares add up to exactly the total, and no share is
more than 1 larger than another.

### The Cell language

A proof needs a program with a meaning Lean knows. Assembly has none, so a
Function with a spec is not written in assembly. The model writes a
`Gen.Program` in a small language defined in
[`proofs/Gen/Cell.lean`](../proofs/Gen/Cell.lean): integer parameters read
by name, integer expressions (`+ - * / %`, comparisons, `ite`), and result
fields that are an integer or a list of integers built element by element.
`Program.run` gives each program its meaning. The language has no loops
other than building a list, no memory and no system calls, so every program
terminates and a proved Cell has no grants.

### The pipeline

On a function fault for a Function that has a spec:

1. The Generator sends the model the language, the spec and the exact theorem
   to prove (`theorem cell_correct : Gen.Specs.MoneySplit.spec cell`). The
   model answers with `{"cell": {"program": ..., "proof": ...}}`.
2. The host (`tools/pcc.py`, through the model bridge) screens the text and
   refuses anything that could change how Lean reads the check rather than
   prove it: `sorry`, `axiom`, `native_decide`, `#` commands, attributes,
   `set_option`, macros, notation, syntax, `namespace`/`section`/`end`, and
   `Lean.` meta-programming.
3. Lean elaborates the program and proof as their own module. A second module,
   written by the host, states the spec theorem by its full name and assigns
   the model's proof to it, prints the axioms it depends on (only `propext`,
   `Classical.choice` and `Quot.sound` are allowed), prints the program as
   JSON, and evaluates it on the call's arguments.
4. The host certifies what Lean printed instead of trusting it: `#eval`
   runs Lean's compiler, not its kernel. A third module proves by `rfl`
   that the program JSON is the proved `cell` and that the expected result
   is `cell.run` of the arguments. `leanchecker` then replays the modules in
   Lean's kernel, and `nanoda`, an independent type checker written in Rust
   that ships with the Lean toolchain, re-checks the spec theorem and both
   certificates from an export and prints the statement it checked. So the
   program that gets compiled is the one that was proved, according to two
   different kernels.
5. `tools/pcc.py` compiles the program to AArch64. The kernel test-runs the
   Cell with the call's arguments and requires the output to equal Lean's
   evaluation byte for byte; this checks the compiler, not the model.
6. The Cell is registered as a `ProvedCell` and kept in the Store with its
   parameter names.

If Lean rejects the proof, its messages go back to the model, up to six
times. The fake model shows the loop: its first program forgets the
remainder, Lean rejects the proof, and the second is accepted.

```
gen: model calls money#split {"people":3,"total":1000}
gen: function fault: money#split does not exist, generating a Cell
gen: money#split has a spec, so its Cell must come with a proof
gen: proof attempt 1 for money#split rejected: Cell.lean:29:8: error: Tactic `rewrite` failed: ...
gen: Lean accepted the proof for money#split; compiled to 638 bytes
gen: proved Cell for money#split passed its test run: {"shares":[334,333,333]} (Lean agrees)
```

![money#split generated with a proof](images/proved-split.png)

A Function without a spec still gets an ordinary assembly Cell, checked by
its test run only. So does every Function when the host has no Lean.

### Trying it with a real model

The flow was run with `--model manual`, with each request answered by a fresh
model instance that saw only that request (the OS's system prompt and
messages) and could not run Lean itself. Asked "1000円を3人で割り勘したい", it
called `money#split`; its first proof used a lemma name that does not exist
in Lean core (`Int.emod_add_ediv`); with Lean's message it fixed that line,
and the second proof was accepted. Its program differed from the example
(it adds the 0/1 comparison directly instead of an `ite`). The compiled Cell
returned `{"shares":[334,333,333]}`, matching Lean.

### What the guarantee is

If a proved Cell returns a result, that result is `Program.run` of the
proved program on its arguments, and so it meets the spec whenever the
spec's preconditions hold. Two things can still stop a Cell instead:

- **64-bit overflow.** Lean's `Int` is unbounded; the machine's is not. The
  compiled code checks every addition, subtraction, multiplication and the
  one overflowing division, and on overflow writes `{"error":"OVERFLOW"}`.
- **Too large a result** for the 64 KiB buffer: `{"error":"RESULT_TOO_LARGE"}`.

Arguments must be 64-bit integers by the parameter names; anything else is
`INVALID_ARGUMENT` before the Cell runs.

**What is trusted.** One of the two kernels (Lean's or nanoda); `Gen/Cell.lean`
(the meaning of the language) and the specs; the checking in `tools/pcc.py`;
and the compiler in `tools/pcc.py`. The word filter is not trusted on its
own: `tools/pcc_attacks.py` runs a corpus of known ways to game a Lean
checker (`proofs/attacks/`: `sorry` and `sorryAx`, new axioms, macros,
`native_decide`, `set_option`, a weaker statement, an instance override, a
spec that declares an axiom, ...) and requires each to be rejected both
with the filter and with it switched off, and requires the certificate to
refuse a program JSON or result that differs from what was proved.
The compiler is not proved. The compiler is not proved. Two checks stand
in for that: every Cell's first run must match Lean's evaluation, and
`tools/pcc_selftest.py` compiles hundreds of random programs, runs them in
an emulator with the kernel's calling convention, and compares them with
Lean on edge-case arguments (zero, negatives, `INT64_MIN`, `INT64_MAX`).
It found no mismatch over 3,600 runs, and it catches a deliberately broken
`%`. A spec says only what it says: a spec that is too weak admits a wrong
program. Specs in `proofs/Gen/Specs/` are written by people; for every
other Function the user accepts the spec as a contract (section 3).

```sh
cd proofs && lake build
tools/pcc.py check money#split proofs/examples/money_split/program.lean \
    proofs/examples/money_split/proof.lean '{"total":1000,"people":3}'
tools/pcc_attacks.py           # every attack rejected, the example accepted
pip install unicorn && tools/pcc_selftest.py
tools/qemu.py --model fake --type "split 1000 between 3"
```

## 3. Contracts: who says the spec is right?

A proof shows that code meets its spec, not that the spec is what the user
meant. Intent is not formal, so that last step cannot be proved. gen puts it
where a person can check it in seconds: a short contract with concrete
examples, accepted with one tap, and makes Lean stand behind everything the
contract screen claims.

### The flow

When a Function is missing and has no spec in `proofs/Gen/Specs/`:

1. **A spec model writes the contract** in its own conversation
   (`kernel/src/contract.rs`). It sees the user's request and the call, and
   answers with a title, one or two plain sentences, short labels, a risk
   level, Lean bodies for `pre` and `post`, two or three examples and one or
   two plausible wrong answers. If the Function cannot be written in the
   Cell language (it needs text, randomness or the clock) it says so and an
   ordinary Cell is generated instead.
2. **Lean checks the contract** (`pcc.check_spec`). gen writes the
   signatures and the spec around the model's bodies, so every generated
   spec has the same shape:
   ```lean
   def spec (p : Program) : Prop :=
     p.params = ["x", "y"] ∧ ∀ x y : Int, pre x y → post x y (p.run [x, y])
   ```
   Each example becomes a theorem `pre args ∧ post args result`, and each
   wrong answer a theorem `pre args ∧ ¬ post args result`. A spec that does
   not accept its own examples, or does not rule out its wrong answers,
   goes back to the spec model with Lean's message and never reaches the
   user.
3. **The user reads one screen**: the sentences, the examples and the
   answers it rules out, rendered by the OS from the checked data (not
   prose from the model), as many as fit. "これで作る" accepts it; typing
   what is wrong sends it back to the spec model for a revision, which is
   checked and shown again; "やめる" declines it and the call fails with
   `CANCELLED`.
4. **A separate implementation model** gets only the accepted spec, never
   the user's request, and must prove `spec cell` as in section 2. The same
   misunderstanding cannot slip into both the contract and the code.
5. **Risk sets the friction.** A contract the spec model marks `low` (the
   user will not act on the answer) is accepted without asking; it is still
   checked and still binds the code. Anything about money, dates, health or
   sending is `high` and needs the tap. (A Function with side effects cannot
   be written in the Cell language yet; when it can, it will always ask.)
6. **"That is wrong" is a spec fault.** The code is proved to meet the
   contract, so if the user says a result is wrong, the contract was wrong.
   The Generator sends `{"specFault": ...}`; gen drops the Function and
   reopens its contract with the user's complaint, then regenerates the
   code from the new contract.

The accepted contract is stored with the Cell, so a spec fault works after
a reboot too.

| The contract | Revised by typing | The result |
| --- | --- | --- |
| ![First contract](images/contract-live-c1.png) | ![Revised contract](images/contract-live-c2.png) | ![Result](images/contract-live-after.png) |

These screens come from a run in which every model request was answered by
a fresh model instance that saw only that request. Asked
"飲み会代12000円を男性3人と女性2人で割り勘したい。男性は女性の1.5倍払う感じで",
the Generator called a new `money#split_weighted`. The spec model's first
`post` walked the list by index, which `simp` could not decide on the
examples; with Lean's message it rewrote the check as a recursive Bool
function, and the contract on the left was shown: shares within 1 yen of
the exact weighted amount, adding up to 12000. The user typed
"100円単位にして。端数は男性の1人目（幹事）が払う"; the revised contract (middle)
rounds everyone else down to 100 yen and rules out both rounding the men up
and 1-yen amounts. After the tap, the implementation model's first proof
used a lemma name that does not exist; its second was accepted (1,679 bytes
of code). The Generator then had to re-call the Function with the
contract's five integer parameters instead of its own `weights` list; the
error now names them. The result: 3,000 / 2,700 / 2,700 / 1,800 / 1,800.

With the fake model, `tools/qemu.py --model fake --type "チップを計算して"`
shows the contract for `tip#compute`; tap "これで作る" at 95,365.

### What this does and does not guarantee

- The examples and wrong answers on the screen are exactly what Lean
  checked, and the code is proved to meet the contract the user accepted.
- The user's tap is the only link between the contract and intent. Short
  sentences and concrete examples make that check cheap, not infallible: a
  contract can still be right on every example shown and wrong elsewhere.
  The examples are the model's choice; picking them adversarially (cases
  where likely readings disagree) is future work.
- The spec model is trusted to write sentences that match its Lean. The
  examples are the check on that: a sentence that disagrees with the
  examples next to it is visible on the same screen.

## Next

[prior-art.md](prior-art.md) surveys the research this builds on and
records what was adopted, deferred and rejected, and why.

- Choose contract examples where plausible readings of the request
  disagree, so one tap settles the ambiguity that matters.
- Reuse checked contract pieces (sums, rounding, fairness) instead of
  writing every `post` from scratch.
- Prove the compiler (or generate the AArch64 from Lean and check it with a
  Lean model of the instructions it uses).
- Bring the Arm MMU model closer to the architecture, or check it against
  Arm's machine-readable specification.
- Move the proof checker on-device, behind the same `Toolchain` interface.
