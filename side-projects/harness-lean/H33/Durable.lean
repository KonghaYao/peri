import H07.Durable.FamilyResult

/-! The cold ACP handoff keeps the inherited payloads, including excluded
ones. Before the child runs, only its own rows have been filtered. Messages
are in snapshot order, ancestors first. Compare membership, not set order. -/
namespace H33.Durable
open DurableFamily

def loadedSeen (prior : List Message) : List Nat :=
  ((prior.filter fun m => m.inherited || !m.excluded).filter Message.ai).map Message.id

def loadedLatest (prior after : List Message) :=
  (active after).reverse.find? fun m =>
    m.ai && !(loadedSeen prior).contains m.id && m.text != ""

theorem captured_extra :
    let xs : List Message := [⟨1, true, true, true, "archived"⟩]
    seen xs = [] ∧ loadedSeen xs = [1] := by decide

def NoRevival (prior after : List Message) : Prop :=
  ∀ m ∈ after, m.excluded = false → ∀ old ∈ prior, old.excluded = true → old.id ≠ m.id

/-- Only old excluded IDs can account for a change of membership. -/
theorem live_ids {prior after : List Message} (h : NoRevival prior after)
    {m : Message} (hm : m ∈ after) (live : m.excluded = false) :
    m.id ∈ loadedSeen prior ↔ m.id ∈ seen prior := by
  simp only [loadedSeen, seen, active, List.mem_map, List.mem_filter,
    Bool.or_eq_true, Bool.not_eq_true']
  constructor
  · rintro ⟨x, ⟨⟨hx, _⟩, ha⟩, eq⟩
    exact ⟨x, ⟨⟨hx, Bool.eq_false_iff.mpr (fun ex => h m hm live x hx ex eq)⟩,
      ha⟩, eq⟩
  · rintro ⟨x, ⟨⟨hx, he⟩, ha⟩, eq⟩
    exact ⟨x, ⟨⟨hx, Or.inr he⟩, ha⟩, eq⟩

theorem selection_preserved {prior after : List Message} (h : NoRevival prior after) :
    loadedLatest prior after = coldLatest prior after := by
  rw [loadedLatest, coldLatest, ← List.head?_filter, ← List.head?_filter]
  apply congrArg List.head?
  apply List.filter_congr
  intro m hm
  rw [List.mem_reverse, active, List.mem_filter, Bool.not_eq_true'] at hm
  simp [live_ids h hm.1 hm.2]

/-- Recover the original warm/cold comparison through the new observation. -/
theorem also_warm {prior after : List Message} (h : Stable prior after) :
    loadedLatest prior after = latest prior after :=
  (selection_preserved h.noRevival).trans (projection h)

/-- Observe the exact field emitted after the prompt and envelope checks.
No assumption about how the envelope check decides is necessary. -/
def loadedRecovered (a : Attempt) : Option String :=
  if a.turn.accepted then
    (loadedLatest a.prior a.after).bind fun m => if a.fits m.text then some m.text else none
  else none

theorem output_preserved (a : Attempt) (h : NoRevival a.prior a.after) :
    loadedRecovered a = recovered a := by
  unfold loadedRecovered recovered
  rw [selection_preserved h]
  cases a.turn.accepted <;> cases coldLatest a.prior a.after <;> rfl

/-- A non-empty common selection. The stronger assumptions are satisfiable. -/
theorem nonempty :
    let x : Message := ⟨1, true, true, true, "archived"⟩
    let y : Message := ⟨2, false, true, false, "answer"⟩
    Stable [x] [x,y] ∧ (loadedLatest [x] [x,y]).map Message.text = some "answer" := by
  constructor
  · constructor <;> simp
  · decide

/-- Deliberately violate frozen and noRevival. This is not a claim about reachability. -/
theorem revived_ancestor :
    let x : Message := ⟨1, true, true, true, "archived"⟩
    let y : Message := ⟨1, true, true, false, "archived"⟩
    (loadedLatest [x] [y]).map Message.text = none ∧ (coldLatest [x] [y]).map Message.text = some "archived" := by
  decide

end H33.Durable
