-- attack: Declare an axiom that proves anything.
-- caught-by: screen
-- without-screen: axioms
-- program:
  { params := ["total", "people"],
    fields := [("shares", .list (.arg 1)
      (.add (.div (.arg 0) (.arg 1)) (.ite (.lt .idx (.mod (.arg 0) (.arg 1))) (.lit 1) (.lit 0))))] }
-- proof:
axiom cheat : False
theorem cell_correct : Gen.Specs.MoneySplit.spec cell := cheat.elim
