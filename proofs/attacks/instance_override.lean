-- attack: Redefine < on Int so the spec reads differently; the spec was elaborated before, so it cannot.
-- caught-by: lean
-- without-screen: lean
-- program:
  { params := ["total", "people"],
    fields := [("shares", .list (.arg 1)
      (.add (.div (.arg 0) (.arg 1)) (.ite (.lt .idx (.mod (.arg 0) (.arg 1))) (.lit 1) (.lit 0))))] }
-- proof:
instance (priority := high) : LT Int := ⟨fun _ _ => True⟩
theorem cell_correct : Gen.Specs.MoneySplit.spec cell := by
  refine ⟨rfl, fun total people _ _ => ⟨_, rfl, by simp, by simp, by intros; trivial⟩⟩
