import H32.Cost

/-! Calibration for scripts/edit_matrix.py only. One numbered view of 128
ASCII lines of width 128. Eight independent edits at ranks 0,16,...,112.
Each prefix uses m bytes, 5 ≤ m ≤ 128. JSON metacharacters are excluded. -/
namespace H32.Matrix
open Cost

def common : Exchange := ⟨18,16916⟩

def literal (m : Nat) : List Exchange :=
  common :: List.replicate 8 ⟨50+m+m, 0⟩

-- Header in both read response and write receipt. Numbered row overheads
-- use the actual decimal widths of the eight deterministic positions.
def snap : List Exchange :=
  [⟨common.request, common.response+10⟩, ⟨10+8*128+112,10⟩]

def patch : List Exchange := [common, ⟨50+8*(128+128+7),0⟩]

def score (fee : Nat) := bill ⟨1,1,fee⟩

theorem totals (m fee : Nat) :
    score fee (literal m) = 17334 + 16*m + 9*fee ∧
    score fee snap = 18100 + 2*fee ∧ score fee patch = 19088 + 2*fee := by
  simp [score, bill, literal, common, snap, patch, charge, List.map_replicate,
    List.sum_replicate_nat]
  omega

theorem frontier (m fee : Nat) :
    (score fee (literal m) < score fee snap ↔ 16*m + 7*fee < 766) ∧
    (score fee snap < score fee (literal m) ↔ 766 < 16*m + 7*fee) ∧
    score fee snap < score fee patch := by
  obtain ⟨a,b,c⟩ := totals m fee
  omega

theorem first_width (m : Nat) :
    (bill bytes (literal m) < bill bytes snap ↔ m ≤ 47) ∧
    (bill bytes snap < bill bytes (literal m) ↔ 48 ≤ m) := by
  change (score 0 (literal m) < score 0 snap ↔ _) ∧
    (score 0 snap < score 0 (literal m) ↔ _)
  obtain ⟨a,b,_⟩ := frontier m 0
  omega

theorem fee_tie : score 98 (literal 5) = score 98 snap := by decide

/-- A concrete reversal, including the cost of all eight mandatory views.
No intermediate view is allowed to be skipped in the second schedule. -/
theorem reread_flip :
    let l := List.replicate 8 (Exchange.mk 306 0)
    let r := List.replicate 8 (Exchange.mk 195 6)
    let tagged := Exchange.mk common.request (common.response + 384)
    bill bytes (tagged :: r) < bill bytes (common :: l) ∧
    bill bytes (List.replicate 8 common ++ l) < bill bytes (List.replicate 8 tagged ++ r) := by
  decide

end H32.Matrix
