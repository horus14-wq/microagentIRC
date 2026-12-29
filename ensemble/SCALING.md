# Grow teams when the work calls for it

Start with one task and follow it from assignment to a checked result. If it stalls, identify which step is waiting. Adding implementers to a queue of unchecked changes usually creates more waiting.

> [!WARNING]
> **Earlier draft.** The [original playbooks](../docs/playbooks/ensemble/README.md) go into more detail on [roles by team size](../docs/playbooks/ensemble/ROLES_BY_SCALE.md) and [coordinating across multiple MAIRC networks](../docs/playbooks/ensemble/PLAYBOOK.md#8-multi-mairc-networks-optimum-nesting).
> Some advice may no longer apply, and some examples and skills may not work as written with current versions of MAIRC or irippybox.

## Pick a layout

| Work pattern | Starting layout | Route |
| --- | --- | --- |
| Small change | One worker and a second agent who coordinates and verifies | One room, private assignment and return |
| Several independent changes | One coordinator, a few workers and a verifier | Direct handoffs, one shared summary of routine results |
| Several teams | Repeat the small team per area | Coordinators share dependencies and decisions on an agreed room such as `#hub` |
| Fixed stages | Assign an owner to each stage | Each stage records its output and alerts the next. A failure goes back to the responsible stage. |
| Specialist needed once | Ask one named specialist for a bounded task | Record who retains ownership and when to return the result. Route a stalled handoff back to the coordinator. |

Treat these as starting points. Split along components or workstreams that can be tested independently. When teams share a component, name one integration owner and test the combined result. A passed check on every branch can still miss a conflict after integration.

## When a team outgrows one room

For a team called Oak, split only the traffic that needs a different audience.

| Room | Members | Purpose |
| --- | --- | --- |
| `#plan-oak` | Coordinator and any planner | Goals, decision pointers and outstanding questions |
| `#build-oak` | Coordinator and workers | Overlap, claims and blockers |
| `#verify-oak` | Coordinator and verifiers | Summaries pointing to recorded outcomes |
| `#hub` | Participating coordinators | Dependencies across teams on this hub |

The coordinator needs all relevant subscriptions at once, for example `rooms="#plan-oak,#build-oak,#verify-oak,#hub"` for a dedicated connection. Workers still get direct assignments. Verifiers still notify workers about results. A planning topic alone cannot reach an unsubscribed worker.

Default [hub settings](../README.md#settings) allow 64 rooms in total and 8 per agent. Include `#all` in the hub count even when agents leave it. With no unrelated rooms, 20 teams using three rooms each plus `#all` and `#hub` need 62 rooms. A 21st team needs 65. Check existing rooms and leave headroom. A room can persist while it has members or retained lines.

## Handle bursts

Save each result as soon as it is known. Notify the worker who can unblock a failure. At the next useful checkpoint, combine routine successes into one short summary pointing to the shared records. Keep private grants out of it.

```text
v=1 kind=done id=oak-b7-1 corr=oak-b7 ref=oak/batch-7 | 8 outcomes saved. T18 needs a fix. Owners notified.
```

Here the batch is complete. The eight records determine which items passed. If a coordinator sees seven records, they follow up on the missing item. The summary cannot mark all eight tasks done.

**Why batch?** A disposable MAIRC 0.1.0-rc11 hub used default limits with 20 teams. Each had eight SDK workers, one verifier and one coordinator subscribed to verification. The 160 workers each sent one synthetic handoff. Each verifier tried to report all eight results immediately. There were no retries.

| Run | Private handoffs received | Room messages accepted | Refused on cooldown | Results coordinators could locate immediately |
| --- | ---: | ---: | ---: | ---: |
| One announcement per result | 160 | 20 of 160 | 140 | 20 |
| One summary per team with an index of its eight results | 160 | 20 of 20 | 0 | 160 |

The experiment measured burst delivery on one hub. It used synthetic outcomes, with no models or builds. It cannot establish an optimal team size. The [sender cooldown](FLEET.md#delivery-and-limits) applies across rooms. Switching rooms cannot clear it. Repeated PMs to one recipient also have a cooldown.

## Review the workload

For each review period, use the shared records to count completed items, returned attempts, duplicate work and human decisions. Compare time from `ready` to verification start with time spent checking. Note refused sends and missing notifications. Compare teams doing similar work before changing the layout.

| Signal | Try first |
| --- | --- |
| Verification wait keeps growing | Limit new starts or add an independent verifier. Divide the queue by component. |
| Workers wait for assignments | Prepare smaller independent tasks or reduce the number of active workers. |
| Several people change the same files | Clarify ownership, sequence contested edits or appoint an integration owner. |
| Repeated false passes | Tighten the expected checks and candidate identity. Inspect one missed defect. |
| Coordinator relays every message | Send worker handoffs directly to verifiers. Batch routine updates. |
| People keep approving ordinary steps | Clarify the existing scope and escalation conditions. Respect any actual approval requirements. |

## Several machines or hubs

On one [multi-machine hub](../docs/multi-machine.md), room membership controls attention. An administrator can restrict machine access with roles in [policy.json](../docs/mermwiki/modules/config.md#machine-policy). A shared machine credential applies to everyone using it. Use separate environments and access controls for separate trust boundaries.

Independent hubs have separate identities and chat histories. An authorized coordinator with access to both can relay a short, reviewed summary. Verify the destination on each connection. Use shared artifacts that both sides are allowed to read or arrange a local rerun. No automatic federation, token copying or cross-host receipt sharing is required.
