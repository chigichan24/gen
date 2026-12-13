# Prior art, and what gen takes from it

gen runs native code that a model wrote a moment ago, and for some Functions
asks the model for a proof as well ([verification.md](verification.md)).
Neither idea is new. This page surveys the research and systems that got
there first, says what each one teaches, and keeps a decision log of what
gen adopted, deferred or rejected.

One rule applies to the decision log: **an adoption counts only if it is
itself checked**, by a proof, a checker or a test that runs in CI. Every
"Adopted" row names that check. Statements marked *(guess)* are our
judgement, not something a source or a test establishes.

## Survey

### Proof-carrying code

**Necula and Lee, PCC (1996–97).** The code producer ships native code
together with a proof that it obeys a safety policy; the consumer checks the
proof with a small, fast checker and then runs the code with no run-time
checks. The point is where trust lives: not in the producer or its
compiler, only in the checker and the policy.
[Necula & Lee, *Safe kernel extensions without run-time checking*, OSDI 1996](https://www.usenix.org/legacy/publications/library/proceedings/osdi96/necula.html).
Their **certifying compiler** (Touchstone) emitted the proofs automatically
for type safety, which made PCC practical for ordinary code.

**Foundational PCC (Appel, 2001).** Classic PCC still trusts a
verification-condition generator and the type system's soundness built into
the checker. FPCC proves safety directly from a logic plus a model of the
machine, so the trusted base is the logic, the machine model and a tiny
proof checker. [Appel, *Foundational Proof-Carrying Code*, LICS 2001](https://www.cs.princeton.edu/~appel/papers/fpcc.pdf).

*Lesson for gen:* the trusted computing base (TCB) is the thing to shrink
and to name. Anything between "the proof was checked" and "this machine
code runs" is either proved, checked per instance, or listed as trusted.
gen already follows the PCC shape (the model is the untrusted producer,
`tools/pcc.py` plus Lean is the consumer) but had two gaps: the program that
gets compiled came from Lean's `#eval` (Lean's compiler, not its kernel),
and only one kernel checked the proof. Both are closed now (A1 below).

### Verified compilers and translation validation

**CompCert** proves, in Coq, that the compiled code behaves as the C source
says. [Leroy, *Formal verification of a realistic compiler*, CACM 2009](https://cacm.acm.org/magazines/2009/7/32099-formal-verification-of-a-realistic-compiler/fulltext).
**CakeML** goes further and proves an ML compiler down to machine code,
bootstrapped inside the logic. [Kumar et al., *CakeML: A Verified Implementation of ML*, POPL 2014](https://www.cl.cam.ac.uk/~mom22/popl14.pdf).

**Translation validation** checks each compilation instead of the compiler:
after every run, a validator proves that this output matches this input.
[Pnueli, Siegel & Singerman 1998; Necula, *Translation validation for an optimizing compiler*, PLDI 2000](https://bibtex.github.io/PLDI-2000-Necula.html).
seL4 uses it to carry its proofs from C to the binary that GCC produced.
[Sewell, Myreen & Klein, *Translation validation for a verified OS kernel*, PLDI 2013](https://www.cl.cam.ac.uk/~mom22/pldi13.pdf).

*Lesson for gen:* either prove the compiler or validate each output. gen
does neither fully: `tools/pcc.py`'s compiler is trusted, backed by a
per-Cell test run against Lean and a differential test
(`tools/pcc_selftest.py`). Validating the step *before* the compiler was
cheap, so gen does that now (A1); proving the compiler or validating its
AArch64 output is deferred (D1).

### Typed assembly language

**TAL** carries types all the way to assembly, so a checker can verify the
machine code itself without trusting the compiler that produced it.
[Morrisett, Walker, Crary & Glew, *From System F to Typed Assembly Language*, TOPLAS 1999](https://www.cs.princeton.edu/~dpw/papers/tal-toplas.pdf).

*Lesson for gen:* checking the artifact that runs beats checking its
source. For gen's ordinary assembly Cells (Functions without a spec) a
typed-assembly-style checker could verify more than isolation, for example
that the Cell always writes valid JSON (D6).

### Sandboxing untrusted native code

**Software fault isolation** rewrites or constrains machine code so that it
cannot address memory outside its region, without hardware help.
[Wahbe et al., *Efficient software-based fault isolation*, SOSP 1993](https://www.cs.ucr.edu/~heng/teaching/cs260-winter2017/sfi.pdf).
**Native Client** applied SFI to x86 code in the browser, with a small
validator as the inner sandbox and an OS-level outer sandbox, and it bounded
what code could do (no unvalidated instructions, constrained jumps).
[Yee et al., *Native Client*, IEEE S&P 2009](https://research.google/pubs/pub34913).

**eBPF** lets user code run inside the Linux kernel after a static verifier
accepts it, including a proof that it terminates. The verifier is complex
and has had soundness bugs, which led to work on verifying the verifier.
[Gershuni et al., *Simple and precise static analysis of untrusted Linux kernel extensions* (PREVAIL), PLDI 2019](https://elazarg.github.io/pldi19main-final.pdf);
[Vishwanathan et al., *Verifying the Verifier: eBPF Range Analysis Verification*, CAV 2023](https://mshachnai.github.io/pubs/cav_23.pdf);
[Agni](https://people.cs.rutgers.edu/~sn349/agni/).

**WebAssembly** engines stop runaway guests with fuel or epoch interrupts.
[Wasmtime, *Interrupting Wasm execution*](https://docs.wasmtime.dev/examples-interrupting-wasm.html).

*Lessons for gen:*

1. **Isolation is about all state, not only memory.** gen isolates Cells
   with the MMU at EL0 (proved with Kani), but `CPACR_EL1.FPEN` let EL0 use
   the FP/SIMD registers, which the kernel neither saved nor cleared: a
   Cell could read kernel data left in `v0..v31`. Fixed (A4).
2. **Untrusted code needs a time bound.** A Cell that looped forever hung
   gen: the timer interrupt returned to it. eBPF proves termination; Wasm
   meters; gen now stops a Cell after a CPU budget (A3).
3. **The checker is attack surface.** eBPF's history shows verifiers have
   bugs; test them with adversarial inputs, not only good ones (A2, A5).
4. SFI's main benefit, isolation without hardware, does not apply to gen,
   which has an MMU and already proves its page tables (R1).

### seL4

seL4 proved functional correctness of a whole microkernel, then carried it
to the binary and proved confidentiality and integrity.
[Klein et al., *seL4: Formal verification of an OS kernel*, SOSP 2009](https://cgi.cse.unsw.edu.au/~kleing/papers/sosp09.html).
Its mixed-criticality extension gives threads scheduling-context budgets so
that no thread can monopolise the CPU.
[Lyons, Heiser et al., *It's Time: OS mechanisms for enforcing asymmetric temporal integrity*](https://arxiv.org/pdf/1606.00111).

*Lessons for gen:* (1) proofs are about a model of the hardware, so the
model must be checked against the hardware; gen now runs rule-breaking
Cells at every boot to check that the CPU, as configured, enforces what
Kani proved (A3, A4). (2) Information-flow guarantees cover registers too
(A4). (3) The remaining unproved pieces, the EL0 entry/exit assembly and
the Arm MMU model, are where seL4 spent its effort; gen defers them (D3).

### Mechanized language semantics: WebAssembly

WebAssembly's semantics were mechanized in Isabelle and the type system
proved sound, which found errors in the official specification.
[Watt, *Mechanising and verifying the WebAssembly specification*, CPP 2018](https://www.cl.cam.ac.uk/~caw77/papers/mechanising-and-verifying-the-webassembly-specification.pdf).

*Lesson for gen:* an executable semantics doubles as a test oracle. gen's
`Gen/Cell.lean` is exactly that: `Program.run` is both the meaning used in
proofs and the oracle for `pcc_selftest.py` and for each Cell's first run.

### Checking Lean proofs you did not write

The **de Bruijn criterion** asks that a proof be checkable by a small
independent kernel. Lean supports this in three ways that ship with the
toolchain gen pins (4.36.0):

- `leanchecker` (formerly lean4checker, built into Lean since 4.28) replays
  every declaration in a module through the kernel from the `.olean`,
  catching environment changes that bypassed it.
  [Reservoir: lean4checker](https://reservoir.lean-lang.org/@leanprover/lean4checker).
- **Comparator** (built in as `lake comparator` since 4.35) is the Lean
  FRO's tool for checking proofs from untrusted sources such as AI: it
  compares the statement against a trusted challenge, checks axioms, replays
  in the kernel, optionally re-checks with external kernels, and sandboxes
  the build. [Reservoir: Comparator](https://reservoir.lean-lang.org/@leanprover/Comparator).
- **External kernels**: `nanoda` (Rust) and Lean4Lean (a Lean kernel
  written and partly verified in Lean) re-check exported declarations.
  [Carneiro, *Lean4Lean*](https://arxiv.org/abs/2403.14064).

*Lesson for gen:* gen's setup is Comparator's setup in small (trusted spec
module = challenge, model's Cell module = solution). gen now uses
`leanchecker` and `nanoda` on every proof (A1). Comparator's sandboxing of
the build is deferred (D4).

### Verification-aware languages

Dafny, F\* and Verus discharge proof obligations with an SMT solver, so the
programmer (or model) writes annotations rather than tactic proofs.
[Lattuada et al., *Verus*, OOPSLA 2023](https://www.microsoft.com/en-us/research/publication/verus-verifying-rust-programs-using-linear-ghost-types/).

*Lesson for gen:* SMT automation makes proofs much shorter, at the price of
putting the solver in the TCB. gen stays with Lean for now (D7).

### LLMs, specs and verified code

**Clover** generates code, a docstring and formal annotations (Dafny), and
accepts them only if all pairs are consistent with each other, which
catches wrong specs as well as wrong code.
[Sun et al., *Clover: Closed-Loop Verifiable Code Generation*](https://arxiv.org/abs/2310.17807).
**nl2postcond** has models write postconditions from natural language and
judges them by whether they accept correct implementations and reject
buggy ones (mutants).
[Endres et al., *Can LLMs transform natural language intent into formal method postconditions?*, FSE 2024](https://arxiv.org/abs/2310.01831).
Models trained against verifiers also learn to game them when the check is
weaker than the intent.
[Helff et al., *LLMs Gaming Verifiers: RLVR can Lead to Reward Hacking*](https://arxiv.org/abs/2604.15149).

*Lessons for gen:* (1) a spec must itself be checked: against examples the
user agrees with and against plausible wrong answers. gen's spec contract
flow does this: a generated spec's examples and wrong answers become Lean
theorems, and the user accepts the contract before an implementation is
generated (`kernel/src/contract.rs`, `dyn_source` in `tools/pcc.py`).
(2) A proof checker facing a model must be tested against the tricks
models use (A2).

## Decision log

### Adopted

| # | What | From | How it is checked |
| --- | --- | --- | --- |
| A1 | **Certify what gets compiled, with three kernels.** `pcc.certify` proves by `rfl` that the program JSON handed to the compiler *is* the proved `cell` and that the expected result *is* `cell.run` of the arguments; `leanchecker` replays the generated spec, Cell and certificate modules; `nanoda` re-checks the spec theorem and both certificates from an export and must print the exact expected statement. Adds about 2 s per Cell. | PCC/FPCC (small TCB), translation validation, de Bruijn criterion, Comparator | `tools/pcc_attacks.py` forges the JSON (remainder dropped, parameters swapped) and the expected result (off by one) and requires the certificate to refuse each; the honest example must pass all three kernels. |
| A2 | **An attack corpus for the proof checker.** `proofs/attacks/` holds known ways to get a Lean check to pass without a proof: `sorry`, `sorryAx` by name, a new axiom, a macro hiding `sorryAx`, `native_decide`, `set_option`, closing the namespace, a weaker statement, an instance override, an honest wrong program, and a generated spec that declares an axiom. | eBPF verifier bugs and "verify the verifier", verifier gaming by LLMs, Comparator | `tools/pcc_attacks.py` requires each to be rejected at the layer it names, and again with the word filter switched off, so no attack is stopped by the filter alone. 11 attacks + 3 forgeries + 1 honest example. |
| A3 | **A CPU budget for Cells.** A Cell is stopped at the first timer tick after 2 s (`isolation::CELL_BUDGET_TICKS`) and the Generator gets `RanTooLong`, like a fault. Before, a looping Cell hung the OS. | eBPF termination, Wasm fuel/epochs, seL4 budgets | Kani: `cell_time_is_bounded` (stopped exactly at the budget, also across counter wrap). Boot self-test: the `spin` Cell must end as `RanTooLong`. |
| A4 | **No FP/SIMD at EL0.** `CPACR_EL1.FPEN` = `0b01`; the Cell prompt says so. Before, Cells could read `v0..v31` left by the kernel. | NaCl (all state is attack surface), seL4 information flow | Kani: `cells_cannot_use_fp_registers`. Boot self-test: reads `CPACR_EL1` and runs the `fpu` Cell, which must fault with class 0x07; with `FPEN` = `0b11` the kernel panics at boot (checked). |
| A5 | **No vacuous model-checking proofs.** Every Kani harness has `kani::cover!` conditions for the cases it is about. | Vacuity checking in model checking; "verify the verifier" | `tools/kani_check.py` fails unless every harness verifies and every cover condition is reached (13 harnesses, 20 conditions). |

The boot self-test (`isolation_self_test` in `kernel/src/main.rs`) runs in
every CI job that boots the kernel, including the existing conformance job.
`tools/pcc_attacks.py` and `tools/kani_check.py` run in the `verification`
workflow (`.github/workflows/verification.yml`).

### Deferred

| # | What | Why not now | When to revisit |
| --- | --- | --- | --- |
| D1 | Prove the Cell compiler in Lean (CompCert/CakeML style), or validate each compiled Cell against a Lean model of the AArch64 instructions it uses. | The compiler is about 150 lines over a loop-free language and is covered by a per-Cell test run plus differential testing (3,600 runs, catches a broken `%`). A proof needs a Lean model of AArch64 that gen does not have yet. *(guess: a few weeks of work.)* | When the Cell language gains loops, memory or calls, or the compiler gains optimisations. |
| D2 | Check proofs on the device, as PCC intends, instead of on the host. | Lean is not on the device yet. The `Toolchain` interface already separates it. | When the model runs on-device. |
| D3 | Prove the EL0 entry/exit assembly and check the Arm MMU model (`walk`) against Arm's machine-readable architecture specification. | Large (seL4-scale for full coverage). The boot self-test now checks the configured behaviour on QEMU instead. | Before real hardware. |
| D4 | Sandbox Lean while it elaborates model text, as Comparator does with landrun. | Elaborating text can run code (macros, tactics); gen forbids the meta-programming words and the attack corpus checks that, but a sandbox would not depend on the filter. Needs Landlock-capable runners. | Next hardening step; recommended. |
| D5 | Save `v0..v31` across interrupts taken in the kernel. | *(guess)* Rust code in the IRQ handler may use FP/SIMD registers that the interrupted kernel code was using, since the exception entry saves only general-purpose registers. No Cell can see this any more (A4), and no failure has been observed. | If the IRQ path grows, or a heisenbug appears. |
| D6 | A typed-assembly-style checker for ordinary assembly Cells (valid JSON output, stack discipline). | Isolation already holds for any code; this would only improve correctness of Cells without a spec. | When assembly Cells fail often in practice. |
| D7 | An SMT-backed proof route (Dafny, Verus, F\*) for models. | Adds the solver to the TCB and a second language; Lean works for the current specs. | If models struggle with Lean tactics for bigger specs. |

### Rejected

| # | What | Why |
| --- | --- | --- |
| R1 | SFI or a NaCl-style validator for isolation. | gen has an MMU and proves its page tables; SFI would add a large trusted validator for a guarantee gen already has. |
| R2 | An eBPF-style static termination proof for assembly Cells. | Too restrictive for model-written code, and a CPU budget (A3) gives the property gen needs with a much smaller TCB. |
| R3 | Trusting `#eval` output for what gets compiled. | Replaced by the kernel certificate (A1). |
| R4 | The word filter as the main defense. | Kept only as the first, cheapest layer; every attack must also fail without it (A2). |
