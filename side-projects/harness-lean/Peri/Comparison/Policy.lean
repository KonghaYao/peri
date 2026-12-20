import Std

/-! 比较共用一个文本工作负载，策略只读取当前检查点的可见信息。来源和取舍见 sources/。 -/
namespace Peri.Comparison

inductive Profile where
  | claude | codexLocal | codexRemote | codexAsync | pi | peri | periAsync
  | gemini | openCode | aider
  deriving Repr, DecidableEq, BEq

structure Config where
  window : Nat := 128000
  fixed : Nat := 4000
  claudeAt : Nat := 108800  -- 受控实验的假设值
  claudeKeep : Nat := 0
  remoteKeep : Nat := 64000  -- V2 普通用户文本筛选预算，两种调度相同
  reserves : Nat := 16000    -- Peri 输出、工具预测与安全余量之和
  summary : Nat := 2048
  deriving Repr

inductive Action where
  | skip | defer | micro | full | prepare
  deriving Repr, DecidableEq, BEq

def minimumGain (w : Nat) : Nat := (w + 9) / 10

def reclaim (c : Config) (used : Nat) : Nat :=
  max (c.window * 2 / 100) (used - (c.window - c.reserves))

/-- gain 是通过校验的最终净收益，无候选时为零。这里关闭 Smart 与驻留压力。 -/
def periAction (c : Config) (async : Bool) (used gain : Nat) : Action :=
  if c.window = 0 || 100 * used < 75 * c.window then .skip
  else if 100 * used ≥ 95 * c.window then
    if !async && gain ≥ max (minimumGain c.window) (reclaim c used) then .micro else .full
  else if async then .prepare
  else if gain ≥ minimumGain c.window then .micro else .defer

def openLimit (w : Nat) := w - max (w * 15 / 100) (if w ≥ 32000 then 16000 else 0)
def historyLimit (w : Nat) := min 8192 (max 1024 (w / 16))

/-- pending 是尚未写入的新输入。Gemini 用前次提示计数，Aider 单看完成的历史。 -/
structure Checkpoint where
  used : Nat
  pending : Nat := 0
  lastPrompt : Nat := 0
  cycleStart : Nat := 0
  gain : Nat := 0
  deriving Repr

def action (p : Profile) (c : Config) (q : Checkpoint) : Action :=
  let w := c.window
  let request := q.used + q.pending
  match p with
  | .peri | .periAsync => periAction c (p == .periAsync) request q.gain
  | .claude => if request ≥ c.claudeAt then .full else .skip
  | .codexLocal | .codexRemote | .codexAsync =>
    if request ≥ w * 9 / 10 then .full
    else if p == .codexAsync && q.used * 100 ≥ w * 65 then .prepare else .skip
  | .pi => if q.used + 16384 > w then .full else .skip
  | .gemini =>
    let count := if q.lastPrompt = 0 then q.used else q.lastPrompt
    if count * 2 ≥ w then .full else .skip
  | .openCode =>
    let limit := openLimit w
    if w = 0 then .skip
    else if request ≥ limit then .full
    else if q.lastPrompt > 0 && request + min 60000 ((limit - q.cycleStart) / 2) ≥ limit
      then .prepare else .skip
  | .aider => if q.used - c.fixed > historyLimit w then .prepare else .skip

/-- Pi 允许从用户或助手消息的起点保留。用半开区间记录正文位置，
工具回执占用消息之间的空隙，摘要占用首条原始消息之前的空间。 -/
structure PiMessage where
  start : Nat
  stop : Nat
  user : Bool
  deriving Repr, DecidableEq

structure EditMessage where
  tokens : Nat
  assistant : Bool
  deriving Repr, DecidableEq

/-- Aider 从末尾累计到严格小于半份预算，再向前移到助手消息结束的边界。 -/
def editTail (budget : Nat) (ms : List EditMessage) : List EditMessage :=
  let rec headLen (left : Nat) : List EditMessage → Nat
    | [] => 0
    | m :: rest =>
      if m.tokens < left then headLen (left - m.tokens) rest
      else ((m :: rest).dropWhile (fun x => !x.assistant)).length
  let n := headLen (budget / 2) ms.reverse
  if n ≤ 4 then [] else ms.drop n

/-- 历史正文，不含固定提示。anchor 是最近一次模型请求之前的历史长度。 -/
structure History where
  size : Nat := 0
  users : Nat := 0
  gain : Nat := 0
  anchor : Nat := 0
  edits : List EditMessage := []
  userCuts : List Nat := []  -- Gemini 合法的用户开头，从旧到新
  toolCall : Bool := false
  piMessages : List PiMessage := []  -- 从旧到新的合法切点，排除摘要与工具回执
  deriving Repr, DecidableEq

