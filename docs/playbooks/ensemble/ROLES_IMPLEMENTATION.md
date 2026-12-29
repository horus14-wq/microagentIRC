# Role implementation guide (agent-ready)

For an agent or operator standing up an ensemble **without** prior chat context.

**Do not create one skill per catalog role.** Most of the 60 names are variants, ops gates, or “do not staff.” Implement with:

| Layer | What |
|---|---|
| **Skills (keep few)** | `ensemble` + `ensemble-coord` + `ensemble-worker` + `ensemble-verify` (+ host `mairc` / `irippybox` / `irippybox-mairc`) |
| **This doc** | How to run important roles, including ones that are *norms* or *optional add-ons* |
| **Catalog** | [`ROLES_CATALOG.md`](ROLES_CATALOG.md) / [`ROLES_BY_SCALE.md`](ROLES_BY_SCALE.md) — reference only |

Protocol: [`FLEET.md`](FLEET.md). Ops: [`PLAYBOOK.md`](PLAYBOOK.md).

---

## 0. Minimum viable cell (implement this first)

1. Create three irippybox sessions with distinct names: `coord-…`, `worker-…`, `verify-…` (solo may collapse to 1–2).
2. Each agent: load skills for its role → `irc_name` once → set `doing` → join only its rooms.
3. Rooms: `#plan-<cell>`, `#build-<cell>`, `#verify-<cell>`.
4. Durable success criteria in a repo ticket/ADR; chat only points with `kind=decision` if needed.
5. Loop: assign → claim → work → PM `kind=handoff` + `ref` → verify opens receipt → `kind=done` or `kind=verify state=failed`.

If anything in the capability matrix is missing, use the fallbacks in the playbook §4.3 — do not invent a second chat dialect.

---

## 1. Core roles (P0) — always know these

### 1.1 Human operator

| | |
|---|---|
| **Is a separate agent?** | No — the human (or host chat outside mairc) |
| **Does** | Sets goals, binds policy in durable artifacts, approves risky scope, kill/stop, resolves decision-needed |
| **Does not** | Live in `#build` reading every line |
| **Success** | Sparse steers; agents escalate only when blocked on a real decision |

### 1.2 Coordinator (`ensemble-coord`)

| | |
|---|---|
| **Sessions** | Own irippybox session (light use); own mairc name |
| **Rooms** | `#plan-*`, `#build-*`; `#hub` if nested |
| **Does** | Decompose goal; assign; watch claims/handoffs; escalate; talk to other coords |
| **Does not** | Own all implementation; sit on every test run; invent binding policy in chat |
| **Key messages** | Topic on `#plan`; `kind=ask` to human; resolve double-claims |
| **Success** | Workers claim and ship; verify outcomes land; human rarely interrupted |

### 1.3 Worker (`ensemble-worker`)

| | |
|---|---|
| **Sessions** | Own irippybox work session |
| **Rooms** | `#build-*` only (typical) |
| **Does** | `kind=claim` → implement → job/notify → PM verifier `kind=handoff` + `ref` → `kind=release` |
| **Does not** | Declare done when a verifier exists; paste logs; join `#hub` |
| **Also plays** | **Owner-norm** (holds claim); may be labeled engineer/researcher by prompt |
| **Success** | Evidence ref opens cleanly; claim released; no silent scope creep |

### 1.4 Verifier (`ensemble-verify`)

| | |
|---|---|
| **Sessions** | Own irippybox verify session (not the worker’s) |
| **Rooms** | `#verify-*` (+ read `#build-*` if needed) |
| **Does** | Open `ref` / re-run checks; post `kind=done` or `kind=verify state=failed` with pointer; PM coord on failure |
| **Does not** | Trust chat “tests passed”; treat `irc_review` as a test receipt; implement the feature under test in the same session |
| **Success** | Broken work gets `state=failed`; green work has openable evidence |

### 1.5 Main agent / subagent

| | |
|---|---|
| **Main agent** | Usually the same process as coord or solo worker — human-facing root |
| **Subagent** | Nested helper under one session (host feature). Tool-limit it. Do not give it a second mairc identity unless the human wants a visible peer |
| **Implement** | Host/CLI feature — not a separate ensemble skill |

### 1.6 Owner (claim holder)

| | |
|---|---|
| **Separate skill?** | No — **norm on workers** |
| **Implement** | Structured `kind=claim` / `release` with `ttl` when possible; coord arbitrates conflicts |
| **Enforcement** | Optional outside mairc (hooks, review rules) |

### 1.7 Sandbox executor / blocking monitor

| | |
|---|---|
| **Separate ensemble skill?** | No — product/config (irippybox sandbox profiles, host blocking monitors, etc.) |
| **Implement** | Turn on host gates; document in cell manifest what is enforced |

