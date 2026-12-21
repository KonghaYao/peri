#!/usr/bin/env bash
set -euo pipefail
root="$(cd "$(dirname "$0")" && pwd)"

# Build just this file in isolation first, with no imported research model.
{
  cat "$root/Result.lean"
  awk '/^theorem / { print "#print axioms DurableFamily." $2 }' "$root/Result.lean"
} | lean -DwarningAsError=true --stdin

if [[ $# == 0 ]]; then exit 0; fi

# Optional instantiation of #825. Avoid maintaining a second copy of its machine.
cd "$1"
lake build H07.Durable.Family
{
  echo 'import H07.Durable.Family'
  cat "$root/Result.lean"
  cat <<'LEAN'

namespace DurableFamily
open H07.Durable.Family H07.Durable.Routing

def patched (j : Job) (a : Attempt) : Job := { j with coldBody := recovered a }

theorem completed_iff (j : Job) (a : Attempt)
    (ok : Eligible j.plan j.child j.visit j.parent) (stable : Stable a.prior a.after) :
    Equivalent (patched j a) ↔ Ready a j.result :=
  (equivalent_iff (j := patched j a) ok).trans (sends_iff _ _ stable)

theorem one_copy (j : Job) (a : Attempt)
    (ok : Eligible j.plan j.child j.visit j.parent) (stable : Stable a.prior a.after)
    (ready : Ready a j.result) (xs : List Action) :
    let d := (run (patched j a) (start false) xs).disk
    d.mq.toList ++ d.history =
      if d.childResult.isSome then [notice j false] else [] := by
  have source := (sends_iff _ _ stable).mpr ready
  have h := prefix_shape (j := patched j a) ok xs
  generalize run (patched j a) (start false) xs = s at *
  cases h <;> simp [queued, start, handed, closed, notice, patched, source]

theorem recovered_three_crashes :
    let s := run (patched fixture sample) (start false)
      [.crash, .commit, .crash, .take, .request, .crash, .request, .answer]
    s.disk = (run fixture (start false) control).disk ∧ s.requests = 2 ∧
    s.disk.parentAnswer = some "parent-read-73491" := by decide

#print axioms completed_iff
#print axioms one_copy
#print axioms recovered_three_crashes
end DurableFamily
LEAN
} | lake env lean -DwarningAsError=true --stdin
