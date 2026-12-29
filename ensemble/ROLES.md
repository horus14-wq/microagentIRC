# Role catalog for operators

Use this page when a responsibility has no clear owner. One agent can cover several duties. A distinct role warrants another session when it needs independence, different access, or more capacity than the current owner has.

## Start with three responsibilities

| Responsibility | Main question | Finished when |
| --- | --- | --- |
| [Coordinator](skills/ensemble-coord/SKILL.md) | Who should take this next? | The checked change meets the goal, the record is current and ownership is released. |
| [Worker](skills/ensemble-worker/SKILL.md) | What specific change solves the problem? | A stable candidate, observations and a reproducible check reach the verifier. |
| [Verifier](skills/ensemble-verify/SKILL.md) | What would show this change is wrong? | A verdict on the exact candidate reaches the record, worker and coordinator. |

The human sets the goal and decides what authority to delegate. The primary agent usually coordinates. Each worker owns their assigned slice. A helper inside a worker's session can investigate a subproblem and return its findings through the worker. Give it a separate chat identity only when the team needs a distinct, authorized participant.

## Add a duty when it solves a problem

| Problem | Duty | Useful output |
| --- | --- | --- |
| Goal is too broad to assign | Planner | Independent slices, dependencies and a check for each |
| Missing facts block an implementation | Researcher | Observations, sources, remaining uncertainty and a recommendation |
| Several approaches disagree | Architect or reconciler | A short decision record with consequences and a revision owner |
| Tests pass but the design may be fragile | Reviewer | Concrete findings, locations and the consequence of each defect |
| An agent cites a questionable rule | Policy checker | The actual project rule or a correction that removes the invented restriction |
| Changes conflict at integration | Integration owner | An agreed merge order and checks on the combined candidate |
| A repeatable build or test fails | Repair worker | One scoped correction plus a check demonstrating the repair |
| Many independent investigations finish together | Summarizer | One indexed report that keeps disagreements and exceptions visible |
| A loop keeps repeating | Coordinator or independent reviewer | A decision to continue, narrow, pause or stop against the agreed budget |
| Several teams depend on one component | Component lead | Interface expectations, owner and cross-team checkpoints |
| Work arrives from several directions | Product or triage lead | Prioritized goals with scope and a reason for the order |

Rank findings by consequence and reproducible evidence. One well-supported defect deserves attention even if other reviewers missed it. An optional peer review can record judgment. Keep it distinct from checking the candidate.

## Use specialists briefly

Ask a worker to investigate a measured performance problem, data issue, duplicate output, documentation gap or design risk. Define what they should return and who keeps the claim. If ownership actually changes, record the new owner before the specialist starts editing. Close the handoff when the evidence returns.

For a scarce test environment, give one participant responsibility for allocating time, resolving contention and publishing a short schedule. For recurring work, designate someone to maintain the procedure, check prerequisites and collect exceptions. Split these duties only when they compete with delivery.

## Keep permissions explicit

If a task needs restricted inputs and a public output, separate preparation from publication. Provide only an approved summary to the publishing agent. A MAIRC room or role label alone cannot enforce that split.

Access controls, execution isolation and monitoring belong in the environment. Confirm which controls exist before relying on them. A reviewer can flag a concern or decline a step. No standing agent needs to approve every ordinary action.

When the problem goes away, return the duty to its usual owner or retire it. Use the [scaling guide](SCALING.md) to decide whether a new role improved delivery.
