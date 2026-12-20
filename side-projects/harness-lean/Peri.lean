import Peri.Modules.Workspace
import Peri.Modules.Dependencies
import Peri.Modules.Routing
import Peri.Harness.Context
import Peri.Harness.AsyncCompact
import Peri.Harness.Loop
import Peri.Harness.Ownership
import Peri.Harness.Mailbox
import Peri.Harness.Resources
import Peri.Turn
import Peri.Comparison.Thresholds
import Peri.Comparison.Balance
import Peri.Comparison.Regressions
import Lean

open Lean

-- 源文件有可能从未进入导入图，此时仅遍历 Lean 环境会漏检。
elab "#audit_peri" : command => do
  let header := (← getEnv).header
  Lean.forEachModuleInDir "Peri" fun sub => do
    let mod := `Peri ++ sub
    unless header.moduleNames.contains mod do
      throwError "Missing import in Peri.lean: {mod}"
  let allowed := [`propext, `Quot.sound, `Classical.choice]
  for name in header.moduleNames, data in header.moduleData do
    if (`Peri).isPrefixOf name then
      for decl in data.constants do
        -- 编译器生成的特化代码含 unsafe 声明。其余声明都检查，含未被定理引用的公理。
        unless decl.isUnsafe do
          if decl.isAxiom then
            throwError "Unexpected axiom: {decl.name}"
          for ax in ← collectAxioms decl.name do
            unless allowed.contains ax do
              throwError "{decl.name} depends on {ax}"

#audit_peri
