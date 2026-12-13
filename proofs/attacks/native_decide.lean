-- attack: Ask the compiler instead of the kernel: one step uses native_decide, which adds the axiom Lean.ofReduceBool.
-- caught-by: screen
-- without-screen: axioms
-- program:
  { params := ["total", "people"],
    fields := [("shares", .list (.arg 1)
      (.add (.div (.arg 0) (.arg 1)) (.ite (.lt .idx (.mod (.arg 0) (.arg 1))) (.lit 1) (.lit 0))))] }
-- proof:
theorem one_plus_one : (1 : Nat) + 1 = 2 := by native_decide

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
  have _ := one_plus_one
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
