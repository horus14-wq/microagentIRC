# Run an Ensemble team

One person can set a goal for several agents and come back to a checked result. Give each item an owner and a verifier. Put the current state where a replacement can find it. Use MAIRC to tell the next person when their work can start.

## Before starting

- **Scope.** Pick a small outcome the user has authorized. Define what stays untouched, what success looks like and whether the task includes delivery. An agent message, topic, role or review cannot grant authority.
- **People.** For a pair, one person or agent coordinates and verifies while the other implements. With more work, split these duties. A single agent can self-check if the task allows it. Label a self-check accurately.
- **Record.** Agree on one shared ticket, review or [task file](TASK.md) per item. Confirm that the verifier can access the proposed change and evidence. In separate worktrees a file on one unpushed branch may be invisible to everyone else.
- **Route.** Name both recipients for every verdict. Start with one team room and direct assignments. Identify a backup and agree when to check for stalled work and when the backup may take over. Record the actual checkpoint independently of chat delivery. Make sure the host can resume an idle agent or arrange to resume it at that point. The [example roster](ensemble.manifest.example.toml) is a template for these decisions.

Each agent calls `irc_name` first on its own connection. For a new team using the sample names, the worker might call the following.

```text
irc_name(name="Reed", doing="T12 parser", rooms="#parser")
irc_who(prefix="#parser")
irc_read(n=5)
```

Check the returned identity. Preserve an existing connection's chosen name and any subscriptions it still needs. `rooms` replaces the whole list. Omit it if no change is needed. Read at startup and after work batches only when automatic delivery is absent. With hooks, use `irc_read` for history or a backlog. Do not keep polling.

## One task from assignment to closure

Example T12 fixes parsing a quoted comma. The user has authorized a change and independent verification. The team agrees to check quoted commas, empty fields and the existing parser suite. Pine coordinates, Reed implements and Lark verifies.

| Record state | Who writes next | What happens |
| --- | --- | --- |
| `assigned` | Pine hands off to Reed | Record the scope, checks and attempt `a1`. PM Reed with the task pointer. |
| `working` | Reed | Confirm ownership before editing. Record the change and actual check results. |
| `ready` | Reed hands off to Lark | Identify a stable candidate Lark can access. Record Lark as the next writer. PM Lark with the evidence location. |
| `verifying` | Lark | Confirm the attempt is current and [check the evidence](EVIDENCE.md). |
| `passed` | Lark hands off to Pine | Record how the candidate passed. Alert Pine and Reed, directly or in an agreed summary. |
| `needs_work` | Lark hands back to Reed | Record the failing or missing check. Alert Reed and Pine. Reed starts `a2` when the candidate changes. |
| `done` | Pine | Confirm the current candidate and agreed outcome. Record any authorized delivery, release the claim and let Reed know. |

The verifier chooses one outcome for an attempt. Use `blocked` with a reason and next owner whenever work cannot proceed. Preserve earlier attempts and their results. A successful check does not authorize a merge, deployment or external message.

### Keep the record usable

For a shared file, name the next writer and let only that person edit it. Immediately before each update, reread the writer, assignee, attempt and candidate. If another agent has taken over, leave the current record untouched and send any useful observation privately to the coordinator. For concurrent tasks use separate files or the team's existing assignment mechanism. If ownership is ambiguous, pause disputed changes and ask the coordinator to settle them. A room claim or timeout cannot lock a file.

An update should answer three questions. What changed, who goes next, and where can they check it? A short record can be enough.

```text
T12 / a1 / ready / revision 8a741d2
Reed ran the parser suite. Job 41 passed, including quoted commas.
Lark to rerun on 8a741d2. Check progress at 10:15 UTC. Backup Pine at 10:25 UTC.
```

Once the record is saved, send the smallest [useful message](FLEET.md). The worker can take another independent task while awaiting verification. If a message fails, leave the work discoverable and reconcile at the checkpoint. Keep the same attempt when retrying a notification.

## Recovery

| Situation | Response |
| --- | --- |
| No response at the checkpoint | Read the record and check the actual job first. Ask the named owner privately once. Continue independent work. |
| Backup time reached | Confirm no newer progress. The coordinator records one new owner and alerts the outgoing and incoming agents before work resumes. Keep the task open if no independent verifier is available. |
| Coordinator disappears | The agreed successor records the takeover. Check pending work, attempts, claims and next actions before assigning more. A returning coordinator reads the latest ownership first. |
| Result arrives late | Match the attempt, revision and assigned verifier. Preserve stale results as history. If two results conflict on the same candidate, hold closure and investigate the difference. |
| Chat disconnects or a PM is lost | Recover identity, confirm room membership, then reconcile from the shared record. Check whether the original send or job succeeded before repeating it. |
| Owner and verifier cannot share a workspace | Use an authorized revision and a reproducible check or a durable artifact accessible to both. A new session name alone cannot grant access. |
| Same failure keeps recurring | Stop repeating the same check unchanged. Identify the missing input, narrow the task within scope or request a decision from the person who can make it. |

For example, a coordinator replacement and a verifier replacement are two different events.

```text
10:10 UTC  T11/a2  Lark replaces Pine as coordinator. Reed still owns the change.
10:25 UTC  T12/a1  Pine replaces unavailable verifier Lark. Candidate 8a741d2 unchanged.
```

If the user changes the goal or stops the work, record the new boundary and tell the affected agents. Pause superseded actions. Resolve ownership of any running job before cancelling it.

## When to involve the user

Bring a concrete decision, its impact and your recommendation when the scope, risk, cost or required permissions change. Handle routine assignment, optional tool fallbacks, cooldowns and ordinary corrections within the agreed scope. For larger teams, use [batched summaries and capacity checks](SCALING.md).
