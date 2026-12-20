import Peri.Comparison.Loop
import Peri.Comparison.Efficiency

namespace Peri.Comparison

def profiles : List Profile :=
  [.claude, .codexLocal, .codexRemote, .codexAsync, .pi, .peri, .periAsync,
   .gemini, .openCode, .aider]

def label : Profile → String
  | .claude => "Claude Code¹"
  | .codexLocal => "Codex 本地"
  | .codexRemote => "Codex V2"
  | .codexAsync => "Codex V2 异步"
  | .pi => "Pi"
  | .peri => "Peri"
  | .periAsync => "Peri 异步"
  | .gemini => "Gemini CLI"
  | .openCode => "OpenCode"
  | .aider => "Aider"

structure Scenario where
  name : String
  count : Nat
  rounds : Nat
  user : Nat
  batch : Batch
  answer : Nat
  gap : Nat := 0

def Scenario.trace (x : Scenario) : List Turn :=
  List.replicate x.count ⟨x.user, List.replicate x.rounds x.batch, x.answer, x.batch.work, x.gap⟩

def short : Scenario := ⟨"短对照", 1, 1, 800, ⟨400, 1200, 800, 10⟩, 800, 0⟩

def series (gain work : Nat) : Scenario :=
  ⟨s!"连续编辑，G 增量 {gain}，每步重叠 {work}", 20, 3, 800,
    ⟨1600, 2400, gain, work⟩, 800, 0⟩

def scenarios : List Scenario :=
  [short, series 0 10, series 1800 10, series 0 160, series 1800 160,
   ⟨"单步编辑，回合间空闲", 48, 0, 2400, ⟨0, 0, 0, 10⟩, 2400, 180⟩]

def status (s : State) :=
  match s.stop with
  | none => "完成"
  | some .window => "超窗"
  | some .reflections => "反思上限"

def row (p : Profile) (c : Config) (x : Scenario) : String :=
  let s := run p c x.trace
  let m := s.meter
  let total := m.total
  s!"| {label p} | {status s} {m.mainCalls} | {m.peak} | {m.mainInput} | {m.auxInput} | " ++
    s!"{total} | {m.discounted 1 1} | {m.auxOutput} | {m.micro} | {m.auxCalls} | " ++
    s!"{m.applied}/{m.discarded} | {m.service} | {m.wait} |"

def table (x : Scenario) (c : Config) (ps : List Profile) : String :=
  let b := x.batch
  String.intercalate "\n" ([
    s!"## {x.name}", "",
    s!"{x.count} 回合，每回合用户 {x.user}，反馈 {x.rounds} 批，每批回复 {b.reply}、" ++
    s!"反馈 {b.feedback}、新增净收益 {b.gain}，最终回答 {x.answer}。每步可重叠 {b.work}，回合间 {x.gap}。", "",
    "| 方案 | 主调用 | 提示峰值 | 主输入 | 摘要输入 | 总输入 | 前缀免费时 | 摘要输出 | Micro | 摘要调用 | 采用/弃用 | 工作 | 等待 |",
    "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
  ] ++ ps.map (fun p => row p c x))

def sensitivity (threshold : Nat) : String :=
  table {series 0 10 with name := s!"Claude Code 假设触发点 {threshold}"}
    {claudeAt := threshold} [.claude]

/-- 阶梯折扣只对相邻主请求中未重写的提示前缀生效，分母 100。 -/
def discounts : String :=
  let x := series 1800 160
  let rates := [0, 50, 90, 95, 100]
  let render := fun p =>
    let s := run p {} x.trace
    let cells := rates.map (fun r => toString (s.meter.discounted r 100 / 100))
    s!"| {label p} | {status s} | " ++ String.intercalate " | " cells ++ " |"
  String.intercalate "\n" ([
    "## 输入前缀折扣的影响", "",
    "连续编辑，G 增量 1800，每步重叠 160。数字按等效输入量向下取整，只改变抵扣比例。", "",
    "| 方案 | 状态 | 0% | 50% | 90% | 95% | 100% |",
    "| --- | --- | ---: | ---: | ---: | ---: | ---: |"
  ] ++ profiles.map render)

/-- 不允许把中途停止的策略或错误的前缀抵扣写进对比表。 -/
def complete (p : Profile) (c : Config) (x : Scenario) : Bool :=
  let s := run p c x.trace
  let m := s.meter
  s.stop.isNone && m.mainCalls == x.count * (x.rounds + 1) &&
    m.reusable ≤ m.mainInput && m.applied + m.discarded == m.launched &&
    m.wait ≤ m.service

def checked : Bool :=
  scenarios.all (fun x => profiles.all (fun p => complete p {} x)) &&
  [96000, 121600].all (fun t => complete .claude {claudeAt := t} (series 0 10))

def report : String := String.intercalate "\n\n" <|
  ["# 七种 Harness 的合成轨迹比较",
   "由 [Scenarios.lean](Peri/Comparison/Scenarios.lean) 生成。重跑和边界见 [README](README.md)。",
   "¹ Claude Code 的 128K 触发点为实验假设，基准设为 108800。末尾只改这一参数。",
   "总输入包括所有已启动摘要的完整报价。前缀免费时只扣相邻主请求间保留的提示前缀。" ++
   "工作和等待为合成时间单位。采用与弃用按任务计，一个任务可多次调用。未完成的轨迹不可参与比较。"] ++
  scenarios.map (fun x => table x {} profiles) ++ [discounts, sensitivity 96000, sensitivity 121600]

end Peri.Comparison
