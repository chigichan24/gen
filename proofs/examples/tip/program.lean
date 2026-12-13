  { params := ["bill", "percent"],
    fields := [("tip", .int (.div (.mul (.arg 0) (.arg 1)) (.lit 100))),
               ("total", .int (.add (.arg 0) (.div (.mul (.arg 0) (.arg 1)) (.lit 100))))] }
