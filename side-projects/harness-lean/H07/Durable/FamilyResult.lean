import Init

/-!
H07.5.6. One ordinary fork, fixed child, recipient and settlement identity.
Lists are in transcript order. Text is BaseMessage::content() after Rust trim.
Only the result field of a notification is observed, not its envelope.
-/
namespace DurableFamily

structure Message where
  id : Nat
  inherited : Bool
  ai : Bool
  excluded : Bool
  text : String

def ownAI (m : Message) : Bool := !m.inherited && m.ai

/-- Capture even the excluded AI IDs before running this child. -/
def capture (prior : List Message) := (prior.filter ownAI).map Message.id

def usable (ids : List Nat) (m : Message) : Bool :=
  ownAI m && !ids.contains m.id && !m.excluded && m.text != ""

def latest (prior after : List Message) :=
  after.reverse.find? (usable (capture prior))

/-- An independent specification in terms of the two transcripts. -/
def Fresh (prior : List Message) (m : Message) : Prop :=
  m.inherited = false ∧ m.ai = true ∧
  (∀ old ∈ prior, old.inherited = false → old.ai = true → old.id ≠ m.id) ∧
  m.excluded = false ∧ m.text ≠ ""

def LastReply (prior after : List Message) (m : Message) : Prop :=
  Fresh prior m ∧ ∃ left right, after = left ++ m :: right ∧
    ∀ newer ∈ right, ¬Fresh prior newer

theorem usable_iff (prior : List Message) (m : Message) :
    usable (capture prior) m = true ↔ Fresh prior m := by
  simp [usable, capture, ownAI, Fresh, List.mem_map, not_and, and_assoc]

theorem latest_iff (prior after : List Message) (m : Message) :
    latest prior after = some m ↔ LastReply prior after m := by
  rw [latest, List.find?_eq_some_iff_append, usable_iff]
  constructor
  · rintro ⟨hm, a, b, h, rest⟩
    refine ⟨hm, b.reverse, a.reverse, ?_, ?_⟩
    · simpa using congrArg List.reverse h
    · simpa [← usable_iff] using rest
  · rintro ⟨hm, a, b, h, rest⟩
    exact ⟨hm, b.reverse, a.reverse, by simp [h], by simpa [← usable_iff] using rest⟩

theorem no_reply (prior after : List Message) :
    latest prior after = none ↔ ∀ m ∈ after, ¬Fresh prior m := by
  simp [latest, List.find?_eq_none, usable_iff]

/-- ACP observes payloads without a boundary between inherited and local messages. -/
def active (xs : List Message) := xs.filter fun m => !m.excluded

def seen (prior : List Message) := ((active prior).filter Message.ai).map Message.id

def coldLatest (prior after : List Message) :=
  (active after).reverse.find? fun m => m.ai && !(seen prior).contains m.id && m.text != ""

/-- Restarting from an already saved answer without generating anything
new cannot silently recycle that answer. -/
theorem unchanged (xs : List Message) : coldLatest xs xs = none := by
  rw [coldLatest, List.find?_eq_none]
  intro m hm
  rw [List.mem_reverse] at hm
  cases ha : m.ai with
  | false => simp
  | true =>
    have past : m.id ∈ seen xs :=
      List.mem_map.mpr ⟨m, List.mem_filter.mpr ⟨hm, ha⟩, rfl⟩
    simp [past]

/-- Explicit runtime assumptions, weaker than requiring identical transcripts. -/
structure Stable (prior after : List Message) : Prop where
  frozen : ∀ m ∈ after, m.inherited = true → m ∈ prior
  disjoint : ∀ m ∈ after, m.inherited = false →
    ∀ old ∈ prior, old.inherited = true → old.id ≠ m.id
  noRevival : ∀ m ∈ after, m.excluded = false →
    ∀ old ∈ prior, old.excluded = true → old.id ≠ m.id

