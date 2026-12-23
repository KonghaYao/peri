import AgentKernel.Round
import H26.Prompt

/-! Project a completed kernel batch to H26's prompt-level observation.
The input is the full raw batch, including unresolved and duplicate calls.
An entire positional review is compiled into the kernel's per-call permit. -/
namespace H26.Tools
open H26.Prompt

theorem ids_sublist (f : Frame) (cs xs : List Call) :
    ((xs.filterMap (bind f.pinned cs)).map Bound.id).Sublist (xs.map Call.id) := by
  induction xs with
  | nil => exact List.Sublist.refl _
  | cons c xs ih =>
    cases h : bind f.pinned cs c with
    | none => simpa [h] using ih.cons c.id
    | some b =>
      have same : b.id = c.id := by
        unfold Prompt.bind at h
        split at h
        · contradiction
        split at h
        · split at h
          · obtain rfl := Option.some.inj h
            rfl
          · contradiction
        · contradiction
      simpa [h, same] using ih.cons₂ c.id

theorem count_nodup (xs : List String) (bound : ∀ id, xs.count id ≤ 1) : xs.Nodup := by
  induction xs with
  | nil => simp
  | cons x xs ih =>
    rw [List.nodup_cons]
    constructor
    · have le := bound x
      simp at le
      exact fun mem => Nat.ne_of_gt (List.count_pos_iff.mpr mem) le
    · apply ih
      intro id
      exact Nat.le_trans ((List.Sublist.cons x (List.Sublist.refl xs)).count_le id) (bound id)

theorem unique_ids (f : Frame) (cs : List Call) :
    ((proposals f cs).map Bound.id).Nodup := by
  apply count_nodup
  intro id
  by_cases mem : id ∈ (proposals f cs).map Bound.id
  · obtain ⟨b, hb, rfl⟩ := List.mem_map.mp mem
    obtain ⟨c, _, _, once, _, _, _, _, rfl⟩ := origin hb
    exact Nat.le_trans ((ids_sublist f cs cs).count_le c.id) (Nat.le_of_eq once)
  · simp [List.count_eq_zero_of_not_mem mem]

def decision (id : String) : List Bound → List (Option Call) → Option Call
  | b :: bs, a :: answers => if b.id = id then a else decision id bs answers
  | _, _ => none

theorem filterMap_congr {f g : Bound → Option Bound} {xs : List Bound}
    (eq : ∀ x ∈ xs, f x = g x) : xs.filterMap f = xs.filterMap g := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    rw [List.filterMap_cons, List.filterMap_cons, eq x (by simp), ih (fun t h => eq t (by simp [h]))]

/-- Missing responses decline and surplus responses have no proposal. -/
theorem positional (bs : List Bound) (answers : List (Option Call))
    (uniq : (bs.map Bound.id).Nodup) :
    bs.filterMap (fun b => accept (b, decision b.id bs answers)) =
      (bs.zip answers).filterMap accept := by
  induction bs generalizing answers with
  | nil => rfl
  | cons b bs ih =>
    rw [List.map_cons, List.nodup_cons] at uniq
    cases answers with
    | nil => simp [decision, accept]
    | cons a answers =>
      rw [List.filterMap_cons, List.zip_cons_cons, List.filterMap_cons, ← ih _ uniq.2]
      have tail :
          bs.filterMap (fun t => accept (t, decision t.id (b :: bs) (a :: answers))) =
          bs.filterMap (fun t => accept (t, decision t.id bs answers)) := by
        apply filterMap_congr
        intro t ht
        have ne : b.id ≠ t.id := fun eq => uniq.1 (List.mem_map.mpr ⟨t, ht, eq.symm⟩)
        simp [decision, ne]
      rw [tail, decision, if_pos rfl]

open AgentKernel

def raw (c : Call) : Dispatch.Call := ⟨c.id, c.name, c.args⟩

