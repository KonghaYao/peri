import Peri.Comparison.Schedule

namespace Peri.Comparison

/-- 一个用户请求，若干批工具或检查反馈，最后一次直接回答。反馈是外生量，
不假设更短的历史能让模型产出同样好的答案。 -/
structure Batch where
  reply : Nat
  feedback : Nat
  gain : Nat := 0    -- 本批新增的净可回收量，受反馈大小约束
  work : Nat := 0    -- 本步可与后台重叠的时间
  deriving Repr

structure Turn where
  user : Nat
  batches : List Batch
  answer : Nat
  work : Nat := 0
  gap : Nat := 0     -- 用户下一次输入前的空闲时间
  deriving Repr

def State.append (s : State) (n : Nat) (user : Bool := false) (gain : Nat := 0)
    (piMessage : Bool := false) (editRole : Option Bool := none) : State :=
  let h := s.history
  let edits := editRole.elim h.edits (fun role => h.edits ++ [⟨n, role⟩])
  let messages := if piMessage then h.piMessages ++ [⟨h.size, h.size + n, user⟩] else h.piMessages
  {s with history := {h with size := h.size + n
                             piMessages := messages, edits
                             users := h.users + (if user then n else 0)
                             gain := h.gain + min gain n}}

/-- Peri 先 Receive 再 Compact。其它策略可在写入新输入前按预测请求或旧历史检查。
Gemini 的工具回执与用户消息同为待发内容，其余在进入下一步前把工具批次并入历史。 -/
def State.receive (s : State) (p : Profile) (c : Config) (n : Nat)
    (user : Bool) (gain : Nat) : State :=
  if p == .gemini then
    let before := {s with history := {s.history with toolCall := !user}}
    let ready := before.check p c n
    let h := ready.history
    let cuts := if user then h.userCuts ++ [h.size] else h.userCuts
    {ready with history := {h with userCuts := cuts}} |>.append n user gain
  else if p == .codexAsync && user then
    let admitted := (s.check p c n false).append n user gain
    if action p c (admitted.checkpoint c 0) == .prepare then admitted.prepare p c else admitted
  else if p == .peri || p == .periAsync || p == .openCode || !user then
    (s.append n user gain (editRole := if p == .aider then some false else none)).check p c
  else (s.check p c n).append n user gain (p == .pi) (if p == .aider then some false else none)

/-- 只比较能容纳输入及脚本指定响应的成功路径。超窗立即截断并标记，不能靠少做步骤获胜。 -/
def State.reason (s : State) (c : Config) (reply work : Nat) : State :=
  let prompt := c.fixed + s.history.size
  let m := s.meter
  if prompt + reply > c.window then {s with stop := some .window}
  else
    let updated := {m with mainCalls := m.mainCalls + 1, mainInput := m.mainInput + prompt
                           reusable := m.reusable + min s.stable prompt, peak := max m.peak prompt}
    let sampled := {s with meter := updated, lastPrompt := prompt, stable := prompt
                           cycleStart := if s.cycleStart = 0 then prompt else s.cycleStart
                           history := {s.history with anchor := s.history.size}}
    -- Pi 首条用户消息开启记录，压缩始终保留至少一条原始消息。
    (sampled.append reply (piMessage := !s.history.piMessages.isEmpty)
      (editRole := if s.history.edits.isEmpty then none else some true)).elapse work

/-- 默认不强制轮末 Full。Pi 再检查，Peri 取消未发布任务，Aider 在编辑完成后启动，
Codex 与 OpenCode 有机会把预计算保留到下一轮。 -/
def State.finish (s : State) (p : Profile) (c : Config) : State :=
  match p with
  | .pi => s.check p c
  | .periAsync => s.discard
  | .openCode =>
    if action p c (s.checkpoint c 0) != .skip then s.prepare p c else s
  | .codexAsync | .aider =>
    if action p c (s.checkpoint c 0) == .prepare then s.prepare p c else s
  | _ => s

def loop (p : Profile) (c : Config) (t : Turn) (s : State) (depth : Nat) :
    List Batch → State
  | [] =>
    let last := s.reason c t.answer t.work
    if last.stop.isSome then last else (last.finish p c).elapse t.gap
  | b :: rest =>
    let sampled := s.reason c b.reply b.work
    if sampled.stop.isSome then sampled
    else if p == .aider && depth ≥ 3 then {sampled with stop := some .reflections}
    else loop p c t (sampled.receive p c b.feedback false b.gain) (depth + 1) rest

def runTurn (p : Profile) (c : Config) (s : State) (t : Turn) : State :=
  if s.stop.isSome then s
  else loop p c t (s.receive p c t.user true 0) 0 t.batches

/-- 会话边界计未用的任务，不等待下一次不存在的请求。 -/
def run (p : Profile) (c : Config) (turns : List Turn) : State :=
  (turns.foldl (runTurn p c) {}).discard

section
-- 52k 的历史中，向前数 20k 落在第二轮的助手消息；第三轮只有 5.5k。
private def piExample : State :=
  let first := (({} : State).receive .pi {} 10000 true 0).reason {} 20000 0
  let second := ((first.receive .pi {} 1500 true 0).reason {} 3500 0)
  let feedback := second.receive .pi {} 10000 false 0
  ((feedback.reason {} 1500 0).receive .pi {} 500 true 0).reason {} 5000 0

private theorem pi_earlier_turn :
    piCut piExample.history = 31500 ∧
    quote .pi {} piExample.history false = ⟨2, 31500, 2423, 22923⟩ := by decide

-- 上次切分已去掉第二轮用户。下次目标在工具回执里，移动到下一条助手消息。
-- 此前只有旧摘要和无轮首的历史，合发一次更新，且保留第三轮用户位置。
private theorem pi_repeated_cut :
    let next := (piExample.sync .pi {}).reason {} 10000 0
    piCut next.history = 15923 ∧
    (quote .pi {} next.history false).calls = 1 ∧
    (next.history.piMessages.filter (·.user)).map (·.start) = [17423] := by decide

-- 旧摘要之后只有一轮时，切掉的前缀单独请求，旧摘要原样保留。
private theorem pi_prefix_only :
    let h : History := {size := 26000, piMessages := [⟨2000, 6000, true⟩, ⟨6000, 26000, false⟩]}
    quote .pi {} h false = ⟨1, 4000, 1000, 23000⟩ := by decide

-- 末尾工具回执超过 20k，回退到配套助手消息。若连首条原始消息都要保留，
-- 则没有新内容可压缩，不能只为旧摘要再次请求。
private theorem pi_trailing_feedback :
    let h : History := {size := 28000, piMessages := [⟨2000, 4000, true⟩, ⟨4000, 5000, false⟩]}
    piCut h = 4000 ∧
    quote .pi {} {h with size := 22000} false = ⟨0, 0, 0, 22000⟩ := by decide

end

end Peri.Comparison