theorem local_ids {prior after : List Message} (stable : Stable prior after)
    {m : Message} (hm : m ∈ after) (own : m.inherited = false) (live : m.excluded = false) :
    m.id ∈ seen prior ↔ m.id ∈ capture prior := by
  simp only [seen, capture, active, ownAI, List.mem_map, List.mem_filter, Bool.and_eq_true,
    Bool.not_eq_true']
  constructor
  · rintro ⟨x, ⟨⟨hx, _⟩, ha⟩, eq⟩
    exact ⟨x, ⟨hx, Bool.eq_false_iff.mpr (fun ih => stable.disjoint m hm own x hx ih eq), ha⟩, eq⟩
  · rintro ⟨x, ⟨hx, _, ha⟩, eq⟩
    exact ⟨x, ⟨⟨hx, Bool.eq_false_iff.mpr (fun ex => stable.noRevival m hm live x hx ex eq)⟩, ha⟩, eq⟩

theorem projection {prior after : List Message} (stable : Stable prior after) :
    coldLatest prior after = latest prior after := by
  rw [coldLatest, active, ← List.filter_reverse, latest, ← List.head?_filter,
    List.filter_filter, ← List.head?_filter (p := usable _)]
  apply congrArg List.head?
  apply List.filter_congr
  intro m hm
  rw [List.mem_reverse] at hm
  cases live : m.excluded with
  | true => simp [usable, live]
  | false =>
    cases own : m.inherited with
    | false => simp [usable, ownAI, own, live, local_ids stable hm own live]
    | true =>
      cases ha : m.ai with
      | false => simp [usable, ownAI, ha]
      | true =>
        have past : m.id ∈ seen prior :=
          List.mem_map.mpr ⟨m, by simp [active, stable.frozen m hm own, live, ha], rfl⟩
        simp [usable, ownAI, own, past]

/-- Facts used by recovered_child_output, including unstarted EndTurn responses. -/
structure Turn where
  child : Bool
  bound : Bool
  ok : Bool
  failure : Bool
  inconsistent : Bool
  endTurn : Bool

def Turn.accepted (s : Turn) :=
  s.child && !(!s.ok || s.failure || s.inconsistent || !s.bound || !s.endTurn)

theorem gate_iff (s : Turn) :
    s.accepted = true ↔ s.child = true ∧ s.bound = true ∧ s.ok = true ∧
      s.failure = false ∧ s.inconsistent = false ∧ s.endTurn = true := by
  simp [Turn.accepted, and_assoc, and_comm, and_left_comm]

/-- Construct and encode the whole envelope after selecting the latest
answer. Rejection is not permission to try an older, shorter answer. -/
structure Attempt where
  prior : List Message
  after : List Message
  turn : Turn
  /-- Construction, JSON serialization and wire encoding all succeed. -/
  fits : String → Bool

def recovered (a : Attempt) : Option String :=
  if a.turn.accepted then
    match coldLatest a.prior a.after with
    | some m => if a.fits m.text then some m.text else none
    | none => none
  else none

def Ready (a : Attempt) (text : String) : Prop :=
  a.turn.accepted = true ∧ a.fits text = true ∧
    ∃ m, LastReply a.prior a.after m ∧ m.text = text

theorem sends_iff (a : Attempt) (text : String) (stable : Stable a.prior a.after) :
    recovered a = some text ↔ Ready a text := by
  unfold Ready recovered
  rw [projection stable]
  cases h : latest a.prior a.after with
  | none => simp [← latest_iff, h]
  | some m =>
    simp only [← latest_iff, h, Option.some.injEq, exists_eq_left]
    by_cases eq : m.text = text <;> simp [eq]

theorem fallback (a : Attempt) (stable : Stable a.prior a.after)
    (reason : a.turn.accepted = false ∨ (∀ m ∈ a.after, ¬Fresh a.prior m) ∨
      ∃ m, LastReply a.prior a.after m ∧ a.fits m.text = false) :
    recovered a = none := by
  unfold recovered
  rw [projection stable]
  rcases reason with stop | missing | ⟨m, last, big⟩
  · simp [stop]
  · simp [(no_reply _ _).mpr missing]
  · simp [(latest_iff _ _ _).mpr last, big]

/-- The existing warm selector, on a successful, deliverable background run. -/
def warm (prior after : List Message) := (latest prior after).map Message.text

/-- The two transcripts may differ. The parent observes the notice result
and its own answer. Merely comparing answers could hide a missing result. -/
def observe (respond : Option String → String) (body : Option String) := (body, respond body)

theorem warm_cold_iff (prior after : List Message) (w : Message)
    (hw : LastReply prior after w) (a : Attempt) (stable : Stable a.prior a.after)
    (respond : Option String → String) :
    observe respond (recovered a) = observe respond (warm prior after) ↔ Ready a w.text := by
  rw [warm, (latest_iff _ _ _).mpr hw, ← sends_iff a _ stable]
  exact ⟨fun h => congrArg Prod.fst h, congrArg (observe respond)⟩

/-- A stale ID, an ancestor, an excluded reply, another role and whitespace
cannot mask the current result. A rejected final result cannot leak a draft. -/
def sample : Attempt :=
  ⟨[⟨7, true, true, false, "ancestor"⟩, ⟨1, false, true, false, "old"⟩],
   [⟨7, true, true, false, "ancestor"⟩, ⟨2, false, true, false, "draft"⟩,
    ⟨3, false, true, false, "child-code-73491"⟩,
    ⟨1, false, true, false, "old"⟩, ⟨4, false, true, true, "hidden"⟩,
    ⟨5, false, false, false, "user"⟩, ⟨6, false, true, false, ""⟩],
   ⟨true, true, true, false, false, true⟩, fun _ => true⟩

theorem selected_and_rejected :
    recovered sample = some "child-code-73491" ∧
    recovered { sample with fits := fun x => x == "draft" } = none ∧
    recovered { sample with turn.bound := false } = none ∧
    recovered { sample with after := [⟨7, true, true, false, "ancestor"⟩,
      ⟨1, false, true, false, "old"⟩] } = none := by decide

/-- Removing the no-revival hypothesis actually breaks the conclusion. -/
theorem revived_id :
    let prior : List Message := [⟨1, false, true, true, "old"⟩]
    let after : List Message := [⟨1, false, true, false, "old"⟩]
    (coldLatest prior after).map Message.text = some "old" ∧ warm prior after = none := by decide

end DurableFamily
