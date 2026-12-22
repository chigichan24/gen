/-!
# Where a frame's lines start

`Raw10` in kernel/src/develop.rs finds line `y` of a camera frame at
`y * stride`. Kani proves that no pixel is read outside the buffer, given
that a line starts no later than the last one (`pixels_stay_inside`).
That step compares two products of unknowns, which is hard for a SAT
solver and immediate here.
-/

namespace Gen.Layout

/-- A line inside the frame starts no later than the last line. -/
theorem line_start_le_last {y height : Nat} (stride : Nat) (h : y < height) :
    y * stride ≤ (height - 1) * stride :=
  Nat.mul_le_mul_right stride (by omega)

/-- `y` and `stride` come from `u32`s, so the product fits in 64 bits:
the kernel's `usize` multiplication is the one above. -/
theorem line_start_fits {y stride : Nat} (hy : y < 2 ^ 32) (hs : stride < 2 ^ 32) :
    y * stride < 2 ^ 64 :=
  calc y * stride ≤ (2 ^ 32 - 1) * (2 ^ 32 - 1) :=
        Nat.mul_le_mul (by omega) (by omega)
    _ < 2 ^ 64 := by decide

end Gen.Layout
