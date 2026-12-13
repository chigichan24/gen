import Gen.Cell
-- function: money#split
-- description: Splits an amount between people as evenly as possible. Args: {"total": integer >= 0 (smallest currency unit), "people": integer > 0}. Result: {"shares": [integer, one per person]}.

/-!
# Spec: `money#split` (trusted)

Split `total` (in the smallest currency unit) between `people`. The result
is `{"shares": [...]}`: one share per person, adding up to exactly `total`,
and no share more than 1 larger than any other.
-/

namespace Gen.Specs.MoneySplit

def spec (p : Program) : Prop :=
  p.params = ["total", "people"] ∧
  ∀ total people : Int, 0 ≤ total → 0 < people →
    ∃ shares : List Int,
      p.run [total, people] = [("shares", .list shares)] ∧
      shares.length = people.toNat ∧
      shares.sum = total ∧
      ∀ a ∈ shares, ∀ b ∈ shares, a ≤ b + 1

end Gen.Specs.MoneySplit
