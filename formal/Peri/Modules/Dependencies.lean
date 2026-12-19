import Peri.Modules.Workspace
import Std

/-!
# 工作区声明依赖

方向是使用方 → 被依赖方。路径记录起点之后的所有节点，至少有一条边。
所有归纳结论都以生成的 edges 为输入，生成器给出的 rank 也必须逐边通过检查。
-/

namespace Peri.Modules

inductive Path : Crate → List Crate → Crate → Prop where
  | edge {a b} (h : (a, b) ∈ edges) : Path a [b] b
  | cons {a b c rest} (h : (a, b) ∈ edges) (tail : Path b rest c) :
      Path a (b :: rest) c

variable {a b : Crate} {trace : List Crate}

private theorem descending (h : (a, b) ∈ edges) : rank b < rank a := by
  have checked : edges.all (fun e => decide (rank e.2 < rank e.1)) = true := by decide
  exact of_decide_eq_true (List.all_eq_true.mp checked (a, b) h)

theorem Path.decreases (path : Path a trace b) : rank b < rank a := by
  induction path with
  | edge h => exact descending h
  | cons h _ ih => exact Nat.lt_trans ih (descending h)

theorem acyclic (a : Crate) (trace : List Crate) : ¬ Path a trace a :=
  fun path => Nat.lt_irrefl _ path.decreases

/-- 若跨出区域的每条边都经过某个出口，任意长的路径也不能绕开出口。 -/
private theorem cut (inside : Crate → Bool) (gate : Crate → Bool)
    (checked : edges.all (fun e => !inside e.1 || inside e.2 || gate e.2) = true)
    (path : Path a trace b) (start : inside a = true) (finish : inside b = false) :
    ∃ node ∈ trace, gate node = true := by
  have step {x y : Crate} (edge : (x, y) ∈ edges) (hx : inside x = true) :
      inside y = true ∨ gate y = true := by
    simpa [hx] using List.all_eq_true.mp checked (x, y) edge
  induction path with
  | edge h => exact ⟨_, List.mem_singleton_self _, (step h start).resolve_left (by simp [finish])⟩
  | cons h _ ih =>
    rcases step h start with next | exit
    · obtain ⟨n, mem, ok⟩ := ih next finish
      exact ⟨n, List.mem_cons_of_mem _ mem, ok⟩
    · exact ⟨_, List.mem_cons_self, exit⟩

/-- 内核及其依赖不反向引入宿主、具体中间件、工作流或前端。 -/
def kernel : Crate → Bool
  | .agent | .acpTypes | .model | .resources | .process | .time => true
  | _ => false

theorem kernel_closed (path : Path a trace b) (start : kernel a = true) : kernel b = true := by
  cases h : kernel b with
  | true => rfl
  | false =>
    obtain ⟨_, _, impossible⟩ := cut kernel (fun _ => false) (by decide) path start h
    contradiction

/-- Runtime 通过 ACP types 消费句柄。这里允许 types 自己传递依赖 model、time。 -/
theorem runtime_port (path : Path .runtime trace b) : .acpTypes ∈ trace := by
  have ne : b ≠ .runtime := fun e => by subst b; exact acyclic _ _ path
  obtain ⟨c, mem, eq⟩ := cut (· == .runtime) (· == .acpTypes) (by decide) path rfl
    (by simp [ne])
  exact (beq_iff_eq.mp eq) ▸ mem

private def upstream : Crate → Bool
  | .swarm | .config | .mcpConfig | .resources | .process | .acpTypes
  | .model | .time | .sandboxProtocol => true
  | _ => false

theorem swarm_via_acp (path : Path .swarm trace .agent) : .acp ∈ trace := by
  obtain ⟨c, mem, eq⟩ := cut upstream (· == .acp) (by decide) path rfl rfl
  exact (beq_iff_eq.mp eq) ▸ mem

theorem swarm_to_agent : Path .swarm [.acp, .agent] .agent :=
  .cons (by decide) (.edge (by decide))

/-- 装配依赖允许绕过 ACP；不能从 Cargo 图推出交互入口符合 ARC-BOUNDARY-001。 -/
theorem tui_assembly : Path .tui [.middlewares, .agent] .agent :=
  .cons (by decide) (.edge (by decide))

end Peri.Modules
