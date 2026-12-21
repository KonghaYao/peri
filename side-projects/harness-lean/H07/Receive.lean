import AgentKernel.Receive

/-! Compatibility exports. The definitions and proofs live in AgentKernel. -/
namespace H07.Receive

export AgentKernel.Receive (Mark Row active later bound hold Choice select stop_iff no_cut rejoin
  consumed_clear maximal deferred_head cut_iff count_positive count_partition late_stop
  stale_stop)

namespace Mark
export AgentKernel.Receive.Mark (mk time id)
end Mark

namespace Row
export AgentKernel.Receive.Row (mk key hookStop suppressed ensures)
end Row

namespace Choice
export AgentKernel.Receive.Choice (mk stop consumed deferred count)
end Choice

end H07.Receive
