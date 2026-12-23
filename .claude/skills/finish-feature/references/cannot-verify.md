# Unverified Items

A reviewer may return `PASS ` with an unverified observation only when that observation is
outside the acceptance criteria. Missing evidence for a requirement requires `FAIL `. Give
the exact requirement, current revision, what was inspected, and the missing information.

For a claim requiring execution, dispatch a tool-equipped worker to run the relevant check
in the target worktree. Provide its command, output and revision to the independent reviewer.
If the evidence is already available elsewhere, identify it. If a requirement does not apply,
record the reason and cost if wrong as a ruling. Carry remaining observations to the final
review and report what remains unverified.

A real gap reopens the logical deliverable for a [bounded fix and scoped re-review](fix-loop.md).
An earlier approval does not cover changed code: identify affected downstream reviews and
gate them on the revised inputs.
