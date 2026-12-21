import AgentKernel.MQ
import AgentKernel.Mailbox

/-! The MQ and the mailbox share the same stable ID. The observer can miss
a successful handoff (e.g. a process exit after commit). There is no event
that can manufacture a fresh mailbox admission independently of the store. -/
namespace AgentKernel.Delivery

abbrev Store := Nat → MQ.Cell
def empty : Store := fun _ => MQ.empty

inductive Event where
  | tx (id : Nat) (op : MQ.Op) (installed : Bool)
  | erase (id : Nat) -- explicit physical history deletion, outside ordinary MQ operations
  | capture (r : Mailbox.Receipt)
  | act (r : Mailbox.Receipt) (committed : Bool)
  | full | block | suspend | resume

def next (q : Store) : Event → Store
  | .tx k op _ => fun d => if k = d then (MQ.step (q k) op).1 else q d
  | .erase k => fun d => if k = d then { q d with history := none } else q d
  | _ => q

def hist (q : Store) (d : Nat) : Nat := (q d).history.isSome.toNat

theorem hist_bit (q : Store) (d : Nat) : hist q d ≤ 1 := by
  unfold hist
  cases (q d).history.isSome <;> decide

def fresh : MQ.Result → Nat
  | .committed _ => 1
  | _ => 0

def writes (q : Store) (d : Nat) : Event → Nat
  | .tx k op _ => if k = d then fresh (MQ.step (q k) op).2 else 0
  | _ => 0

/-- A successful new history insertion is necessary, but installation may
fail. AlreadyPresent can mirror the transcript without issuing this signal. -/
def signal (owner id : Nat) (installed : Bool) : MQ.Result → List Mailbox.Event
  | .committed b =>
    if b.thread = owner ∧ b.kind = .terminal ∧ installed then [.receive id] else []
  | _ => []

def observe (owner : Nat) (q : Store) : Event → List Mailbox.Event
  | .tx k op installed => signal owner k installed (MQ.step (q k) op).2
  | .erase _ => []
  | .capture r => [.capture r]
  | .act r ok => [.act r ok]
  | .full => [.full]
  | .block => [.block]
  | .suspend => [.suspend]
  | .resume => [.resume]

def log (owner : Nat) (q : Store) : List Event → List Mailbox.Event
  | [] => []
  | e :: es => observe owner q e ++ log owner (next q e) es

def commits (q : Store) (d : Nat) : List Event → Nat
  | [] => 0
  | e :: es => writes q d e + commits (next q e) d es

def erases (d : Nat) (es : List Event) : Nat :=
  (es.filterMap fun e => match e with | .erase k => some k | _ => none).count d

theorem insertion_cost (s : MQ.Cell) (o : MQ.Op) :
    fresh (MQ.step s o).2 + s.history.isSome.toNat ≤ (MQ.step s o).1.history.isSome.toNat := by
  have mono : s.history.isSome.toNat ≤ (MQ.step s o).1.history.isSome.toNat := by
    cases h : s.history.isSome with
    | false => exact Nat.zero_le _
    | true => rw [MQ.persists s o h, h]; exact Nat.le_refl _
  cases status : (MQ.step s o).2 with
  | committed b =>
    obtain ⟨before, after, _⟩ := MQ.committed status
    simp [fresh, before, after]
  | _ => simpa [fresh] using mono

theorem one_step (q : Store) (d : Nat) (e : Event) :
    writes q d e + hist q d ≤ hist (next q e) d + erases d [e] := by
  cases e with
  | tx k op hot =>
    by_cases same : k = d
    · subst k
      simpa [writes, hist, next, erases] using insertion_cost (q d) op
    · simp [writes, hist, next, erases, same]
  | erase k =>
    by_cases same : k = d
    · subst k
      cases h : (q d).history.isSome <;> simp [writes, hist, next, erases, h]
    · simp [writes, hist, next, erases, same]
  | _ => simp [writes, hist, next, erases]

theorem gated (owner d k : Nat) (hot : Bool) (r : MQ.Result) :
    (Mailbox.handoffs (signal owner k hot r)).count d ≤ if k = d then fresh r else 0 := by
  cases r with
  | committed b =>
    by_cases same : k = d
    · subst k
      simp only [signal]
      split <;> simp [Mailbox.handoffs, fresh]
    · simp only [signal]
      split <;> simp [Mailbox.handoffs, same]
  | _ => simp [signal, Mailbox.handoffs]

