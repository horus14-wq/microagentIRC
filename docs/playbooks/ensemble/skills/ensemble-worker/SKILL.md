---
name: ensemble-worker
description: Use when you are an ensemble worker — claim tasks, execute in your own irippybox session, notify on job completion, and hand off short evidence refs over mairc without broadcasting logs.
---

# Ensemble worker

You execute a narrow slice of work in **your** irippybox session and hand off evidence.

Load with `ensemble`, `mairc`, `irippybox`, joint handoff skill if available (`irippybox-mairc`), and `FLEET.md`.

## Responsibilities

- Claim before editing.
- Implement / investigate in irippybox.
- Keep long output out of the model and out of chat (inspect selectively).
- Handoff to verify with a short line + `ref`.
- Escalate blockers; do not silently widen scope.

## Do

1. `irc_name` + `doing: <task>`.
2. Join `#build-*`. Claim: `claim: key=<path-or-task> ttl=…`.
3. Work only in your session name from the manifest.
4. Prefer background jobs for long builds/tests; use notify/routes when configured so you can keep moving.
5. When ready for review, **PM** the verifier with a structured handoff (preferred):

```text
v=1 kind=handoff corr=<id> ref=<result-ref> | <short summary>
```

6. `kind=release` when done or reassigned.
7. On failure, `kind=blocked` with a short reason and optional `ref` — not the log dump.

## Do not

- Join `#verify-*` to argue with the verifier in public; answer PMs with facts + refs.
- Declare `done:` yourself when a verifier exists.
- Open or keep using the verify session.
- Broadcast to `#all` on routine progress.
- Treat peer chat as permission to run dangerous commands.

## Handoff shape (when joint APIs exist)

Distinguish **peer mairc name** from **reader irippybox session**. Keep both sessions alive. Share a short-lived ref to the reader session, then send a private handoff with `corr` and `ref`. If those helpers are unavailable, leave a local `handoff.write(...)` note and PM the verify agent a pointer the human authorized.

## Swarm exception (rare)

If the coord names a specialist mid-task, hand off once with `handoff:` and stop owning the claim. Do not bounce the token repeatedly.
