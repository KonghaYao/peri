import Std

/-!
# 已提交的上下文（ARC-COMPACT-001）

建模对象是有序的持久正文、冻结继承区以及可供渲染的有效条目。
每一步使用已经通过准入的同一批消息和标记，消息 ID 与 Micro 渲染指令抽象为自然数。
准入负责消息 ID 唯一性，跳过的压缩不产生变更。Micro 计划给出按消息合并后的渲染指令。
本文件用同步 Full 建立替代链接。异步占位、原位激活及其与同步 Full 的关系见 AsyncCompact。
摘要内容校验、归档目录、硬记忆重渲染、planner、provider 编码、提交不确定时的停用
和显式 rewind 均在本文件范围外。
-/

namespace Peri.Harness.Context

inductive Kind where
  | system | reminder | ordinary
  deriving DecidableEq

structure Message where
  id : Nat
  kind : Kind
  body : String
  deriving DecidableEq

structure Entry where
  message : Message
  excluded : Bool := false
  projection : Option Nat := none
  supersededBy : Option Nat := none
  deriving DecidableEq

structure Transcript where
  inherited : List Entry
  own : List Entry
  deriving DecidableEq

/-- `hold` 按本次快照的受保护后台结果 ID 判定。下次 Full 可取不同保护集。 -/
inductive Change where
  | append (batch : List Message)
  | micro (plan : Nat → Option Nat)
  | full (hold : Nat → Bool) (summary : Message) (hardMemory : Option Message)

def Change.added : Change → List Message
  | .append batch => batch
  | .micro _ => []
  | .full _ summary hardMemory => summary :: hardMemory.toList

def Entry.keep (r : Entry) (hold : Nat → Bool) : Bool :=
  r.message.kind == .system || hold r.message.id

/-- Full 与 planner::is_full_archivable_entry 共用归档边界。Micro 只改投影。 -/
def Change.reflag (c : Change) (r : Entry) : Entry :=
  if r.excluded then r else
    match c with
    | .append _ => r
    | .micro plan =>
      match plan r.message.id with
      | none => r
      | some p => { r with projection := some p }
    | .full hold summary _ =>
      if r.keep hold then r else
        { message := r.message, excluded := true, supersededBy := some summary.id }

def fresh (m : Message) : Entry := { message := m }

/-- 同一事务内更新旧标记并追加新正文，始终按提交顺序读取。 -/
def commit (t : Transcript) (c : Change) : Transcript :=
  { t with own := t.own.map c.reflag ++ c.added.map fresh }

/-- load_active_snapshot 保留完整冻结区，仅读取有效的 own 条目。 -/
def reload (t : Transcript) : Transcript :=
  { t with own := t.own.filter fun r => !r.excluded }

/-- shrink_after_full_commit 额外保留 System 载体，即使旧标记将其排除。 -/
def shrink (t : Transcript) : Transcript :=
  { t with own := t.own.filter fun r => !r.excluded || r.message.kind == .system }

def hotStep (t : Transcript) (c : Change) : Transcript :=
  match c with
  | .append _ => commit t c
  | _ => shrink (commit t c)

private theorem reflag_message (c : Change) (r : Entry) :
    (c.reflag r).message = r.message := by
  cases c <;> simp [Change.reflag] <;> split <;> simp_all
  all_goals split <;> rfl

/-- 即使连续 Full，旧正文、身份及顺序仍可从持久历史原样回查。 -/
theorem history (t : Transcript) (cs : List Change) :
    ((cs.foldl commit t).own.map Entry.message) =
      t.own.map Entry.message ++ cs.flatMap Change.added := by
  induction cs generalizing t with
  | nil => simp
  | cons c cs ih =>
    rw [List.foldl_cons, ih]
    simp [commit, Function.comp_def, reflag_message, fresh]

theorem frozen (t : Transcript) (cs : List Change) :
    (cs.foldl commit t).inherited = t.inherited := by
  induction cs generalizing t with
  | nil => rfl
  | cons c cs ih => exact ih (commit t c)

