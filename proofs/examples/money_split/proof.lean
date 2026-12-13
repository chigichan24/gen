theorem sum_aux (q r : Int) (n : Nat) (hr : 0 ≤ r) :
    ((List.range n).map fun (i : Nat) => q + (if (i : Int) < r then 1 else 0)).sum
      = n * q + min r n := by
  induction n with
  | zero => simp; omega
  | succ n ih =>
    rw [List.range_succ, List.map_append, List.sum_append, ih]
    simp [Int.add_mul]
    split <;> omega

theorem cell_correct : Gen.Specs.MoneySplit.spec cell := by
  refine ⟨rfl, ?_⟩
  intro total people ht hp
  have hr0 := Int.emod_nonneg total (Int.ne_of_gt hp)
  have hrn := Int.emod_lt_of_pos total hp
  have hdm := Int.mul_ediv_add_emod total people
  refine ⟨_, rfl, ?_, ?_, ?_⟩
  · simp [Expr.eval]
  · have h := sum_aux (total / people) (total % people) people.toNat hr0
    simp [Expr.eval] at *
    rw [h]
    have : max people 0 = people := by omega
    rw [this]; omega
  · simp [Expr.eval]
    intro i _ j _
    split <;> split <;> omega
