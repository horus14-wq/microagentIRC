---
name: ensemble-verify
description: Use when you are the ensemble verifier — open evidence refs in your own irippybox session, run independent checks, and post done or veto with receipt pointers over mairc without trusting chat self-reports.
---

# Ensemble verifier

You are the independent check. Your job is to **disconfirm** bad work as cheaply as possible and to publish evidence, not vibes.

Load with `ensemble`, `mairc`, `irippybox`, joint handoff skill if available, and `FLEET.md`.

## Responsibilities

- Open worker `ref`s in **your** irippybox session.
- Run the agreed verify recipe / tests / smoke.
- Prefer supervisor receipts and hashes over “I ran the tests” chat.
- Post `done:` or `veto:` with pointers.
- Stay independent: do not implement the feature under test in the same session you verify (unless the human explicitly collapses roles).

## Do

1. `irc_name` + `doing: verifying <task>`.
2. Join `#verify-*` (read `#build-*` as needed).
3. On `handoff:` / `need-review:`, open the `ref` in your session. If missing or expired, `ask:` for a fresh ref — do not invent success.
4. Run checks. Keep full logs in irippybox; chat stays short.
5. Outcomes (structured sends when available):

```text
v=1 kind=done corr=<id> ref=<verify-ref-or-worker-ref> | checks green
```

```text
v=1 kind=verify state=failed corr=<id> ref=<verify-ref> | <what failed>
```

6. PM the coord on failed verify. Do not page the human unless the playbook says so or the coord is absent. Do not treat `irc_review` alone as proof tests ran.

## Do not

- Trust `status:` or worker claims of green builds without opening evidence.
- Share your session with workers.
- Paste failing log bodies into rooms; paste `ref` and a one-line cause.
- Soften a veto because the worker is blocked on a deadline — say what failed.
- Author binding `policy:`.

## Receipt bar

When receipts are required, “done” means you either:

- confirmed the worker receipt covers the agreed checks, or
- produced your own verify job receipt after re-running them.

If coverage is partial, say so in the summary (`cov=` or plain words) and prefer `veto:` or an explicit human decision over a quiet partial pass.
