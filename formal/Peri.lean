import Peri.Modules.Workspace
import Peri.Modules.Dependencies
import Peri.Modules.Routing
import Peri.Harness.Context
import Peri.Harness.Loop
import Peri.Harness.Ownership
import Peri.Harness.Mailbox
import Peri.Harness.Resources
import Peri.Turn
import Lean

open Lean

-- 按模块来源审计，覆盖私有引理和自动生成的定理，避免只检查文档列出的定理。
run_cmd do
  let header := (← getEnv).header
  let allowed := [`propext, `Quot.sound, `Classical.choice]
  for name in header.moduleNames, data in header.moduleData do
    if (`Peri).isPrefixOf name then
      for decl in data.constants do
        if decl.isTheorem then
          for ax in ← collectAxioms decl.name do
            unless allowed.contains ax do
              throwError "{decl.name} depends on {ax}"