/-- Full 的每条替代引用都应指向历史中严格靠后的消息，允许摘要再次被取代。 -/
def linked : List Entry → Prop
  | [] => True
  | r :: rs =>
    (∀ id, r.supersededBy = some id → id ∈ rs.map (fun x => x.message.id)) ∧ linked rs

private theorem link_source (c : Change) (r : Entry) (id : Nat)
    (h : (c.reflag r).supersededBy = some id) :
    r.supersededBy = some id ∨ id ∈ c.added.map Message.id := by
  cases he : r.excluded
  · cases c with
    | append _ => exact Or.inl (by simpa [Change.reflag, he] using h)
    | micro plan =>
      cases hp : plan r.message.id <;> exact Or.inl (by simpa [Change.reflag, he, hp] using h)
    | full hold summary hardMemory =>
      cases hk : r.keep hold <;> simp [Change.reflag, he, hk] at h
      · exact Or.inr (by simp [Change.added, h])
      · exact Or.inl h
  · exact Or.inl (by simpa [Change.reflag, he] using h)

private theorem linked_step (xs : List Entry) (c : Change) (h : linked xs) :
    linked (xs.map c.reflag ++ c.added.map fresh) := by
  induction xs with
  | nil =>
    have clean (ms : List Message) : linked (ms.map fresh) := by
      induction ms <;> simp_all [fresh, linked]
    exact clean c.added
  | cons r rs ih =>
    rw [linked] at h
    simp only [List.map_cons, List.cons_append, linked]
    refine ⟨?_, ih h.2⟩
    intro id target
    simp only [List.map_append, List.map_map, Function.comp_def, reflag_message, fresh,
      List.mem_append]
    exact (link_source c r id target).imp_left (h.1 id)

/-- 任意次 Micro、Full 和追加后，持久历史不会产生悬空替代引用。 -/
theorem linked_history (t : Transcript) (cs : List Change) (h : linked t.own) :
    linked (cs.foldl commit t).own := by
  induction cs generalizing t with
  | nil => exact h
  | cons c cs ih => exact ih (commit t c) (linked_step t.own c h)

/-- 对每条有效消息，Micro 发布本次计划的指令，未命中则保留原投影。
    只比较正文或冷热两端的结果，都无法检测两端同时忽略计划。 -/
theorem micro_projected (t : Transcript) (plan : Nat → Option Nat) :
    (reload (commit t (.micro plan))).own =
      (reload t).own.map (fun r => { r with projection := plan r.message.id <|> r.projection }) := by
  have keep (r : Entry) : ((Change.micro plan).reflag r).excluded = r.excluded := by
    cases he : r.excluded <;> cases hp : plan r.message.id <;> simp [Change.reflag, he, hp]
  simp only [reload, commit, Change.added, List.map_nil, List.append_nil,
    List.filter_map, Function.comp_def, keep]
  apply List.map_congr_left
  intro r mem
  have he := (List.mem_filter.mp mem).2
  simp at he
  cases hp : plan r.message.id <;> cases r <;> simp_all [Change.reflag]

/-- Micro 改变渲染指令，保留有效原文、身份与顺序。 -/
theorem micro_active (t : Transcript) (plan : Nat → Option Nat) :
    (reload (commit t (.micro plan))).own.map Entry.message =
      (reload t).own.map Entry.message := by
  simp [micro_projected, Function.comp_def]

/-- 比较实际驻留条目，避免 reload 隐去已排除但仍须保留的 System 载体。 -/
theorem compaction_residency (t : Transcript) (c : Change) (r : Entry)
    (compact : ∀ ms, c ≠ .append ms) :
    r ∈ (hotStep t c).own ↔
      r ∈ (commit t c).own ∧ (r.excluded = false ∨ r.message.kind = .system) := by
  cases c with
  | append ms => exact (compact ms rfl).elim
  | _ => simp [hotStep, shrink]

