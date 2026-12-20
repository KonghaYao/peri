import Peri.Harness.Context

/-!
# Peri 异步 Full 的占位与激活

对照 stages/compact/pending.rs、session/transcript_view.rs、
compact_v2/full/full_compact.rs 的 PreparedFull::publish 及 SQLite compact_slot.rs。
从单一已准入任务开始，假定消息 ID 唯一、工具交换闭合、快照无受保护结果、
无暂存消息、已通过回放边界检查。实例和代次不回绕，模型、配置和能力的
一致性抽象为 settings 相等。waiting 对应唯一且满足存储谓词的空行，以 Lean trim
近似摘要非空检查，不比较两端的 Unicode 空白定义。硬记忆仅记录消息，不建模投影。
只建模已确认的事务，不推断存储原子性或崩溃恢复。
-/

namespace Peri.Harness.AsyncCompact
open Context

structure Stamp where
  instanceId : Nat
  generation : Nat
  settings : Nat
  deriving DecidableEq

structure Ticket where
  slot : Nat
  stamp : Stamp
  deriving DecidableEq

/-- abandoned 表示已取消的任务。它与 waiting 的持久行相同，只有任务资格不同。 -/
inductive Status where
  | waiting
  | abandoned
  | filled (body : String)
  deriving DecidableEq

/-- 用槽位把持久序列分成左右两段。任务运行期间只允许在右侧追加新消息。 -/
structure State where
  before : Transcript
  current : Ticket
  status : Status
  tail : List Message

def reserve (t : Transcript) (j : Ticket) : State := ⟨t, j, .waiting, []⟩

def appendBatch (s : State) (xs : List Message) : State :=
  { s with tail := s.tail ++ xs }

/-- 重写旧前缀，即使等长、甚至之后恢复成原文，也要使在途快照失效。 -/
def revise (s : State) (t : Transcript) : State :=
  { s with before := t, current.stamp.generation := s.current.stamp.generation + 1 }

def summary (j : Ticket) (body : String) : Message := ⟨j.slot, .ordinary, body⟩

def stored (s : State) : Transcript :=
  let row := match s.status with
    | .filled body => fresh (summary s.current body)
    | _ => { fresh (summary s.current "") with excluded := true }
  { s.before with own := s.before.own ++ row :: s.tail.map fresh }

def cancel (s : State) : State :=
  if s.status = .waiting then { s with status := .abandoned } else s

/-- 按预留 ID 原位填入摘要，仅改写旧前缀标记。发布时采样的硬记忆追加在尾部之后。 -/
def activate (s : State) (j : Ticket) (body : String) (memory : Option Message) : Option State :=
  if s.status = .waiting ∧ s.current = j ∧ body.trim ≠ "" then
    let change := Change.full (fun _ => false) (summary j body) none
    some { s with
      before.own := s.before.own.map change.reflag
      status := .filled body
      tail := s.tail ++ memory.toList }
  else none

private theorem append_reflag (xs : List Message) : (Change.append xs).reflag = id := by
  funext e
  simp [Change.reflag]

theorem invisible (t : Transcript) (j : Ticket) (xs : List Message) :
    reload (stored (appendBatch (reserve t j) xs)) = reload (commit t (.append xs)) := by
  simp [stored, reserve, appendBatch, reload, commit, Change.added, append_reflag]

theorem cancelled (s : State) (j : Ticket) (body : String) (memory : Option Message) :
    stored (cancel s) = stored s ∧ activate (cancel s) j body memory = none := by
  cases h : s.status <;> simp [cancel, stored, activate, h]

theorem reject_blank (s : State) (j : Ticket) (body : String) (memory : Option Message)
    (blank : body.trim = "") : activate s j body memory = none := by
  simp [activate, blank]

theorem reject_stale (s : State) (j : Ticket) (body : String) (memory : Option Message)
    (stale : s.current.slot ≠ j.slot ∨ s.current.stamp ≠ j.stamp) :
    activate s j body memory = none := by
  have ne : s.current ≠ j := by
    intro eq
    simp [eq] at stale
  simp [activate, ne]