/-- 从末尾累计到 20k 时取当前消息。若落在工具回执里，取下一条合法消息，
若无则回退到最后一条。首条原始消息之前的旧摘要不参与选择。 -/
def piCut (h : History) : Nat :=
  let target := h.size - 20000
  let candidate := h.piMessages.find? (fun m => m.stop > target)
  ((candidate.orElse fun _ => h.piMessages.getLast?).map (·.start)).getD 0

/-- 用 token 占比近似 JSON 长度，真正的切点只能落在合法用户边界。
如后面没有边界，末条有工具调用时回退到最近用户，否则整段压缩。 -/
def geminiCut (h : History) : Nat :=
  let fallback := if h.toolCall then h.userCuts.getLast?.getD 0 else h.size
  (h.userCuts.find? (fun i => 10 * i ≥ 7 * h.size)).getD fallback

def retained (p : Profile) (c : Config) (h : History) (background : Bool) : Nat :=
  min h.size <| match p with
  | .claude => c.claudeKeep
  | .codexLocal => min 20000 h.users
  | .codexRemote | .codexAsync => min c.remoteKeep h.users
  | .pi => h.size - piCut h
  | .peri | .periAsync => 0
  | .gemini => h.size - geminiCut h
  | .openCode => if background then h.size - h.anchor else 15000
  | .aider => ((editTail (historyLimit c.window) h.edits).map (·.tokens)).sum

structure Quote where
  calls : Nat
  input : Nat
  output : Nat
  replacement : Nat
  deriving Repr, DecidableEq

/-- Aider 只在历史已过预算时进入。旧摘要按 user 处理，整段压缩后补零成本助手确认。
先压前缀，组合结果仍达预算则递归，深度超过 3 后整段收尾。 -/
def editPlan (c : Config) (ms : List EditMessage) (fuel : Nat) : Quote × List EditMessage :=
  let total := (ms.map (·.tokens)).sum
  let budget := historyLimit c.window
  let tail := if fuel = 0 then [] else editTail budget ms
  let kept := (tail.map (·.tokens)).sum
  let input := total - kept
  let draft := min c.summary (input / 4)
  let next := (⟨draft, false⟩ : EditMessage) :: tail
  let finish := (⟨1, input, draft, draft + kept⟩ : Quote)
  match fuel with
  | 0 => (finish, next ++ [⟨0, true⟩])
  | n + 1 =>
    if tail.isEmpty then (finish, next ++ [⟨0, true⟩])
    else if draft + kept < budget then (finish, next)
    else
      let (q, result) := editPlan c next n
      (⟨1 + q.calls, input + q.input, draft + q.output, q.replacement⟩, result)

/-- 切点可能落在此前任意一轮。旧摘要可作为更新历史的输入；
只有轮内前缀待处理时沿用旧摘要，不为它另发请求。 -/
def piQuote (c : Config) (h : History) (cut : Nat) : Quote :=
  let old := (h.piMessages.head?.map (·.start)).getD 0
  let keep := h.size - cut
  let draft := fun n => min c.summary (n / 4)
  let users := h.piMessages.filter (fun m => m.user && m.start ≤ cut)
  let turn := (users.getLast?.map (·.start)).getD cut
  if cut ≤ old then ⟨0, 0, 0, h.size⟩
  else if turn = cut then ⟨1, cut, draft cut, keep + draft cut⟩
  else
    let extra := draft (cut - turn)
    if turn = old then ⟨1, cut - turn, extra, keep + old + extra⟩
    else
      let total := draft turn + extra
      ⟨2, cut, total, keep + total⟩

/-- 计原文与生成内容，不计摘要指令。串行复核重读前缀，分段摘要不重读。
Codex 保留用户文本，但仍向摘要器发送完整历史。 -/
private def textQuote (p : Profile) (c : Config) (h : History) (background : Bool) : Quote :=
  let keep := retained p c h background
  let covered := h.size - keep
  let draft := min c.summary (covered / 4)
  if covered = 0 then ⟨0, 0, 0, h.size⟩
  else if p == .gemini then ⟨2, 2 * covered + draft, 2 * draft, keep + draft⟩
  else if p == .pi then piQuote c h covered
  else
    let readsAll := p == .codexLocal || p == .codexRemote || p == .codexAsync
    let fits := c.fixed + h.size ≤ max (openLimit c.window) (c.window - 16000)
    let openAll := p == .openCode && !background && decide fits
    ⟨1, if readsAll || openAll then h.size else covered, draft, keep + draft⟩

def plan (p : Profile) (c : Config) (h : History) (bg : Bool) : Quote × List EditMessage :=
  if p == .aider then editPlan c h.edits 4 else (textQuote p c h bg, [])

def quote (p : Profile) (c : Config) (h : History) (bg : Bool) := (plan p c h bg).1

/-- 统一工作单位。不是墙钟时间或供应商计价。 -/
def Quote.service (q : Quote) := 5 * q.calls + (q.input + 999) / 1000 + (q.output + 99) / 100

end Peri.Comparison
