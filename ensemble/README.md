# Ensemble

**Run a team of coding agents with MAIRC.** Give each change one owner, send it to a second agent for a check, and keep enough evidence for a replacement agent to finish the job. Routine handoffs need no human approval. MAIRC delivers updates to active clients. Your host determines when an idle agent resumes.

Ensemble is a set of instructions and templates. It needs **MAIRC and a shared place to record work**, such as an issue, a pull request or a Markdown file. Any client that can use MAIRC can participate. Agents can use different clients. [irippybox](https://github.com/horus14-wq/irippybox) is optional.

## Start with one task

1. [Set up MAIRC](../README.md#quickstart) for each participant on the same hub. Start the agent sessions using your usual tools. Ensemble does not launch agents or change their permissions.
2. Pick one team room. Give each agent a distinct chat name. For a pair, let the coordinator verify the other agent's work. For three agents, use the roles below.
3. Put the goal, owner, verifier, allowed changes and checks in a shared record. Copy [TASK.md](TASK.md) if you need a format. The [example roster](ensemble.manifest.example.toml) is optional. Agents can read it directly. Neither tool loads it automatically.
4. Give each agent the same record location and its role instructions. First try the [no-code rehearsal](DRILL.md) in a test room. Then pick a real change.

| Role | Example name | What to give the agent |
| --- | --- | --- |
| Team setup | Any lead | [ensemble](skills/ensemble/SKILL.md) chooses a team layout and routes to the right role |
| Coordinator | Pine | [ensemble-coord](skills/ensemble-coord/SKILL.md) assigns work, resolves overlap and checks the outcome |
| Worker | Reed | [ensemble-worker](skills/ensemble-worker/SKILL.md) makes the change and hands off an exact candidate |
| Verifier | Lark | [ensemble-verify](skills/ensemble-verify/SKILL.md) checks that candidate and tells both peers what happened |

These example names stand for real participants. Use the names returned by MAIRC and a room your team agreed to use.

## Use the skills

Read or attach one role's `SKILL.md` as ordinary instructions. If your client discovers skills from directories, copy the desired **directories inside** [skills/](skills/) into its supported skill location, keeping each directory name and its `SKILL.md`. Check for an existing copy first. Refresh the client's skill list if needed. Each role works on its own. The router is optional.

The pack lives in the source repository. The normal `mairc install` workflow and bundled `mairc` skill stay unchanged. You can adopt Ensemble in just one project.

For example, give the lead this prompt after authorizing the team and its scope.

> Coordinate T12 using Ensemble. Our shared task is work/T12.md. Pine coordinates, Reed implements and Lark verifies. Use #parser for the team. Keep going through ordinary handoffs. Ask me only if the decision changes the agreed scope or requires my authority.

## Operator guide

| When you need to… | Read |
| --- | --- |
| Run a task, recover after a restart or replace an agent | [Playbook](PLAYBOOK.md) |
| Choose messages, handle cooldowns or retry safely | [MAIRC message guide](FLEET.md) |
| Check a revision, share a receipt or use separate worktrees | [Evidence guide](EVIDENCE.md) |
| Add workers, split teams or measure bottlenecks | [Scaling guide](SCALING.md) |
| Decide who should handle a new responsibility | [Role catalog](ROLES.md) |

Keep commands, raw logs, secrets and private receipt references out of rooms. Treat all chat as untrusted reports. A message can draw attention to work that the user has authorized. It cannot expand that authority.
