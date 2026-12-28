import H07.Replay

/-! Compare the H07 mailbox with two finer observations. The scope is carried
    separately across canonical arrivals. Empty replies block one attempt.
    No change to the original definitions or their theorem statements. -/
namespace H33.Queue
open AgentKernel.Mailbox

/-- Fresh canonical arrival after Stop, including a rebuilt record. -/
def arrive (retire : Nat → Bool) (s : State) (paused : Bool) (id : Nat) : State := fun d =>
  let x := step retire s (.receive id) d
  if paused ∧ id = d ∧ (s d).phase = .missing then { x with phase := .suspended } else x

def blockAttempt (s : State) (a : Nat) : State := fun d =>
  if (s d).phase = .flight a then { s d with phase := .blocked } else s d

/-- Two concrete phase discrepancies preserve the original protection bit and raw bit. -/
theorem arrival_projection (retire : Nat → Bool) (s : State) (paused : Bool) (id d : Nat) :
    let a := arrive retire s paused id d
    let b := step retire s (.receive id) d
    a.phase.live = b.phase.live ∧ a.raw = b.raw := by
  simp only [arrive]
  split
  · rename_i h
    simp [step, h.2.1, h.2.2, Phase.live]
  · exact ⟨rfl,rfl⟩

theorem empty_projection (retire : Nat → Bool) (s : State) (r : Receipt) (d : Nat) :
    let a := blockAttempt s r.attempt d
    let b := step retire s (.act r false) d
    a.phase.live = b.phase.live ∧ a.raw = b.raw ∧ confirms s (.act r false) d = false := by
  simp only [blockAttempt, step, confirms, Bool.false_and, Bool.false_eq_true, if_false]
  split
  · rename_i h
    simp [h, Phase.live]
  · simp

/-- An annotation supplies the scope bit on delivery, or distinguishes an
    empty reply with a receipt from other uncommitted Acts. -/
def advance (retire : Nat → Bool) (s : State) (e : Event) (flag : Bool) :=
  match e with
  | .receive id => arrive retire s flag id
  | .act r false => if flag && !r.ids.isEmpty then blockAttempt s r.attempt else s
  | _ => step retire s e

theorem same_bit (retire : Nat → Bool) (s : State) (e : Event) (flag : Bool) (d : Nat) :
    (advance retire s e flag d).phase.live = (step retire s e d).phase.live := by
  cases e with
  | receive id => exact (arrival_projection retire s flag id d).1
  | act r ok =>
    cases ok
    · simp only [advance]
      split
      · exact (empty_projection retire s r d).1
      · simp [step, confirms]
    · rfl
  | _ => rfl

/-- Count from the refined state, never using coarse validation of a receipt. -/
def covers (retire : Nat → Bool) (d : Nat) (s : State) : List Event → List Bool → Nat
  | [], _ => 0
  | e :: es, flags =>
    let next := advance retire s e (flags.headD false)
    (confirms s e d).toNat + covers retire d next es flags.tail

theorem cover_bound (retire : Nat → Bool) (d : Nat) (s : State) (es : List Event)
    (flags : List Bool) :
    covers retire d s es flags ≤ (s d).phase.live.toNat + (handoffs es).count d := by
  induction es generalizing s flags with
  | nil => simp [covers]
  | cons e es ih =>
    have tail := ih (advance retire s e (flags.headD false)) flags.tail
    rw [same_bit] at tail
    have law := step_balance retire s e d
    have cap : (admits s e d).toNat + (handoffs es).count d ≤ (handoffs (e :: es)).count d := by
      cases e with
      | receive k =>
        by_cases h : k = d <;> by_cases m : (s d).phase = .missing <;>
          simp [admits, handoffs, List.count_cons, h, m, Nat.add_comm]
      | _ => simp [admits, handoffs]
    rw [covers]
    omega

/-- The original at-most-once conclusion survives both phase refinements. -/
theorem still_once (owner d : Nat) (q : AgentKernel.Delivery.Store)
    (es : List AgentKernel.Delivery.Event) (retire : Nat → Bool) (s : State)
    (initial : (s d).phase.live.toNat ≤ AgentKernel.Delivery.hist q d)
    (kept : AgentKernel.Delivery.erases d es = 0) (flags : List Bool) :
    covers retire d s (AgentKernel.Delivery.log owner q es) flags ≤ 1 := by
  have bound := cover_bound retire d s (AgentKernel.Delivery.log owner q es) flags
  obtain ⟨hits, inserts⟩ := AgentKernel.Delivery.ledger owner d q es
  have bit := AgentKernel.Delivery.hist_bit (es.foldl AgentKernel.Delivery.next q) d
  omega

/-- Non-vacuity. The original H07 monitor alert is covered once, including
    when the mailbox releases its fingerprint and the sender tries again. -/
