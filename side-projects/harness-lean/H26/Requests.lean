import AgentKernel.Core
import H26.Information
import H26.Cost

/-! The request observation is the chronological list of Reason answers
recorded by the kernel. A receipt tracks protected IDs, not message bodies
or all provider calls. Usage is supplied separately for each occurrence. -/
namespace H26.Requests

open AgentKernel AgentKernel.Joint

abbrev Key := Nat × List Nat

def keys (ms : List Delivery.Event) : List Key :=
  ms.filterMap fun
    | .capture r => some (r.attempt, r.ids)
    | _ => none

/-- An answered request may outlive its Act. Even after an interrupt the
one outstanding capture must not disappear from a request-based ledger. -/
theorem answer_count {b retire base s packet ms rows}
    (tr : Trace b retire base s packet ms rows) :
    rows.length ≤ (keys ms).length ∧ (keys ms).length ≤ rows.length + 1 ∧
    (s.pc ≠ .stopped → (keys ms).length = rows.length + packet.isSome.toNat) := by
  induction tr with
  | start => simp [keys, Control.start]
  | @advance s t ms rows e _ _ _ _ ok ih =>
    have live : s.pc ≠ .stopped := by
      intro stop
      simp [Control.step, stop] at ok
    have unchanged : keys (record ms e) = keys ms := by
      cases e <;> simp [record, keys, List.filterMap_append]
    rw [unchanged]
    exact ⟨ih.1, ih.2.1, fun _ => ih.2.2 live⟩
  | transaction _ _ _ _ _ ih | full _ _ ih =>
    simpa [keys, List.filterMap_append] using ih
  | @answer s t ms rows _ ok a ih =>
    have live : s.pc ≠ .stopped := by
      intro stop
      simp [Control.step, stop] at ok
    have eq : (keys ms).length = rows.length := by simpa using ih.2.2 live
    simp [keys] at eq
    simp [keys, List.filterMap_append, eq]
  | @applied s t ms rows p _ ok _ ih =>
    have live : s.pc ≠ .stopped := by
      intro stop
      simp [Control.step, stop] at ok
    have eq : (keys ms).length = rows.length + 1 := ih.2.2 live
    simp [keys] at eq
    simp [keys, List.filterMap_append, eq]
  | @interrupted s t ms rows p _ reason ok ih =>
    have stop : t.pc = .stopped := by
      rcases s with ⟨phase, used, acts⟩
      cases phase <;> simp [Control.step] at ok <;> subst t <;> rfl
    have unchanged : keys (reason.cleanup ms) = keys ms := by
      cases reason <;> simp [Exit.cleanup, keys, List.filterMap_append]
    rw [unchanged]
    exact ⟨ih.1, ih.2.1, fun live => absurd stop live⟩

/-- Sum the observation gap across cold starts. The host authorizes
each segment separately, and the next start retains its durable store. -/
theorem chain_count {owner retire q segments} (ok : Core.Chain owner retire q segments) :
    let acts := (segments.map fun s => s.control.acts).sum
    let captures := (segments.flatMap fun s => keys s.events).length
    acts ≤ captures ∧ captures ≤ acts + segments.length := by
  induction segments generalizing q with
  | nil => simp
  | cons s ss ih =>
    obtain ⟨valid, tail⟩ := ok
    have one := answer_count valid
    have more := ih tail
    have count := (Core.safe_segment valid).2.1
    simp only [List.map_cons, List.sum_cons, List.flatMap_cons, List.length_append,
      List.length_cons] at more ⊢
    omega

abbrev Line := Key × Option Cost.Usage

/-- Repeated keys stay separate. The extractor must supply occurrence
order and independently resolve provider identities before this check. -/
def observed (ms : List Delivery.Event) (lines : List Line) : Option (List Cost.Usage) :=
  if lines.map Prod.fst = keys ms then lines.mapM Prod.snd else none

theorem observed_iff (ms : List Delivery.Event) (lines : List Line) (us : List Cost.Usage) :
    observed ms lines = some us ↔
    lines.map Prod.fst = keys ms ∧ lines.map Prod.snd = us.map some := by
  unfold observed
  split
  · rename_i same
    rw [and_iff_right same]
    clear same
    induction lines generalizing us with
    | nil => cases us <;> simp
    | cons l ls ih =>
      rcases l with ⟨k, _ | u⟩ <;> cases us <;> simp [List.mapM_cons, Option.bind_eq_some, ← ih]
      exact and_comm
  · simp_all

/-- The billing identity concerns exactly the answered requests. -/
theorem billed {b retire base s packet ms rows} (tr : Trace b retire base s packet ms rows)
    (p : Cost.Rates) (lines : List Line) (us : List Cost.Usage)
    (matched : observed ms lines = some us) :
    s.acts ≤ us.length ∧ us.length ≤ s.acts + 1 ∧
    (s.pc ≠ .stopped → us.length = s.acts + packet.isSome.toNat) ∧
    Cost.bill p us + p.missPremium * Cost.total us Cost.Usage.read =
      Cost.miss p * Cost.total us Cost.input + p.writePremium * Cost.total us Cost.Usage.write +
        p.output * Cost.total us Cost.Usage.output := by
  obtain ⟨aligned, complete⟩ := (observed_iff _ _ _).mp matched
  have len : us.length = (keys ms).length := by
    simpa using (congrArg List.length complete).symm.trans
      (by simpa using congrArg List.length aligned :
        (lines.map Prod.snd).length = (keys ms).length)
  have h := answer_count tr
  rw [(composed tr).2.1, ← len] at h
  exact ⟨h.1, h.2.1, h.2.2, Cost.ledger p us⟩

