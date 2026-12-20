import Peri.Comparison.Loop

namespace Peri.Comparison

/-- 工作中或已完成但未发布的任务仍占一个名额。启动时计入全部服务量，
所以即使现在立即等待所有在途工作，累计等待仍不会超过服务量。 -/
def Balanced (s : State) : Prop :=
  s.meter.launched = s.meter.applied + s.meter.discarded + s.job.isSome.toNat ∧
  s.meter.wait + s.job.elim 0 Job.remaining ≤ s.meter.service

namespace Balanced
variable {s : State} (h : Balanced s) (p : Profile) (c : Config)
private theorem branch {cond : Prop} [Decidable cond] {x y : State}
    (hx : Balanced x) (hy : Balanced y) : Balanced (if cond then x else y) := by
  split <;> assumption

include h

theorem elapse (work : Nat) : Balanced (s.elapse work) := by
  cases hj : s.job <;> simp [Balanced, State.elapse, hj, Job.tick] at h ⊢ <;> omega

theorem start (bg : Bool) : Balanced (s.start p c bg) := by
  dsimp only [State.start]
  split
  · exact h
  · rename_i idle
    cases hj : s.job
    · simp [Balanced, hj, Meter.reserve] at h ⊢
      omega
    · simp [hj] at idle

theorem discard : Balanced s.discard := by
  cases hj : s.job <;> simp [Balanced, State.discard, hj] at h ⊢ <;> omega

theorem adopt : Balanced (s.adopt c) := by
  cases hj : s.job <;> simp [Balanced, State.adopt, hj] at h ⊢ <;> omega

theorem sync : Balanced (s.sync p c) := by
  dsimp only [State.sync]
  have started := h.start p c false
  apply branch h
  apply branch
  · -- Gemini 拒收空摘要或膨胀摘要时，任务算作丢弃，等待仍按实际剩余量结算。
    cases hj : (s.start p c false).job <;>
      simp [Balanced, State.discard, State.adopt, hj] at started ⊢ <;> omega
  · exact started.adopt c

theorem due (pending : Nat) : Balanced (s.due p c pending) := by
  dsimp only [State.due]
  split
  · exact h.sync p c
  · have next := h.adopt c
    exact branch (h.discard.sync p c) (branch (next.sync p c) next)

theorem prepare : Balanced (s.prepare p c) := by
  unfold State.prepare
  apply start
  exact branch h.discard h

theorem check (pending : Nat) (allowStart : Bool) :
    Balanced (s.check p c pending allowStart) := by
  dsimp only [State.check]
  apply branch (h.adopt c)
  apply branch (h.adopt c)
  generalize hx : (if p == .codexAsync && s.job.any (·.remaining == 0)
                   then s.adopt c else s) = current
  have hc : Balanced current := by
    rw [← hx]
    exact branch (h.adopt c) h
  split
  · exact hc
  · exact hc
  · exact hc
  · exact branch (hc.prepare p c) hc
  · exact hc.due p c pending

theorem receive (n : Nat) (user : Bool) (gain : Nat) :
    Balanced (s.receive p c n user gain) := by
  dsimp only [State.receive]
  split
  · have hb : Balanced {s with history := {s.history with toolCall := !user}} := h
    exact hb.check p c n true
  split
  · have ha : Balanced ((s.check p c n false).append n user gain) := h.check p c n false
    exact branch (ha.prepare p c) ha
  split
  · apply check
    exact h
  · exact h.check p c n true

theorem reason (reply work : Nat) : Balanced (s.reason c reply work) := by
  dsimp only [State.reason]
  split
  · exact h
  · apply elapse
    exact h

theorem finish : Balanced (s.finish p c) := by
  unfold State.finish
  split
  · exact h.check .pi c 0 true
  · exact h.discard
  all_goals first | exact h | exact branch (h.prepare _ c) h

theorem batches (t : Turn) (depth : Nat) (bs : List Batch) :
    Balanced (loop p c t s depth bs) := by
  induction bs generalizing s depth with
  | nil =>
    have last := h.reason c t.answer t.work
    dsimp only [loop]
    exact branch last ((last.finish p c).elapse t.gap)
  | cons b rest ih =>
    have sampled := h.reason c b.reply b.work
    dsimp only [loop]
    split
    · exact sampled
    split
    · exact sampled
    · apply ih
      exact sampled.receive p c b.feedback false b.gain

theorem turn (t : Turn) : Balanced (runTurn p c s t) := by
  dsimp only [runTurn]
  split
  · exact h
  · apply batches
    apply receive
    exact h

theorem session (turns : List Turn) : Balanced (turns.foldl (runTurn p c) s) := by
  induction turns generalizing s with
  | nil => exact h
  | cons t ts ih => exact ih (h.turn p c t)

end Balanced

/-- 任意策略与工作负载（包括窗口溢出、反思上限提前停止）都不遗留任务，
每次启动都对应一次发布或丢弃，且累计等待不超过服务量。 -/
theorem run_balance (p : Profile) (c : Config) (turns : List Turn) :
    let s := run p c turns
    s.job = none ∧
    s.meter.launched = s.meter.applied + s.meter.discarded ∧
    s.meter.wait ≤ s.meter.service := by
  have init : Balanced {} := by
    unfold Balanced
    decide
  have done : Balanced (run p c turns) := (init.session p c turns).discard
  have empty : (run p c turns).job = none := by
    unfold run State.discard
    cases hj : (turns.foldl (runTurn p c) {}).job <;> simp [hj]
  exact ⟨empty, by simpa [Balanced, empty] using done⟩

end Peri.Comparison
