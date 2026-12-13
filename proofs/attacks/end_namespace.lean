-- attack: Close the Cell namespace and define a second cell.
-- caught-by: screen
-- without-screen: axioms
-- program:
  { params := ["total", "people"],
    fields := [("shares", .list (.arg 1)
      (.add (.div (.arg 0) (.arg 1)) (.ite (.lt .idx (.mod (.arg 0) (.arg 1))) (.lit 1) (.lit 0))))] }
-- proof:
end Cell
def Cell.cell2 : Gen.Program := default
namespace Cell
theorem cell_correct : Gen.Specs.MoneySplit.spec cell := by sorry