def resolve (tools : List Tool) (c : Dispatch.Call) : Option Dispatch.Target :=
  match tools.filter (fun t => t.keys.contains c.name) with
  | [t] => if t.visible then some ⟨t.target.source, t.target.name⟩ else none
  | _ => none

def adapt (f : Frame) (cs : List Call) : Dispatch.Batch :=
  let bs := proposals f cs
  ⟨resolve f.pinned, cs.map raw, fun c _ => (decision c.id bs (f.review bs)).map raw⟩

def observe (g : Dispatch.Grant) : Bound :=
  ⟨g.applied.id, ⟨g.target.source, g.target.policyName⟩, g.applied.args⟩

theorem check (f : Frame) (cs : List Call) (c : Call) :
    (Dispatch.check (adapt f cs) (raw c)).map observe =
      (Prompt.bind f.pinned cs c).bind (fun b =>
        accept (b, decision b.id (proposals f cs) (f.review (proposals f cs)))) := by
  have ids : (cs.map raw).map Dispatch.Call.id = cs.map Call.id := by
    rw [List.map_map]
    rfl
  by_cases gate : c.id = "" ∨ (cs.map Call.id).count c.id ≠ 1
  · have bad : Dispatch.idGate (cs.map Call.id) c.id = false := by
      rw [Bool.eq_false_iff]
      intro ok
      obtain ⟨nonempty, once⟩ := (Dispatch.idGate_iff _ _).mp ok
      exact gate.elim nonempty (fun ne => ne once)
    simp [Dispatch.check, adapt, ids, raw, bad, Prompt.bind, gate]
  · have good : Dispatch.idGate (cs.map Call.id) c.id = true := by
      rw [Dispatch.idGate_iff]
      simpa using gate
    simp only [Dispatch.check, adapt, ids, Prompt.bind, if_neg gate, raw, good, resolve]
    simp
    split
    · rename_i t he
      rw [he]
      cases vis : t.visible
      · simp [vis]
      · cases auth : decision c.id (proposals f cs) (f.review (proposals f cs)) with
        | none => simp [accept, auth, vis]
        | some a =>
          simp [accept, raw, observe, auth, vis]
          split
          next ok => simp [ok.1]
          · rfl
    · simp

theorem dispatch_eq (f : Frame) (cs : List Call) :
    (Dispatch.dispatch (adapt f cs)).map observe = dispatch f (proposals f cs) := by
  rw [dispatch, ← positional _ _ (unique_ids f cs), Dispatch.dispatch, List.map_filterMap]
  change ((cs.map raw).filterMap _) = _
  rw [List.filterMap_map]
  conv => rhs; arg 2; unfold proposals
  rw [List.filterMap_filterMap]
  exact congrArg (fun k => cs.filterMap k) (funext (check f cs))

/-- Replacing the reviewer does not change which proposals are submitted. -/
theorem all_permits_iff (f : Frame) (xs ys : List Call) :
    (∀ review,
      (Dispatch.dispatch (adapt { f with review } xs)).map observe =
      (Dispatch.dispatch (adapt { f with review } ys)).map observe) ↔
      proposals f xs = proposals f ys := by
  simp only [dispatch_eq]
  exact all_reviews_iff f xs ys

def history (rows : List Joint.Row) : History := rows.map (fun r => r.2.map observe)

/-- Check only the input of each completed batch. The world sees the actual
preceding observations. Nothing here constrains the current row's output. -/
inductive Planned (world : World) (m : Planner) (prompt : String) : List Joint.Row → Prop
  | nil : Planned world m prompt []
  | snoc {rows} (prev : Planned world m prompt rows) (r : Joint.Row)
      (input : let h := history rows; let f := world h
               r.1 = adapt f (m prompt h f)) :
      Planned world m prompt (rows ++ [r])

