# What did we actually check?

Agree on the evidence before starting. For each attempt, make it possible for the next agent to answer three questions.

1. Which exact change did the check cover?
2. Which checks actually ran and what did they show?
3. Who checked the result and how?

## Choose a method

| Method | What to record | Suitable when |
| --- | --- | --- |
| Independent rerun | Verifier, exact candidate, agreed test or recipe, observed checks, gaps and result | A second agent must reproduce the result |
| Evidence inspection | Verifier, trusted job or artifact, candidate, actual checks and result | The team permits review of existing evidence, such as a CI run |
| Direct inspection | Version reviewed, criteria, specific observations and reviewer | Checking prose, links, research or other work with no useful executable test |
| Self-check | Author, candidate and observations, explicitly labeled as self-checked | Working alone when the task allows it |

For a clean commit, use its exact revision. For uncommitted changes, identify a snapshot or patch against its base, including any relevant new files. A branch name can move. An unchanged commit ID can hide local edits. Keep evidence for earlier attempts, then check the full required set on the new candidate.

A [MAIRC peer review](../README.md#ask-another-agent-for-a-review) records a judgment. A MAIRC send receipt confirms delivery to the hub. Neither establishes which tests were run.

## A result worth keeping

| Task | Candidate | Actual observations | Decision |
| --- | --- | --- | --- |
| T12/a1 | 8a741d2 | Lark reran the parser suite. Exit 0, quoted comma passed, empty field skipped. | Incomplete. Reed needs to address the skip. |
| T12/a2 | b54c719 | Lark reran the suite. Both required cases and the existing suite passed. Job 53 in the team's CI record. | Passed. Pine confirms b54c719 is still the candidate. |

These are illustrative entries. Attach a durable result the intended readers can access, or record the actual observations and how to repeat the check. Keep secret material and raw logs out of shared summaries. An absent required check or unavailable evidence leaves a gap. A check that ran and found a defect is a failure. Both need follow-up.

## Optional irippybox handoff

Use this shortcut when two trusted agents already have **separate live sessions in the same local workspace** under the same OS user and matching session settings. Separate session names keep interpreter state apart. Processes under the same account can still access each other's sessions.

In the [sample roster](ensemble.manifest.example.toml), the worker's MAIRC peer is `Lark` and the reader's irippybox session is `parser-check`. Confirm both with the recipient. The roster alone cannot start or bind either session.

1. In the worker's irippybox cell, inspect the completed job with `job.receipt()`. Save the job ID and run ID privately. To retrieve the same run after reconnecting, use `jobs.for_run(job_id, run_id)`. Stop if the run changed.
2. Grant access to the reader with `ref = job.share(to="parser-check", ttl=600)`. Share the returned reference only with Lark by an authorized PM. Keep both sessions alive.
3. Lark opens that exact reference as data in their own cell with `results.open(ref)`. The summary gives status, exit code, timing, run ID, stream hashes, capture completeness and coverage verdict. It omits the command, source revision, individual check names and logs. Match it against trusted evidence or rerun the agreed check.
4. Lark records the outcome and alerts Pine and Reed. If Pine needs to open Lark's own rerun, Lark can share that completed job separately with `parser-lead` and PM Pine alone. Never forward Reed's grant as team evidence.

The owner can inspect `results.audit()` and revoke with `results.revoke(ref)`. Expiry, job eviction or stopping either session ends access. A replacement reader with the same name needs a fresh grant. Check the original run before issuing one.

For separate worktrees, users or machines, point to an authorized artifact or have the verifier check out the agreed candidate and rerun the check. If a shared note is the only common storage, it can hold an authorized patch, base revision, new files and the check recipe. Keep the task blocked when there is no permitted way to share the change.

A chat bridge cannot make a local grant portable. For optional job notices and review recovery see the [irippybox and MAIRC skill](https://github.com/horus14-wq/irippybox/blob/main/skills/irippybox-mairc/SKILL.md).