section Witness

def base : Session := ⟨4, Delivery.empty, Mailbox.empty⟩
def retire : Nat → Bool := fun _ => false

/-- A completed response has already acknowledged the given terminal result. -/
structure Acknowledged where
  events : List Delivery.Event
  legal : ∃ rows, Trace 1 retire base ⟨.receive, 1, 1⟩ none events rows
  covered : Mailbox.confirmations retire base.mailbox (base.visible events) 7 = 1

def batch : Dispatch.Batch := ⟨fun _ => none, [], fun _ _ => none⟩

def prefixEvents (payload : Nat) : List Delivery.Event :=
  [.tx 7 (.enqueue ⟨4, payload, 0, .terminal⟩ 1) false,
   .tx 7 (.receive 4 1 false) true, .full, .capture ⟨3, [7]⟩]

theorem before_act (payload : Nat) :
    Trace 1 retire base ⟨.act, 1, 0⟩ (some ⟨batch, ⟨3, [7]⟩⟩) (prefixEvents payload) [] := by
  let answer : Answer := ⟨batch, 3, [7], [7]⟩
  let init := Trace.start (b := 1) (retire := retire) (base := base)
  let put := Trace.transaction init (.inl rfl) 7 (.enqueue ⟨4, payload, 0, .terminal⟩ 1) false
  let receive := Trace.transaction put (.inl rfl) 7 (.receive 4 1 false) true
  let admit := Trace.advance (t := ⟨.compact, 1, 0⟩) (e := .admit) receive
    (by decide) (by decide) (by decide) rfl
  let compact := Trace.full admit (.inl rfl)
  let ready := Trace.advance (t := ⟨.reason, 1, 0⟩) (e := .prepared) compact
    (by decide) (by decide) (by decide) rfl
  exact Trace.answer (t := ⟨.act, 1, 0⟩) ready rfl answer

def trial (payload : Nat) : Acknowledged :=
  ⟨_, ⟨_, Trace.applied (t := ⟨.receive, 1, 1⟩) (before_act payload) rfl true⟩, rfl⟩

/-- The upper bound on the gap is sharp even at a stopped state.
The supplied usage can be positive without any committed Act. -/
theorem interrupted_charge :
    let es := prefixEvents 1
    Trace 1 retire base ⟨.stopped, 1, 0⟩ none es [] ∧
    Mailbox.confirmations retire base.mailbox (base.visible es) 7 = 0 ∧
    (observed es [((3, [7]), some Cost.original)]).map (Cost.bill Cost.prices) = some 290 :=
  ⟨Trace.interrupted (before_act 1) .unhandledError rfl, rfl, rfl⟩

def receiptView (x : Acknowledged) := keys x.events
def history (x : Acknowledged) := (x.events.foldl Delivery.next base.store 7).history
def mustCollect (x : Acknowledged) := decide (history x = some (4, 1))

/-- Identical successful receipt traces can mask different task labels.
Querying the stored payload resolves this particular distinction. -/
theorem collision :
    ¬ Information.Recoverable receiptView mustCollect ∧
    Information.Recoverable (fun x => (receiptView x, history x)) mustCollect := by
  refine ⟨?_, ⟨fun v => decide (v.2 = some (4, 1)), fun _ => rfl⟩⟩
  intro ok
  exact Bool.false_ne_true ((Information.recoverable_iff _ _).mp ok (trial 0) (trial 1) rfl)

theorem error_floor :
    let xs := [trial 0, trial 1]
    (∀ f, 1 ≤ Information.errors receiptView mustCollect f xs) ∧
    Information.errors receiptView mustCollect (fun _ => false) xs = 1 := by
  intro xs
  refine ⟨fun f => ?_, rfl⟩
  exact Information.lower_bound receiptView mustCollect f xs [[(3, [7])]]
    (by simp) (by
      intro x hx
      simp [xs] at hx
      rcases hx with rfl | rfl <;> exact List.mem_singleton.mpr rfl)

/-- One confirmed message, two different possible bills. Missing usage
or a different attempt ID cannot silently produce a zero charge. -/
theorem bill_not_identified :
    let es := (trial 1).events
    let k : Key := (3, [7])
    observed es [(k, none)] = none ∧
    observed es [((4, [7]), some Cost.original)] = none ∧
    (observed es [(k, some Cost.original)]).map (Cost.bill Cost.prices) = some 290 ∧
    (observed es [(k, some Cost.rebuild)]).map (Cost.bill Cost.prices) = some 720 :=
  ⟨rfl, rfl, rfl, rfl⟩

end Witness
end H26.Requests
