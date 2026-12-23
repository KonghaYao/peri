import H07.Delivery

/-! Concrete alert replays. Each starts at an empty queue and empty mailbox.
These witnesses test both sides of the history-retention condition. -/
namespace H07.Replay

open Delivery

def alert : MQ.Body := ⟨4, 88, 0, .terminal⟩

def submit (stamp : Nat) (installed : Bool) : List Event :=
  [.tx 7 (.enqueue alert stamp) false, .tx 7 (.receive 4 stamp false) installed]

def settle (attempt : Nat) : List Event :=
  [.capture ⟨attempt, [7]⟩, .act ⟨attempt, [7]⟩ true]

def count (events : List Event) : Nat :=
  Mailbox.confirmations (fun _ => true) Mailbox.empty (log 4 empty events) 7

/-- The mailbox forgets its local fingerprint. A repeated enqueue and an
old selection still cannot re-register the alert, even across a Full. -/
theorem retry_after_full :
    let once := submit 1 true ++ settle 10
    let replay := once ++ [.full, .tx 7 (.enqueue alert 2) false,
                              .tx 7 (.receive 4 1 false) true] ++ settle 11
    ((log 4 empty once).foldl (Mailbox.step (fun _ => true)) Mailbox.empty 7).phase =
      .missing ∧
    commits empty 7 replay = 1 ∧ (Mailbox.handoffs (log 4 empty replay)).count 7 = 1 ∧
    count replay = 1 := by decide

/-- Physically erasing the history row permits another insertion. -/
theorem erased_alert :
    let es := submit 1 true ++ settle 10 ++ [.erase 7] ++ submit 2 true ++ settle 11
    erases 7 es = 1 ∧ commits empty 7 es = 2 ∧ count es = 2 := by decide

/-- A crash after commit but before hot installation is distinguishable from
a rollback. Absence of duplicates does not imply eventual confirmation. -/
theorem missed_install :
    let es := submit 1 false ++ submit 2 true ++ settle 10
    commits empty 7 es = 1 ∧ hist (es.foldl next empty) 7 = 1 ∧
    (Mailbox.handoffs (log 4 empty es)).count 7 = 0 ∧ count es = 0 := by decide

theorem rollback_then_retry :
    let es := [Event.tx 7 (.enqueue alert 1) false, .tx 7 .rollback false,
               .tx 7 (.enqueue alert 2) false, .tx 7 (.receive 4 1 false) true] ++ settle 10
    commits empty 7 es = 1 ∧ count es = 1 := by decide

/-- An independent history writer can leave a row in both places. Consuming
the pending copy clears it without generating another Ready notification. -/
theorem already_present :
    let es := [Event.tx 7 (.enqueue alert 1) false, .tx 7 (.external 4 88) false,
               .tx 7 (.receive 4 1 false) true]
    (es.foldl next empty 7).pending = none ∧ hist (es.foldl next empty) 7 = 1 ∧
      commits empty 7 es = 0 ∧ (Mailbox.handoffs (log 4 empty es)).count 7 = 0 := by decide

/-- The initial condition excludes inventing an outstanding canonical
obligation in a store with no matching history. Only the store changes here. -/
theorem inconsistent_snapshot :
    let retire := fun _ : Nat => true
    let live := Mailbox.step retire Mailbox.empty (.receive 7)
    let suffix := settle 10 ++ submit 2 true ++ settle 11
    let saved := (submit 1 true).foldl next empty
    erases 7 suffix = 0 ∧
    Mailbox.confirmations retire live (log 4 empty suffix) 7 = 2 ∧
    Mailbox.confirmations retire live (log 4 saved suffix) 7 = 1 := by decide

end H07.Replay
