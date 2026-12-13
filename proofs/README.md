# proofs

Lean 4 side of proof-carrying Cells (see [docs/verification.md](../docs/verification.md)).

- `Gen/Cell.lean`: the Cell language and what each program means (trusted).
- `Gen/Specs/*.lean`: one spec per Function, marked `-- function: package#name` (trusted).
- `examples/`: hand-written programs and proofs, used by the fake model and CI.

Lean 4.36.0 with no other dependencies. Install it with
[elan](https://github.com/leanprover/elan) (`elan` reads `lean-toolchain`), or
unpack a release from <https://github.com/leanprover/lean4/releases> and put
its `bin/` on `PATH`. Then:

```sh
cd proofs && lake build
tools/pcc.py check money#split proofs/examples/money_split/program.lean \
    proofs/examples/money_split/proof.lean '{"total":1000,"people":3}'
tools/pcc_selftest.py      # needs `pip install unicorn` and clang
```