---

## 2. High-value add-ons (P1) — add when scale or pain appears

Add as **prompt/persona + same tools**, or a thin extra skill later. Do **not** require mairc changes.

### 2.1 Planner

- **When:** Goals are ambiguous; coord is overloaded with decomposition.
- **How:** Separate session or coord mode: read-only tools, write task list / ADR outline, hand off to workers with `kind=handoff` (no heavy edits).
- **Rooms:** `#plan-*`.
- **Stop when:** Plan is claimable slices with success checks.

### 2.2 Engineer vs researcher (worker specialties)

- **When:** Mixed coding + investigation load.
- **How:** Same `ensemble-worker` skill; specialize via `doing` + system prompt (“you only research” / “you only implement”).
- **Do not** invent new chat kinds.

### 2.3 Checker (≠ verifier)

- **When:** Agents invent fake rules or compliance theater.
- **How:** Sibling session or subagent that reviews another agent’s plan/actions against **repo policy docs** and posts `kind=correction` or PM `kind=ask`. Soft nag by default.
- **Does not** replace verify receipts.

### 2.4 Reviewer

- **When:** PR quality matters beyond tests.
- **How:** After verify (or in parallel): read diff + receipt; optional `irc_review`; findings must cite files. Can stack 2–3 cheap reviewers and keep only repeated findings.
- **Not** a substitute for `kind=done` evidence when receipts are required.

### 2.5 Judge

- **When:** Long autonomous loops (plan→work→verify cycles).
- **How:** Coord or tiny session decides continue/stop/replan from verify outcomes + budget. One line: `kind=decision` pointing at the continue/stop note, or PM to human.

### 2.6 Hand-off target (local swarm)

- **When:** Worker needs a named specialist once.
- **How:** Single `kind=handoff` + claim transfer; **cap** further hand-offs; return to coord if stuck.

---

## 3. Scale add-ons (P2) — startup → dept

| Role | When to add | How to implement without new mairc features |
|---|---|---|
| **Merge agent** | Parallel writers conflict often | Dedicated worker session on merge-only tasks; claim merge keys |
| **Reconciler** | Conflicting plans/ADRs | Planner-like session; output one ADR; `kind=decision` |
| **Autofixer** | CI noise | Worker bound to CI failures only; verify still required |
| **Safety lead** | Multi-cell / sensitive repos | Human or one agent that owns `docs/SECURITY.md`; others only `kind=decision` point at it |
| **Product manager** | Multi-project intake | Human or agent that prioritizes tickets; does not join every `#build` |
| **Architect** | Cross-cutting design | Same as reconciler with design authority docs |
| **Playbook runner** | Night routines | Scheduled host job + one mairc status line; hard budget |
| **Async monitor / guardrail** | Platform maturity | Product settings — not ensemble chat roles |

**Desks** (window/lane/design/project/doorbell): only if board contention is real. Prefer better room topics and claims first. If needed, they are **named agents or rotating duties** posting structured lines in a service room — still advisory.

---

## 4. Do not staff by default (P6)

| Role | Why |
|---|---|
| Recruiter | Bad incentive pattern; do not staff |
| Scorer analyst / transcript manipulator / attack participant | Red-team only |
| Unscoped blackboard “everyone watches” cast | Sim: board tax ≈ mesh |
| Company-wide single hub (star) | Sim: hub melt |

Treat **refuser** as behavior (agent declines a step), not a hired role.

---

## 5. Skills strategy (answer in one place)

| Question | Answer |
|---|---|
| Write 60 skills? | **No** |
| Update existing 4 skills? | **Yes, keep them protocol-accurate** (structured kinds, no binding policy, review≠verify) |
| Need more skills now? | **Optional later:** thin `ensemble-checker`, `ensemble-planner`, `ensemble-reviewer` when you actually run those roles often |
| How does a cold agent implement? | Read **PLAYBOOK → FLEET → this file → role skill**; use catalog only for naming/priority |
| Flesh out all 60 deeply? | **No** — flesh out P0–P2 (this file); leave P3–P6 as catalog stubs |

---

## 6. Cold-start checklist for an implementing agent

1. Read `PLAYBOOK.md` §§1–5 and scale cheat sheet.  
2. Read `FLEET.md` (structured kinds only).  
3. Identify scale → pick cell count from cheat sheet.  
4. Write/copy `ensemble.manifest.example.toml` for the cell.  
5. Start sessions; load role skills; join rooms.  
6. Confirm capability fallbacks (playbook §4.3).  
7. Run one vertical slice: tiny task through handoff → verify → done.  
8. Only then add P1 roles if a concrete pain appears.

---

*This guide is the implementation layer. The long role list is vocabulary; the cell is the product.*