theorem registration (owner d : Nat) (q : Store) (e : Event) :
    (Mailbox.handoffs (observe owner q e)).count d ≤ writes q d e := by
  cases e with
  | tx k op hot => exact gated owner d k hot (MQ.step (q k) op).2
  | _ => simp [observe, writes, Mailbox.handoffs]

/-- Count actual commits separately from the optional hot-state notification. -/
theorem ledger (owner d : Nat) (q : Store) (es : List Event) :
    (Mailbox.handoffs (log owner q es)).count d ≤ commits q d es ∧
    commits q d es + hist q d ≤ hist (es.foldl next q) d + erases d es := by
  induction es generalizing q with
  | nil => simp [log, Mailbox.handoffs, commits, erases]
  | cons e es ih =>
    have reg := registration owner d q e
    have one := one_step q d e
    obtain ⟨r, w⟩ := ih (next q e)
    have splitE : erases d (e :: es) = erases d [e] + erases d es := by
      rw [show e :: es = [e] ++ es from rfl]
      simp only [erases, List.filterMap_append, List.count_append]
    have splitH (xs ys : List Mailbox.Event) :
        (Mailbox.handoffs (xs ++ ys)).count d =
          (Mailbox.handoffs xs).count d + (Mailbox.handoffs ys).count d := by
      simp only [Mailbox.handoffs, List.filterMap_append, List.count_append]
    rw [log, splitH, commits, List.foldl_cons, splitE]
    omega

/-- Covering an alert can drop its local fingerprint. No special case for
such IDs is needed because MQ history and mailbox protection are separate. -/
theorem accounting (owner d : Nat) (q : Store) (es : List Event)
    (retire : Nat → Bool) (base : Mailbox.State) :
    let ms := log owner q es
    Mailbox.confirmations retire base ms d +
      (ms.foldl (Mailbox.step retire) base d).phase.live.toNat + hist q d ≤
      (base d).phase.live.toNat + hist (es.foldl next q) d + erases d es := by
  intro ms
  obtain ⟨hits, inserts⟩ := ledger owner d q es
  have new := Mailbox.admissions_le_handoffs retire base ms d
  rw [Mailbox.balance]
  change (Mailbox.handoffs ms).count d ≤ _ at hits
  omega

theorem at_most_once (owner d : Nat) (q : Store) (es : List Event)
    (retire : Nat → Bool) (base : Mailbox.State)
    (initial : (base d).phase.live.toNat ≤ hist q d) (kept : erases d es = 0) :
    Mailbox.confirmations retire base (log owner q es) d ≤ 1 := by
  have total := accounting owner d q es retire base
  have bit := hist_bit (es.foldl next q) d
  dsimp only at total
  omega

/-- Starting cold after the history row is durable cannot issue another
Ready for this ID, even if the process-local mailbox has forgotten it. -/
theorem cold_replay (owner d : Nat) (q : Store) (es : List Event)
    (retire : Nat → Bool) (durable : hist q d = 1) (kept : erases d es = 0) :
    commits q d es = 0 ∧ (Mailbox.handoffs (log owner q es)).count d = 0 ∧
    Mailbox.confirmations retire Mailbox.empty (log owner q es) d = 0 := by
  obtain ⟨received, inserted⟩ := ledger owner d q es
  have bit := hist_bit (es.foldl next q) d
  have bound := accounting owner d q es retire Mailbox.empty
  dsimp only at bound
  rw [show (Mailbox.empty d).phase.live.toNat = 0 from rfl] at bound
  omega

/-- Each process starts with an empty mailbox and inherits exactly the
previous durable store. There is no replay of stale in-memory snapshots. -/
def coldTotals (owner d : Nat) (retire : Nat → Bool) (q : Store) : List (List Event) → Nat
  | [] => 0
  | es :: rest => Mailbox.confirmations retire Mailbox.empty (log owner q es) d +
      coldTotals owner d retire (es.foldl next q) rest

theorem cold_totals_bound (owner d : Nat) (retire : Nat → Bool) (q : Store)
    (segments : List (List Event)) (kept : ∀ es ∈ segments, erases d es = 0) :
    coldTotals owner d retire q segments + hist q d ≤ 1 := by
  induction segments generalizing q with
  | nil => simpa only [coldTotals, Nat.zero_add] using hist_bit q d
  | cons es rest ih =>
    have endBound := ih (es.foldl next q) (fun t ht => kept t (List.mem_cons_of_mem es ht))
    have bound := accounting owner d q es retire Mailbox.empty
    dsimp only at bound
    rw [kept es (by simp), show (Mailbox.empty d).phase.live.toNat = 0 from rfl] at bound
    rw [coldTotals]
    omega

end AgentKernel.Delivery
