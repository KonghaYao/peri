import AgentKernel.Control

/-! Compatibility exports. The definitions and proofs live in AgentKernel. -/
namespace H07.Control

export AgentKernel.Control (Phase State start Event step credit Inv initial preserve run invariant
  acts_bounded running_safe)

namespace Phase
export AgentKernel.Control.Phase (receive steer compact reason act stopped)
end Phase

namespace State
export AgentKernel.Control.State (mk pc used acts)
end State

namespace Event
export AgentKernel.Control.Event (retry idle hookStop limit abort admit defer prepared answered
  acted)
end Event

end H07.Control
