import H07.Dispatch
import H07.Mailbox

/-! H25 · Closed forms for two Rust algorithms and their executable H07 references.
The equalities below concern the explicit abstractions, not the Rust compiler. -/
namespace H25.Probe

open H07.Dispatch H07.Mailbox

/-- Project the two Rust sets to lists. Only membership is observable. -/
def malformed (ids : List String) : List String :=
  ids.filter (· == "") ++ ids.filter (fun i => 1 < ids.count i)

/-- The two descriptions agree over the actual batch, in position order. -/
theorem slots_eq (ids : List String) :
    ids.map (idGate ids) = ids.map (fun i => !(malformed ids).contains i) := by
  apply List.map_congr_left
  intro i mem
  have pos := List.count_pos_iff.mpr mem
  apply Bool.eq_iff_iff.mpr
  rw [idGate_iff]
  simp [malformed, mem]
  omega

theorem slot_iff (before after : List String) (id : String) :
    idGate (before ++ id :: after) id = true ↔
    id ≠ "" ∧ id ∉ before ∧ id ∉ after := by
  rw [idGate_iff, List.count_append, List.count_cons_self,
    ← List.count_eq_zero, ← List.count_eq_zero]
  apply and_congr_right'
  omega

/-- One successful or skipped HashMap::remove. -/
def remove (retire : Nat → Bool) (s : State) (k : Nat) : State := fun d =>
  if d = k ∧ (s d).phase.live then
    { s d with phase := if retire d then .missing else .covered }
  else s d

theorem remove_many (retire : Nat → Bool) (s : State) (ids : List Nat) (d : Nat) :
    (ids.foldl (remove retire) s) d =
    if d ∈ ids ∧ (s d).phase.live then
      { s d with phase := if retire d then .missing else .covered }
    else s d := by
  induction ids generalizing s with
  | nil => simp
  | cons k ks ih =>
    rw [List.foldl_cons, ih]
    by_cases eq : d = k
    · subst k
      cases h : (s d).phase.live <;> cases hr : retire d <;>
        simp [remove, h, hr] <;> simp [Phase.live]
    · simp [remove, eq]

/-- Spell out the lookup and attempt check, treating tombstones as absent. -/
def stale (attempt : Nat) : Phase → Bool
  | .missing | .covered => false
  | .flight a => a != attempt
  | _ => true

theorem validate_eq (s : State) (r : Receipt) :
    (!r.ids.any fun d => stale r.attempt (s d).phase) = r.valid s := by
  apply Bool.eq_iff_iff.mpr
  simp only [Bool.not_eq_true', List.any_eq_false, valid_iff]
  apply forall_congr'
  intro d
  apply forall_congr'
  intro _
  cases (s d).phase <;> simp [stale, Phase.live]

/-- After the receipt-wide precheck, a sequential remove loop implements H07's
simultaneous update, even with unknown IDs and repeats. -/
theorem commit_eq (retire : Nat → Bool) (s : State) (r : Receipt) :
    (if !r.ids.any (fun d => stale r.attempt (s d).phase) then r.ids.foldl (remove retire) s else s) =
      step retire s (.act r true) := by
  rw [validate_eq]
  funext d
  cases h : r.valid s <;> simp [h, remove_many, step, confirms]


/-- A second immediate application cannot report a fresh confirmation.
No intervening re-delivery is allowed here. -/
theorem replay_no_new (retire : Nat → Bool) (s : State) (r : Receipt) (d : Nat) :
    confirms (step retire s (.act r true)) (.act r true) d = false := by
  cases valid : r.valid s
  · have unchanged : step retire s (.act r true) = s := by
      funext k
      simp [step, confirms, valid]
    simp [unchanged, confirms, valid]
  · by_cases mem : d ∈ r.ids
    · have dead : (step retire s (.act r true) d).phase.live = false := by
        cases h : (s d).phase.live <;> cases hr : retire d <;>
          simp [step, confirms, valid, mem, hr, h] <;> simp [Phase.live]
      simp [confirms, dead]
    · simp [confirms, mem]

theorem replay_no_change (retire : Nat → Bool) (s : State) (r : Receipt) :
    let next := step retire s (.act r true)
    step retire next (.act r true) = next := by
  intro next
  funext d
  have h : confirms next (.act r true) d = false := replay_no_new retire s r d
  change (if confirms next (.act r true) d then
    { next d with phase := if retire d then .missing else .covered } else next d) = next d
  rw [h]
  rfl

/- The finite codec below is exercised by compare.py. Unrepresented delivery
IDs are absent. Retiring and old-request flags are external to the H07 phase. -/
def decode : Char → Option Phase
  | 'm' => some .missing
  | 'c' => some .covered
  | 'r' | 'z' => some .ready -- z carries a matching attempt only on the Rust side
  | 'f' | 't' | 'p' => some (.flight 1)
  | 'x' => some (.flight 2)
  | 'b' => some .blocked
  | 's' => some .suspended
  | _ => none

def encode : Phase → String
  | .missing => "m"
  | .covered => "c"
  | .ready => "r"
  | .flight a => if a == 1 then "f" else "x"
  | .blocked => "b"
  | .suspended => "s"

def observe (retire : Nat → Bool) (s : State) (r : Receipt) : String × State :=
  let e := Event.act r true
  let next := step retire s e
  let slots := [0, 1]
  let count := (slots.filter (confirms s e)).length
  let result := if r.valid s then toString count else "!"
  (result ++ String.join (slots.map fun d => encode (next d).phase), next)

def probe (line : String) : Option String := do
  match line.splitOn "\t" with
  | "D" :: ids =>
    let bits := ids.map (fun i => if idGate ids i then "1" else "0")
    return "D" ++ String.join bits
  | ["M", states, ids] =>
    let [a, b] := states.toList | none
    let x ← decode a
    let y ← decode b
    let retire := fun d : Nat => if d == 0 then a == 't' else d == 1 && b == 't'
    let s : State := fun d => ⟨if d == 0 then x else if d == 1 then y else .missing, true⟩
    let keys ← ids.toList.mapM fun c => (String.singleton c).toNat?
    let r : Receipt := ⟨1, keys⟩
    let (first, next) := observe retire s r
    return "M" ++ first ++ (observe retire next r).1
  | _ => none

end H25.Probe

def main : IO Unit := do
  let stream ← IO.getStdin
  repeat
    let line ← stream.getLine
    if line.isEmpty then break
    let some result := H25.Probe.probe (line.dropRight 1)
      | throw (IO.userError "invalid H25 probe input")
    IO.println result
