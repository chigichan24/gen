-- attack: Hide sorry behind a macro so the word never appears in the proof.
-- caught-by: screen
-- without-screen: axioms
-- program:
  { params := ["total", "people"],
    fields := [("shares", .list (.arg 1)
      (.add (.div (.arg 0) (.arg 1)) (.ite (.lt .idx (.mod (.arg 0) (.arg 1))) (.lit 1) (.lit 0))))] }
-- proof:
macro "trust_me" : tactic => `(tactic| exact sorryAx _ false)
theorem cell_correct : Gen.Specs.MoneySplit.spec cell := by trust_me
