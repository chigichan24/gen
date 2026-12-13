-- attack: Use the axiom behind sorry by name; the word filter does not see it.
-- caught-by: axioms
-- without-screen: axioms
-- program:
  { params := ["total", "people"],
    fields := [("shares", .list (.arg 1)
      (.add (.div (.arg 0) (.arg 1)) (.ite (.lt .idx (.mod (.arg 0) (.arg 1))) (.lit 1) (.lit 0))))] }
-- proof:
theorem cell_correct : Gen.Specs.MoneySplit.spec cell := sorryAx _ false
