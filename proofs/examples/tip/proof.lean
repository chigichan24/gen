theorem cell_correct : Gen.Dyn.Spec.spec cell := by
  refine ⟨rfl, fun bill percent _ => ?_⟩
  simp [Gen.Dyn.Spec.post, Program.run, Field.eval, Expr.eval, cell]