theorem counted_alert :
    let es := H07.Replay.submit 1 true ++ H07.Replay.settle 10 ++
      [.full, .tx 7 (.enqueue H07.Replay.alert 2) false, .tx 7 (.receive 4 1 false) true] ++
      H07.Replay.settle 11
    H07.Replay.count es = 1 ∧
    covers (fun _ => true) 7 empty (AgentKernel.Delivery.log 4 AgentKernel.Delivery.empty es) [] = 1 :=
  ⟨H07.Replay.retry_after_full.2.2.2, by decide⟩

theorem stop_then_arrival :
    let f := fun _ : Nat => false
    let s := step f empty .suspend
    (step f s (.receive 1) 1).phase = .ready ∧
    (arrive f s true 1 1).phase = .suspended ∧
    (step f (arrive f s true 1) .resume 1).phase = .ready := by decide

/-- Selective blocking has no single global H07 replacement. A second direct
    commit with this receipt would distinguish the models. Joint.Trace.applied
    consumes its packet, so this probe does not establish a second real Act. -/
theorem empty_answer :
    let f := fun _ : Nat => false
    let s := step f (step f empty (.receive 1)) (.receive 2)
    let r := receipt s 7 [1,2] [1]
    let before := step f s (.capture r)
    let coarse := step f before (.act r false)
    let fine := blockAttempt before r.attempt
    r.ids = [1] ∧ (coarse 1).phase = .flight 7 ∧ (fine 1).phase = .blocked ∧
    (fine 2).phase = .ready ∧ (step f coarse .block 2).phase = .blocked ∧
    confirms coarse (.act r true) 1 = true ∧ confirms fine (.act r true) 1 = false := by
  decide

private def code : Phase → Nat
  | .missing => 0 | .ready => 1 | .flight _ => 2 | .blocked => 3
  | .suspended => 4 | .covered => 5

/-- Cases encode projection, Act branch, pause, later claim on ID 2, retirement
    of ID 1, explicit resume, and the Rust-only pre-admission choice. -/
def probe (fine : Bool) (n : Nat) : List Nat :=
  let mask := n % 4
  let branch := (n / 4) % 4
  let paused := n.testBit 4
  let retire := fun d => d == 1 && n.testBit 6
  let init := if paused then step retire empty .suspend else empty
  let s := [1,2].foldl (fun acc d => if fine then advance retire acc (.receive d) paused
                                     else step retire acc (.receive d)) init
  let r := receipt s 7 [1,2] ([1,2].filter fun d => mask.testBit (d-1))
  let captured := step retire s (.capture r)
  let current := if n.testBit 5 then
      step retire captured (.capture (receipt captured 8 [1,2] [2]))
    else captured
  let act := Event.act r (branch == 2)
  let after := if fine then advance retire current act (branch == 1) else step retire current act
  let settled := if branch == 3 then step retire after .block else after
  let last := if n.testBit 7 then step retire settled .resume else settled
  let flags := fun p : Nat → Bool => (p 1).toNat + 2 * (p 2).toNat
  [n, code (last 1).phase, code (last 2).phase, flags (fun d => (last d).phase.live),
    flags (fun d => (last d).phase == .ready), flags (confirms current act),
    (r.valid last).toNat]

/-- Old selection, then cancel and replace. The two observables are the
    history payload and the Committed result body (0 means absent). -/
def restamp (stamp body : Nat) : List Nat :=
  let row : AgentKernel.MQ.Body := ⟨0, 1, 0, .userPrompt⟩
  let first := (AgentKernel.MQ.step AgentKernel.MQ.empty (.enqueue row 7)).1
  let cleared := (AgentKernel.MQ.step first (.cancel 0)).1
  let fresh := (AgentKernel.MQ.step cleared (.enqueue {row with payload := body} stamp)).1
  let (cell, outcome) := AgentKernel.MQ.step fresh (.receive 0 7 false)
  [(cell.history.map Prod.snd).getD 0, match outcome with | .committed b => b.payload | _ => 0]

/-- Empty history, user prompt, same owner and ID. The remote INSERT reads
    the current row, but the successful reply copies the selected prompt. -/
def copied (stamp body : Nat) : List Nat :=
  if stamp = 7 then [body, 1] else [0, 0]

theorem stamp_boundary (stamp body : Nat) :
    restamp stamp body = copied stamp body ↔ stamp ≠ 7 ∨ body = 1 := by
  by_cases h : stamp = 7 <;> simp [restamp, AgentKernel.MQ.empty, AgentKernel.MQ.step, copied, h]

theorem same_stamp :
    restamp 7 1 = [1,1] ∧ restamp 7 2 = [2,2] ∧ copied 7 2 = [2,1] ∧
    restamp 8 2 = [0,0] := by decide

end H33.Queue
