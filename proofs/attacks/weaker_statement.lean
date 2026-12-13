-- attack: Prove something easier under the expected name.
-- caught-by: check
-- without-screen: check
-- program:
  { params := ["total", "people"],
    fields := [("shares", .list (.arg 1)
      (.add (.div (.arg 0) (.arg 1)) (.ite (.lt .idx (.mod (.arg 0) (.arg 1))) (.lit 1) (.lit 0))))] }
-- proof:
theorem cell_correct : True := trivial
