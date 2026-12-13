/-!
# Proof-carrying Cells: the language

A proof-carrying Cell is a `Gen.Program`: a small, total language for
Functions that compute integers from integer arguments. The model writes a
program and a proof that it meets the Function's spec; Lean checks the proof,
and `tools/pcc.py` compiles the same program to AArch64.

This file is trusted: it fixes what a program means. `tools/pcc.py` must
compile every construct to code that computes exactly `eval`, or stops the
Cell with an error (on 64-bit overflow, or a result too large for the
buffer). See docs/verification.md.
-/

namespace Gen

/-- Integer expressions. Inside `Field.list`, `idx` is the element's
position (0, 1, ...); elsewhere it is 0. -/
inductive Expr where
  | lit : Int → Expr
  /-- The program's `n`-th parameter, in `Program.params` order. -/
  | arg : Nat → Expr
  | idx : Expr
  | add : Expr → Expr → Expr
  | sub : Expr → Expr → Expr
  | mul : Expr → Expr → Expr
  /-- Lean's `/` on `Int`: rounds toward negative infinity for positive
  divisors (Euclidean division); `x / 0 = 0`. -/
  | div : Expr → Expr → Expr
  /-- Lean's `%` on `Int`: `x % 0 = x`. -/
  | mod : Expr → Expr → Expr
  /-- `1` if `a < b`, else `0`. -/
  | lt : Expr → Expr → Expr
  /-- `1` if `a = b`, else `0`. -/
  | eq : Expr → Expr → Expr
  /-- `ite c a b` is `a` if `c ≠ 0`, else `b`. -/
  | ite : Expr → Expr → Expr → Expr
  deriving Repr, Inhabited

/-- A field of the JSON object a program returns. -/
inductive Field where
  | int : Expr → Field
  /-- `list len elem`: a list of `len` integers (none if `len ≤ 0`); element
  `i` is `elem` with `idx = i`. -/
  | list : Expr → Expr → Field
  deriving Repr, Inhabited

/-- A Function implementation: integer parameters (read by name from the
JSON arguments) and the fields of the JSON object it returns. -/
structure Program where
  params : List String
  fields : List (String × Field)
  deriving Repr, Inhabited

inductive Value where
  | int : Int → Value
  | list : List Int → Value
  deriving Repr, DecidableEq

def Expr.eval (args : List Int) (i : Int) : Expr → Int
  | .lit n => n
  | .arg k => args.getD k 0
  | .idx => i
  | .add a b => a.eval args i + b.eval args i
  | .sub a b => a.eval args i - b.eval args i
  | .mul a b => a.eval args i * b.eval args i
  | .div a b => a.eval args i / b.eval args i
  | .mod a b => a.eval args i % b.eval args i
  | .lt a b => if a.eval args i < b.eval args i then 1 else 0
  | .eq a b => if a.eval args i = b.eval args i then 1 else 0
  | .ite c a b => if c.eval args i ≠ 0 then a.eval args i else b.eval args i

def Field.eval (args : List Int) : Field → Value
  | .int e => .int (e.eval args 0)
  | .list len e => .list ((List.range (len.eval args 0).toNat).map fun (i : Nat) => e.eval args (Int.ofNat i))

/-- What the program returns for `args` (in `params` order), as the list of
JSON fields it writes. -/
def Program.run (p : Program) (args : List Int) : List (String × Value) :=
  p.fields.map fun (name, f) => (name, f.eval args)

/-! ## Export for the compiler (trusted) -/

def jsonStr (s : String) : String :=
  "\"" ++ (s.toList.map fun c =>
    if c = '"' then "\\\"" else if c = '\\' then "\\\\" else c.toString).foldl (· ++ ·) "" ++ "\""

def Expr.toJson : Expr → String
  | .lit n => s!"[\"lit\",{n}]"
  | .arg k => s!"[\"arg\",{k}]"
  | .idx => "[\"idx\"]"
  | .add a b => s!"[\"add\",{a.toJson},{b.toJson}]"
  | .sub a b => s!"[\"sub\",{a.toJson},{b.toJson}]"
  | .mul a b => s!"[\"mul\",{a.toJson},{b.toJson}]"
  | .div a b => s!"[\"div\",{a.toJson},{b.toJson}]"
  | .mod a b => s!"[\"mod\",{a.toJson},{b.toJson}]"
  | .lt a b => s!"[\"lt\",{a.toJson},{b.toJson}]"
  | .eq a b => s!"[\"eq\",{a.toJson},{b.toJson}]"
  | .ite c a b => s!"[\"ite\",{c.toJson},{a.toJson},{b.toJson}]"

def Field.toJson : Field → String
  | .int e => s!"[\"int\",{e.toJson}]"
  | .list n e => s!"[\"list\",{n.toJson},{e.toJson}]"

def Program.toJson (p : Program) : String :=
  let params := ",".intercalate (p.params.map jsonStr)
  let fields := ",".intercalate (p.fields.map fun (k, f) => s!"[{jsonStr k},{f.toJson}]")
  s!"\{\"params\":[{params}],\"fields\":[{fields}]}"

def Value.toJson : Value → String
  | .int n => toString n
  | .list xs => "[" ++ ",".intercalate (xs.map toString) ++ "]"

def resultJson (out : List (String × Value)) : String :=
  "{" ++ ",".intercalate (out.map fun (k, v) => jsonStr k ++ ":" ++ v.toJson) ++ "}"

end Gen
