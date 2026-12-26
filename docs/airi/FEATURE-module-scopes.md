# Module scopes as lifecycle ownership

AIRI's `src/main/module.ts` associated allowed kits and disposal hooks with a
running module. The useful question for Newt is who still owns work after a
turn ends. Retain this research under [#1737](https://github.com/Gilamonster-Foundation/newt-agent/issues/1737) alongside the
[scope proposal](../design/module-scopes.md) and [confinement decision](../decisions/ocap_confinement_model.md).

## Proposed audit before adding an abstraction

1. Inventory the harness's turn cancellation, task handles, subscriptions,
   leases and cleanup paths. Attach each to the shortest existing owner that
   outlives its users. A view detaching need not end the session.
2. Validate dependencies and reject cycles before startup. Initialize in
   dependency order, expose only ready services and unwind partial startup
   in reverse order. Keep shared services with their actual parent.
3. Bind work to the existing AgentKey and granted Caveats. Attenuate on
   delegation within the parent ceiling. A filtered kit list helps discovery.
   Bridle's Registry, Gate and ToolContext still mediate actual use.
4. Use structured concurrency. Track every child, propagate cancellation,
   stop admitting work on failure or revocation, and join dependents before
   releasing leases and subscriptions. Cleanup must tolerate repeated shutdown.
5. Declare quiescence only after tasks and callbacks drain. On timeout report
   incomplete teardown, withhold reuse and use existing supervisor containment.
   Keep unrelated sessions running.

A logical scope cannot isolate hostile code or revoke ambient OS access.
Use the existing confinement boundary where required. Test failed startup,
child failure, cancellation during work and revoked authority for leaks and
grant widening. Add lifecycle machinery only for a measured gap that existing
runtime ownership cannot close. This work does not gate [panels](FEATURE-tui-panel-system.md).
