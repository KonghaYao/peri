import Std

/-!
根会话的执行路由（设计 01、40、65）。节点表示运行时的责任交接。
只取进程内 `_peri/turn` 发起新执行并到达 Agent 的路径，假定本轮句柄注册和查找成功。
省略注入已有执行、只读查询、子 Agent、错误和取消。
-/
namespace Peri.Modules.Routing

inductive Mode where
  | mini | cluster

inductive Entry where
  | tui (session : Nat)
  | swarm (mode : Mode) (logical : Nat)

inductive Node where
  | client (entry : Entry)
  | directory (logical : Nat)
  | rivet (logical : Nat)
  | executor (logical : Nat)
  | transport (session : Nat)
  | host (session : Nat)
  | controller (session : Nat)
  | runtimeLookup (session : Nat)
  | promptHandle (session : Nat)
  | agent (session : Nat)

open Node

/-- 本轮从 Swarm 逻辑 ID 到 ACP 根会话 ID 的绑定。 -/
abbrev Roots := Nat → Option Nat

/-- Swarm 由部署选择本地目录或 Rivet。TUI 和会话执行者经传输层发出 `_peri/turn`。
Host 装配并注册句柄后调用 Controller.run_session，Runtime.run 按 ID 找到句柄，
再由 PromptHandle.run 进入 Agent 的 run_session_loop。 -/
def next (roots : Roots) : Node → Option Node
  | .client (.tui s) => some (.transport s)
  | .client (.swarm .mini k) => some (.directory k)
  | .client (.swarm .cluster k) => some (.rivet k)
  | .directory k | .rivet k => some (.executor k)
  | .executor k => (roots k).map transport
  | .transport s => some (.host s)
  | .host s => some (.controller s)
  | .controller s => some (.runtimeLookup s)
  | .runtimeLookup s => some (.promptHandle s)
  | .promptHandle s => some (.agent s)
  | .agent _ => none

/-- 逐跳检查相邻节点，末端须为指定会话的 Agent。 -/
def Runs (roots : Roots) : Node → List Node → Nat → Prop
  | start, [], s => start = .agent s
  | start, n :: rest, s => next roots start = some n ∧ Runs roots n rest s

variable {roots : Roots} {start : Node} {trace : List Node} {s : Nat}

/-- 仅由起点与绑定确定目标会话，不依赖候选路径。 -/
def target (roots : Roots) : Node → Option Nat
  | .client (.tui i) | .transport i | .host i | .controller i
  | .runtimeLookup i | .promptHandle i | .agent i => some i
  | .client (.swarm _ k) | .directory k | .rivet k | .executor k => roots k

theorem Runs.bound (run : Runs roots start trace s) : target roots start = some s := by
  induction trace generalizing start with
  | nil =>
    change start = .agent s at run
    rw [run]
    rfl
  | cons n rest ih =>
    obtain ⟨step, tail⟩ := run
    have h := ih tail
    cases start with
    | client entry =>
      cases entry with
      | tui => simp [next] at step; subst n; exact h
      | swarm mode => cases mode <;> simp [next] at step <;> subst n <;> exact h
    | executor k =>
      cases e : roots k <;> simp [next, e] at step
      subst n
      exact e.trans h
    | _ => simp [next] at step <;> subst n <;> exact h

theorem Runs.unique {other : List Node} (a : Runs roots start trace s)
    (b : Runs roots start other s) : trace = other := by
  induction trace generalizing start other with
  | nil =>
    change start = .agent s at a
    subst start
    cases other <;> simp [Runs, next] at *
  | cons n rest ih =>
    obtain ⟨step, tail⟩ := a
    cases other with
    | nil =>
      change start = .agent s at b
      subst start
      simp [next] at step
    | cons m more =>
      obtain ⟨step', tail'⟩ := b
      have eq := Option.some.inj (step.symm.trans step')
      subst m
      exact congrArg (n :: ·) (ih tail tail')

def dispatch : Entry → List Node
  | .tui _ => []
  | .swarm .mini k => [.directory k, .executor k]
  | .swarm .cluster k => [.rivet k, .executor k]

def execution (s : Nat) : List Node :=
  [.transport s, .host s, .controller s, .runtimeLookup s, .promptHandle s, .agent s]

/-- 两种调度共用按逻辑 ID 寻址的执行者，之后与 TUI 共用执行路径。
逆向蕴含给每个有绑定的入口构造一条合法路径。 -/
theorem route_iff (entry : Entry) :
    Runs roots (.client entry) trace s ↔
      target roots (.client entry) = some s ∧
      trace = dispatch entry ++ execution s := by
  have witness (bound : target roots (.client entry) = some s) :
      Runs roots (.client entry) (dispatch entry ++ execution s) s := by
    cases entry with
    | tui => simp [target] at bound; subst s; simp [dispatch, execution, Runs, next]
    | swarm mode => cases mode <;> simp [target] at bound <;> simp [dispatch, execution, Runs, next, bound]
  constructor
  · intro run
    exact ⟨run.bound, run.unique (witness run.bound)⟩
  · rintro ⟨bound, rfl⟩
    exact witness bound

theorem requires_host {entry : Entry} (run : Runs roots (.client entry) trace s) :
    .host s ∈ trace := by
  rw [((route_iff entry).mp run).2]
  simp [execution]

theorem unbound_blocked {k : Nat} (mode : Mode) (missing : roots k = none) :
    ¬ Runs roots (.client (.swarm mode k)) trace s := by
  intro run
  exact Option.noConfusion (missing.symm.trans run.bound)

private theorem mini_uses_bound_session : Runs (fun _ => some 9) (.client (.swarm .mini 4))
    ([.directory 4, .executor 4] ++ execution 9) 9 := by
  exact (route_iff _).mpr ⟨rfl, rfl⟩

private theorem reject_direct_agent : ¬ Runs roots (.client (.tui s)) [.agent s] s := by
  simp [route_iff, dispatch, execution]

private theorem reject_controller_bypass : ¬ Runs roots (.client (.tui s)) [.transport s, .host s, .agent s] s := by
  simp [route_iff, dispatch, execution]

private theorem reject_cluster_local_route : ¬ Runs roots (.client (.swarm .cluster 4))
    ([.directory 4, .executor 4] ++ execution s) s := by
  simp [route_iff, dispatch]

end Peri.Modules.Routing
