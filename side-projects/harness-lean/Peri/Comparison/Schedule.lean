import Peri.Comparison.Policy

namespace Peri.Comparison

/-- 按启动时的完整报价占用预算。丢弃的工作也不退回，不能据此推断实付费用。 -/
structure Meter where
  mainCalls : Nat := 0
  mainInput : Nat := 0
  reusable : Nat := 0
  peak : Nat := 0
  auxCalls : Nat := 0
  auxInput : Nat := 0
  auxOutput : Nat := 0
  service : Nat := 0
  wait : Nat := 0
  micro : Nat := 0
  launched : Nat := 0
  applied : Nat := 0
  discarded : Nat := 0
  deriving Repr, DecidableEq

def Meter.reserve (m : Meter) (q : Quote) : Meter :=
  { m with auxCalls := m.auxCalls + q.calls, auxInput := m.auxInput + q.input
           auxOutput := m.auxOutput + q.output, service := m.service + q.service
           launched := m.launched + 1 }

structure Job where
  snapshot : History
  edited : List EditMessage
  keptUsers : Nat
  keptCuts : List Nat
  cost : Quote
  remaining : Nat
  deriving Repr, DecidableEq

def Job.tick (j : Job) (work : Nat) : Job := {j with remaining := j.remaining - work}

/-- Pi 同步发布，切点之后的消息按新摘要长度平移。切掉的轮首不再参与下次切分。 -/
def Job.piSuffix (j : Job) : List PiMessage :=
  let cut := piCut j.snapshot
  let summary := j.cost.replacement - (j.snapshot.size - cut)
  (j.snapshot.piMessages.filter (·.start ≥ cut)).map fun m =>
    {m with start := summary + (m.start - cut), stop := summary + (m.stop - cut)}

/-- 摘要替换快照，保留在途追加。只有 Codex 方案需要再次统计保留的用户文本。
只在 Peri 同步路径上消费 gain，该路径没有在途追加。 -/
def Job.land (j : Job) (h : History) : History :=
  let tail := h.size - j.snapshot.size
  { size := j.cost.replacement + tail
    edits := j.edited
    userCuts := j.keptCuts
    piMessages := j.piSuffix
    users := j.keptUsers + (h.users - j.snapshot.users) }

inductive Stop where
  | window | reflections
  deriving Repr, DecidableEq

structure State where
  history : History := {}
  meter : Meter := {}
  job : Option Job := none
  lastPrompt : Nat := 0
  cycleStart : Nat := 0
  stable : Nat := 0
  suppress : Bool := false
  stop : Option Stop := none
  deriving Repr

def State.elapse (s : State) (work : Nat) : State :=
  { s with job := s.job.map (·.tick work) }

def State.start (s : State) (p : Profile) (c : Config) (bg : Bool) : State :=
  let (q, edited) := plan p c s.history bg
  let keep := retained p c s.history bg
  let users := if p == .codexLocal || p == .codexRemote || p == .codexAsync then keep else 0
  let cut := s.history.size - keep
  let cuts := if p == .gemini then
    0 :: (s.history.userCuts.filter (· ≥ cut)).map (fun i => q.replacement - keep + (i - cut))
    else []
  if s.job.isSome || q.replacement ≥ s.history.size then s
  else {s with meter := s.meter.reserve q, job := some ⟨s.history, edited, users, cuts, q, q.service⟩}

def State.discard (s : State) : State :=
  if s.job.isSome then
    {s with job := none, meter := {s.meter with discarded := s.meter.discarded + 1}}
  else s

def State.adopt (s : State) (c : Config) : State :=
  match s.job with
  | none => s
  | some j =>
    {s with job := none, history := j.land s.history
            lastPrompt := 0, cycleStart := 0, stable := min s.stable c.fixed
            meter := {s.meter with wait := s.meter.wait + j.remaining, applied := s.meter.applied + 1}}

/-- Gemini 膨胀后停用自动摘要。此处假定预截断不改变文本，仍计已支付的两次调用。 -/
def State.sync (s : State) (p : Profile) (c : Config) : State :=
  if p == .gemini && s.suppress then s
  else
    let started := s.start p c false
    let old := if s.lastPrompt = 0 then c.fixed + s.history.size else s.lastPrompt
    if p == .gemini && started.job.any (fun j => j.cost.output == 0 ||
        c.fixed + j.cost.replacement > old) then
      let dropped := started.discard
      let wait := (started.adopt c).meter.wait
      {dropped with meter := {dropped.meter with wait}
                    suppress := started.job.any (fun j => j.cost.output > 0)}
    else started.adopt c

def State.micro (s : State) (c : Config) : State :=
  let h := s.history
  let size := h.size - h.gain
  {s with history := {h with size, gain := 0}
          stable := min s.stable c.fixed, meter := {s.meter with micro := s.meter.micro + 1}}

def State.checkpoint (s : State) (c : Config) (pending : Nat) : Checkpoint :=
  ⟨c.fixed + s.history.size, pending, s.lastPrompt, s.cycleStart, s.history.gain⟩

/-- 硬阈值下阻塞等候。OpenCode 可放弃尾部过长的预计算，Codex 可再压一次。 -/
def State.due (s : State) (p : Profile) (c : Config) (pending : Nat) : State :=
  match s.job with
  | none => s.sync p c
  | some j =>
    let tail := s.history.size - j.snapshot.anchor
    if p == .openCode && 100 * tail > 40 * openLimit c.window then s.discard.sync p c
    else
      let next := s.adopt c
      if p == .codexAsync && action p c (next.checkpoint c pending) == .full then
        next.sync p c
      else next

/-- OpenCode 锚点已推进且旧尾过长时也会更新预计算。 -/
def State.prepare (s : State) (p : Profile) (c : Config) : State :=
  let stale := s.job.any fun j =>
    s.history.anchor != j.snapshot.anchor &&
    100 * (s.history.size - j.snapshot.anchor) > 40 * openLimit c.window
  let current := if p == .openCode && stale then s.discard else s
  current.start p c true

/-- 只在检查点发布，工作进行中不改可见上下文。Aider 组装下次请求前必须 join。 -/
def State.check (s : State) (p : Profile) (c : Config) (pending : Nat := 0)
    (allowStart : Bool := true) : State :=
  if p == .aider then s.adopt c
  else if p == .periAsync && s.job.any (·.remaining == 0) then s.adopt c
  else
    let current := if p == .codexAsync && s.job.any (·.remaining == 0) then s.adopt c else s
    match action p c (current.checkpoint c pending) with
    | .skip | .defer => current
    | .micro => current.micro c
    | .prepare => if allowStart then current.prepare p c else current
    | .full => current.due p c pending

end Peri.Comparison