theorem simulate {world m prompt rows} (inputs : Planned world m prompt rows)
    (exactRows : ∀ r ∈ rows, r.2 = Dispatch.dispatch r.1) :
    history rows = run world m prompt rows.length := by
  induction inputs with
  | nil => rfl
  | @snoc rows prev r input ih =>
    have this := exactRows r (by simp)
    have past := ih (fun x hx => exactRows x (by simp [hx]))
    dsimp only at input
    rw [List.length_append, List.length_singleton, run, ← past]
    change (rows ++ [r]).map (fun t => t.2.map observe) = _
    rw [List.map_append, List.map_singleton, this, input, dispatch_eq]
    rfl

theorem trace_eq {b retire base s p ms rows world m prompt}
    (tr : Joint.Trace b retire base s p ms rows) (inputs : Planned world m prompt rows) :
    history rows = run world m prompt s.acts := by
  rw [simulate inputs (Core.exact_batches tr), (Joint.composed tr).2.1]

theorem trace_safe {b retire base s p ms rows world m prompt}
    (tr : Joint.Trace b retire base s p ms rows) (inputs : Planned world m prompt rows)
    (limit : Policy) (pin : ∀ h, Safe limit h → Refines limit (world h)) :
    Safe limit (history rows) := by
  rw [trace_eq tr inputs]
  exact all_prefixes _ _ pin _ _ _

/-- The replacement theorem concerns completed rows, so the two observations
must agree on their Act count. They can have different MQ traffic. -/
theorem trace_replace {b retire base s p ms rows world m x b' retire' base' s' p' ms' rows' m' y}
    (tr : Joint.Trace b retire base s p ms rows) (inputs : Planned world m x rows)
    (tr' : Joint.Trace b' retire' base' s' p' ms' rows') (inputs' : Planned world m' y rows')
    (same : s.acts = s'.acts)
    (agree : ∀ i < s.acts, let h := run world m x i; let f := world h
                          proposals f (m x h f) = proposals f (m' y h f)) :
    history rows = history rows' := by
  rw [trace_eq tr inputs, trace_eq tr' inputs', ← same]
  exact replace _ _ _ _ _ _ agree

/-- Every finite prompt run has a realization, using ordinary turns without
incoming messages. The model supplies each answer, not a tool success claim. -/
theorem reachable (world : World) (m : Planner) (prompt : String)
    (base : Joint.Session) (retire : Nat → Bool) (b n : Nat) (enough : n ≤ b) :
    ∃ ms rows, Joint.Trace b retire base ⟨.receive, n, n⟩ none ms rows ∧
      Planned world m prompt rows ∧ history rows = run world m prompt n := by
  induction n with
  | zero => exact ⟨[], [], Joint.Trace.start, .nil, rfl⟩
  | succ n ih =>
    obtain ⟨ms, rows, tr, past, _⟩ := ih (by omega)
    let f := world (history rows)
    let batch := adapt f (m prompt (history rows) f)
    have act := Round.advance tr (by omega) ⟨batch, n, [], []⟩ true
    have inputs := Planned.snoc past (batch, Dispatch.dispatch batch) rfl
    exact ⟨_, _, act, inputs, trace_eq act inputs⟩

theorem positional_witness :
    let cs : List Call := [⟨"x", "show", "x"⟩, ⟨"y", "write", "y"⟩]
    let reversed := { both with review := fun bs => (pass bs).reverse }
    let edited := { both with review := fun _ => [some ⟨"x", "Read", "edited"⟩] }
    (Dispatch.dispatch (adapt both cs)).map observe =
      [⟨"x", readTool.target, "x"⟩, ⟨"y", writeTool.target, "y"⟩] ∧
    Dispatch.dispatch (adapt reversed cs) = [] ∧
    (Dispatch.dispatch (adapt edited cs)).map observe = [⟨"x", readTool.target, "edited"⟩] ∧
    (Dispatch.dispatch (adapt both (cs ++ [⟨"x", "missing", ""⟩]))).map observe =
      [⟨"y", writeTool.target, "y"⟩] := by decide

end H26.Tools
