# Handling Incomplete Assignments

Read the full worker or Workflow result for the expected Task ID and revision. Separate a
completed review with open findings from an execution that never produced a usable result.
Use the [fix loop](fix-loop.md) for rejected reviews. Keep the original status, change history
and reported side effects attached to the assignment.

| Result | Main session action |
| --- | --- |
| Completed with concerns | Include the concerns and full evidence in the independent review. Resolve gaps against the plan or spec, and carry any ruling forward. |
| Blocked by missing context | Supply the exact missing input or decision and the evidence already collected. Dispatch the remaining work only after the original execution has stopped. |
| Blocked by a conflicting requirement | Resolve it against the spec and user's authority. Return the ruling to every affected worker. Ask when no grounded interpretation remains. |
| Failed, interrupted, or missing receipt | Reconcile the run or child identity and its status. Have a tool-equipped worker check the branch, HEAD, current diff, partial operations and known receipts. Retry only the outstanding work after it is clear which effects already occurred. |
| Canceled | Honor the cancellation. If the broader request still requires the deliverable and another attempt is authorized, establish the current state and dispatch it with the prior evidence. |

A timeout or missing status entry does not establish that the original execution stopped or
that its actions had no effect. Keep dependent work gated if effects are unknown. Record what
changed between attempts and stop for user input if recovery needs a new destructive action.