theorem reject_rewrite (t changed : Transcript) (j : Ticket) (xs : List Message)
    (body : String) (memory : Option Message) :
    activate (revise (appendBatch (reserve t j) xs) changed) j body memory = none := by
  apply reject_stale
  right
  intro eq
  have impossible := congrArg Stamp.generation eq
  simp [revise, reserve, appendBatch] at impossible

theorem single_use (s next : State) (j : Ticket) (body : String) (memory : Option Message)
    (ok : activate s j body memory = some next)
    (again : Ticket) (other : String) (extra : Option Message) :
    activate next again other extra = none := by
  unfold activate at ok
  split at ok
  · cases ok
    simp [activate]
  · contradiction

/-- 只在最初的快照上作同步 Full，然后按原序追加工作和发布时的硬记忆。 -/
def reference (t : Transcript) (j : Ticket) (body : String) (xs : List Message)
    (memory : Option Message) : Transcript :=
  commit (commit t (.full (fun _ => false) (summary j body) none)) (.append (xs ++ memory.toList))

theorem publish (t : Transcript) (j : Ticket) (body : String) (xs : List Message)
    (memory : Option Message) (valid : body.trim ≠ "") :
    (activate (appendBatch (reserve t j) xs) j body memory).map stored =
      some (reference t j body xs memory) := by
  simp [activate, appendBatch, reserve, valid, stored, reference, commit,
    Change.added, append_reflag]

/-- 已有的替代链接与新指向原位摘要的链接，均指向历史中严格靠后的消息。 -/
theorem links_after_publish (t : Transcript) (j : Ticket) (body : String) (xs : List Message)
    (memory : Option Message) (next : State) (valid : body.trim ≠ "") (links : linked t.own)
    (ok : activate (appendBatch (reserve t j) xs) j body memory = some next) :
    linked (stored next).own := by
  have same := publish t j body xs memory valid
  simp [ok] at same
  rw [same]
  exact linked_history t [.full (fun _ => false) (summary j body) none,
    .append (xs ++ memory.toList)] links

/-- 不依赖前缀或尾部长度。即使触发后又加入多批消息，下一轮仍读取同一有效视图。 -/
theorem next_request (t : Transcript) (j : Ticket) (body : String) (batches : List (List Message))
    (memory : Option Message) (valid : body.trim ≠ "") :
    (activate (batches.foldl appendBatch (reserve t j)) j body memory).map (reload ∘ stored) =
      some (reload (reference t j body batches.flatten memory)) := by
  have combine (bs : List (List Message)) (s : State) :
      bs.foldl appendBatch s = appendBatch s bs.flatten := by
    induction bs generalizing s with
    | nil => simp [appendBatch]
    | cons xs rest ih => simp [ih, appendBatch]
  rw [combine, ← Option.map_map, publish t j body _ memory valid]
  rfl

/-- 已有摘要也属于旧的普通消息。再次 Full 时保留旧系统消息与新摘要，不重放旧摘要。 -/
theorem active_order (t : Transcript) (j : Ticket) (body : String) (xs : List Message)
    (memory : Option Message) :
    (reload (reference t j body xs memory)).own =
      (reload t).own.filter (fun r => r.message.kind == .system) ++
        (summary j body :: (xs ++ memory.toList)).map fresh := by
  have extend (d : Transcript) (ms : List Message) :
      (reload (commit d (.append ms))).own = (reload d).own ++ ms.map fresh := by
    simp [reload, commit, Change.added, append_reflag, List.filter_map, Function.comp_def, fresh]
    induction ms <;> simp_all
  rw [reference, extend, full_active]
  simp

-- 先在旧快照上追加硬记忆再接回尾部，消息顺序会与实际异步提交不符。
private theorem memory_after_tail :
    let t : Transcript := ⟨[], [fresh ⟨1, .ordinary, "question"⟩]⟩
    let j : Ticket := ⟨2, ⟨1, 0, 0⟩⟩
    let xs : List Message := [⟨3, .ordinary, "work"⟩]
    let mem : Message := ⟨4, .reminder, "recovery"⟩
    let early := commit (commit t (.full (fun _ => false) (summary j "done") (some mem))) (.append xs)
    reload (reference t j "done" xs (some mem)) ≠ reload early := by decide

end Peri.Harness.AsyncCompact