/-- Full 归档范围的精确刻画，包括受保护提醒、旧排除条目及可选的硬记忆。 -/
theorem full_active (t : Transcript) (hold : Nat → Bool) (summary : Message)
    (hardMemory : Option Message) :
    (reload (commit t (.full hold summary hardMemory))).own =
      (reload t).own.filter (fun r => r.message.kind == .system || hold r.message.id) ++
        (summary :: hardMemory.toList).map fresh := by
  have old (xs : List Entry) :
      ((xs.map (Change.full hold summary hardMemory).reflag).filter fun r => !r.excluded) =
        (xs.filter fun r => !r.excluded).filter (fun r => r.keep hold) := by
    induction xs with
    | nil => rfl
    | cons r xs ih =>
      cases he : r.excluded <;> cases hk : r.keep hold <;>
        simp [List.filter_cons, Change.reflag, he, hk, ih]
  simp only [reload, commit, List.filter_append, old, Change.added]
  cases hardMemory <;> simp [fresh, Entry.keep]

private theorem reload_shrink (t : Transcript) : reload (shrink t) = reload t := by
  have absorb (x y : Bool) : (x && (x || y)) = x := by cases x <;> rfl
  simp [reload, shrink, absorb]

/-- 旧排除条目不会被追加、Micro 或 Full 重新激活，因而可从热态提前移除。 -/
private theorem reload_commit (t : Transcript) (c : Change) :
    reload (commit (reload t) c) = reload (commit t c) := by
  have old (xs : List Entry) :
      (((xs.filter fun r => !r.excluded).map c.reflag).filter fun r => !r.excluded) =
        ((xs.map c.reflag).filter fun r => !r.excluded) := by
    induction xs with
    | nil => rfl
    | cons r xs ih =>
      cases he : r.excluded
      · simp [List.filter_cons, he, ih]
      · have unchanged : c.reflag r = r := by simp [Change.reflag, he]
        simp [he, unchanged, ih]
  simp only [reload, commit, List.filter_append, old]

/-- 一次冷读后持续运行，和每次从完整历史重建得到相同的有效正文与投影指令。
    热态可保留额外的已排除 System 条目，所以只比较有效快照。 -/
theorem replay (disk hot : Transcript) (cs : List Change) (h : reload hot = reload disk) :
    reload (cs.foldl hotStep hot) = reload (cs.foldl commit disk) := by
  induction cs generalizing disk hot with
  | nil => exact h
  | cons c cs ih =>
    apply ih
    have step : reload (hotStep hot c) = reload (commit hot c) := by
      cases c <;> simp [hotStep, reload_shrink]
    rw [step, ← reload_commit hot c, h, reload_commit]

theorem cold_replay (t : Transcript) (cs : List Change) :
    reload (cs.foldl hotStep (reload t)) = reload (cs.foldl commit t) :=
  replay t (reload t) cs (by simp [reload])

/-- 受保护的结果与普通提醒即使属于同一批，也不能一起被丢掉。 -/
private theorem retain_protected_reminder :
    let t : Transcript := ⟨[], [fresh ⟨7, .reminder, "done"⟩, fresh ⟨3, .reminder, "old"⟩]⟩
    let c := Change.full (· == 7) ⟨8, .ordinary, "summary"⟩ none
    ((hotStep t c).own.map fun r => r.message.id) = [7, 8] ∧
      ((commit t c).own.map fun r => r.message.id) = [7, 3, 8] := by decide

/-- 直接裁掉摘要并保留旧标记会留下悬空链接。
    因此上面的轨迹定理不能直接扩展到 rewind。 -/
private theorem truncated_summary_breaks_link :
    let t : Transcript := ⟨[], [fresh ⟨5, .ordinary, "original"⟩]⟩
    let c := Change.full (fun _ => false) ⟨2, .ordinary, "summary"⟩ none
    ¬ linked ((commit t c).own.take 1) := by
  simp [commit, Change.reflag, Change.added, fresh, Entry.keep, linked]

end Peri.Harness.Context
