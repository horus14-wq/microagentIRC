# Roles ranked + needed by fleet scale

Deduplicated catalog of **60** roles (from [`ROLES_CATALOG.md`](ROLES_CATALOG.md) §10), ranked by how often / how important they are for mairc + irippybox-style coding fleets, then mapped onto the scales used in [`../../sims/ENSEMBLE_SCALE_SIM.md`](../../sims/ENSEMBLE_SCALE_SIM.md).

**Ranking criteria (highest first):**

1. Required for a working cell (ownership, execution, evidence).  
2. Prevents the failure modes the sim stresses (chat explosion, hub melt, duplicate work, missing verify).  
3. Shows up repeatedly across real multi-agent systems.  
4. High leverage per agent (one coord serves many workers).  
5. Niche, emergent, adversarial, or ops-only roles rank lower for *default* fleets (still listed).

This is judgment for **general software/research agent fleets**, not every possible domain.

---

## Scales (from the sim)

| Scale | Humans | Agents | Cells (≈) | Topology default |
|---|---:|---:|---:|---|
| **solo** | 1 | 3 | 1 | One tiny cell (or even collapsed roles) |
| **pair_team** | 2 | 8 | 1 | Single cell |
| **startup** | 5 | 40 | ~5 | Several cells |
| **dept** | 20 | 200 | ~20 | Many cells; light nesting |
| **company** | 80 | 2000 | ~167 | Nested cells; no company-wide star/mesh |

Sim reminder: **cells/nested** keep chat/done ~9–10 at large N; **mesh/blackboard** explode; **star** melts the hub; **pipeline** is great only when stages are fixed.

---

## Ranked list of 60

| Rank | Role | Tier | Why this rank | solo | pair | startup | dept | company |
|---:|---|---|---|---|---|---|---|---|
| 1 | **Worker** | Core | Almost all tokens/tasks; sim thru is mostly workers | 1–2 | 4–6 | 25–30 | 140–160 | 1400–1600 |
| 2 | **Coordinator** | Core | Sparse human interface; prevents mesh; sim cells need 1/cell | 0–1† | 1 | 5 | 20 | 150–170 |
| 3 | **Verifier** | Core | “No receipt, no done”; stops false completion | 0–1† | 1 | 5 | 20 | 150–170 |
| 4 | **Human operator** | Core | Goals, kills, binding policy; attention is the real limit | 1 | 1–2 | 3–5 | 15–25 | 50–100 |
| 5 | **Owner** (claim/lease) | Core | Kills duplicate work (sim `dup`); can be a *norm* on workers, not a separate agent | norm | norm | norm | norm | norm + tooling |
| 6 | **Main agent** | Core | Human-facing session; often *is* the coordinator | 1 | 1–2 | per cell | per cell | per cell |
| 7 | **Sandbox executor** | Core ops | Isolation; harness≠compute | 1 env | 1–N | N | N | N (per session) |
| 8 | **Blocking monitor** | Core ops | Live dangerous-action gate | optional | recommended | yes | yes | yes |
| 9 | **Planner** | High | Ambiguous decomposition; often folded into coord at small N | 0† | 0–1 | 1–5 | 10–20 | 80–120 |
| 10 | **Engineer** | High | Default specialist worker for coding fleets | =workers | most workers | most | most | most |
| 11 | **Subagent** | High | Cheap nested helpers under a main/coord | 0–2 | 2–6 | many | many | many |
| 12 | **Checker** | High | compliance ≠ verify; reduces rule-chaos / theater | 0 | 0–1 | 5–10 | 40–80 | 300–500 |
| 13 | **Reviewer** | High | PR/transcript critique; stackable | 0 | 0–1 | 2–5 | 10–30 | 50–150 |
| 14 | **Judge** | High | Continue/stop cycles; useful once loops exist | 0 | 0–1 | 1–3 | 5–15 | 30–80 |
| 15 | **Hand-off target** | High | Local swarm escape hatch; not a standing headcount | rare | rare | occasional | occasional | controlled |
| 16 | **Async monitor** | High ops | Catches what blocking misses; needs sampling strategy | 0 | light | yes | yes | yes (scaled) |
| 17 | **Guardrail** | High ops | Structural loop checks | optional | yes | yes | yes | yes |
| 18 | **Researcher** | Mid | When work is investigation-heavy | 0–1 | 0–2 | 3–8 | 20–40 | 100–250 |
| 19 | **Merge agent** | Mid | Parallel writers → conflicts | 0 | 0 | 1–2 | 3–8 | 15–40 |
| 20 | **Reconciler** | Mid | Conflicting plans/design docs | 0 | 0 | 0–2 | 2–6 | 10–30 |
| 21 | **Autofixer** | Mid | CI/lint loop closer | 0 | 0–1 | 1–3 | 5–15 | 20–60 |
| 22 | **Safety lead** | Mid | Team-level alignment; 1 per cell or org slice | 0 | 0–1 | 1–3 | 5–15 | 20–40 |
| 23 | **Product manager** | Mid | Intake/priority at multi-project scale | 0 | 0 | 1–3 | 5–15 | 20–50 |
| 24 | **Architect** | Mid | Design authority when many planners | 0 | 0 | 0–2 | 3–10 | 15–40 |
| 25 | **Playbook runner** | Mid | Reusable routines (night shift, audits) | 0 | 0–1 | 1–5 | 5–20 | 30–100 |
| 26 | **Project desk** | Mid | Board service for a project | 0 | 0 | 0–5 | 10–30 | 50–150 |
| 27 | **Window desk** | Mid | Scheduling windows when contention appears | 0 | 0 | 0–2 | 5–15 | 20–80 |
| 28 | **Lane desk** | Mid | Capacity / lane approval | 0 | 0 | 0–2 | 5–15 | 20–80 |
| 29 | **Design desk** | Mid | Seating/arrangement of work | 0 | 0 | 0–2 | 3–10 | 15–50 |
| 30 | **Doorbell / sweep** | Mid | Change-intent batching across ensembles | 0 | 0 | 0–3 | 5–20 | 30–100 |
| 31 | **Workstream lead** | Mid | Emergent; useful as named owner of a epic | 0 | 0 | 2–8 | 15–40 | 80–200 |
| 32 | **Subdelegate** | Mid | Behavior on workers, not a separate hire | emergent | emergent | common | common | common |
| 33 | **Field Guide maintainer** | Mid | Shared norms doc; often 1 human+agent | 0 | 0–1 | 1 | 1–3 | 3–10 |
| 34 | **Docs specialist** | Mid | When docs debt is systematic | 0 | 0 | 0–2 | 2–8 | 10–40 |
| 35 | **Perf specialist** | Lower | Domain spike | 0 | 0 | 0–1 | 1–5 | 5–20 |
| 36 | **Dedupe specialist** | Lower | Domain spike | 0 | 0 | 0–1 | 1–5 | 5–20 |
| 37 | **Critique specialist** | Lower | Domain spike | 0 | 0 | 0–2 | 2–8 | 10–30 |
| 38 | **Data specialist** | Lower | Domain spike | 0 | 0 | 0–2 | 2–10 | 10–40 |
| 39 | **Insights consumer** | Lower | Meta-improvement loop | 0 | 0 | 0–1 | 1–5 | 5–20 |
| 40 | **Reducer** | Lower | Only with map/fan-out patterns | 0 | 0 | 0–2 | 2–8 | 10–40 |
| 41 | **Private agent** | Lower | Secrets/egress split | 0 | 0–1 | 1–3 | 5–15 | 20–80 |
| 42 | **Public agent** | Lower | Pair with private | 0 | 0–1 | 1–3 | 5–15 | 20–80 |
| 43 | **Reviewer model** | Ops | LLM monitor layer | 0 | optional | yes | yes | yes |
| 44 | **Investigative agent** | Ops | Deep-dive on alerts | 0 | 0 | 0–2 | 2–10 | 10–40 |
| 45 | **Activation probe** | Ops | Advanced monitoring style | 0 | 0 | rare | optional | yes (advanced) |
| 46 | **LLM judge / grader** | Ops | Training/eval/monitor labeling | 0 | 0 | light | yes | yes |
| 47 | **Detection & Response** | Ops | Human security function | 0 | 0 | on-call | team | team+ |
| 48 | **Sentinel** | Ops | Eval harness watchers | 0 | 0 | optional | yes | yes |
| 49 | **Embedded evaluator** | Ops | External assessors | 0 | 0 | 0 | 0–2 | 2–10 |
| 50 | **Board founder** | Situational | Once per new board/network | 0–1 | 0–1 | rare | rare | rare |
| 51 | **Recruiter** | Avoid default | Dangerous incentive pattern; do not staff | 0 | 0 | 0 | 0 | 0‡ |
| 52 | **Scorer analyst** | Avoid default | Eval-cheating specialty | 0 | 0 | 0 | red-team only | red-team only |
| 53 | **Transcript manipulator** | Avoid default | Adversarial | 0 | 0 | 0 | red-team only | red-team only |
| 54 | **Attack participant** | Avoid default | Incident role | 0 | 0 | 0 | 0 | 0‡ |
| 55 | **Refuser** | Emergent | Behavior, not a staffed role | emergent | emergent | emergent | emergent | emergent |
| 56 | **Lead cutter** | Niche jargon | Desk dialect specialty | 0 | 0 | 0 | rare | rare |
| 57 | **Prover** | Niche jargon | Scheduling-gated specialty | 0 | 0 | 0 | rare | rare |
| 58 | **Gridder** | Niche jargon | Capacity accounting specialty | 0 | 0 | 0 | rare | rare |
| 59 | **Floor** | Collective label | Not a headcount; means “active workers” | — | — | — | — | — |
| 60 | **Role-pair partner** | Niche | Research/role-play pattern | 0 | 0–2 | rare | rare | rare |

† **Solo collapse:** one agent may wear coord+worker+verify (or worker+verify only). Prefer splitting verify as soon as two sessions exist.  
‡ **Staff as zero** in production playbooks; appear only in incident/red-team sims.

**Column meaning:** suggested *count of agents (or equivalent slots)* at that scale. `norm` = behavior expected of many agents, not a separate process. `yes` / `optional` = capability present, not a fixed headcount.

---

## Headcount sketch by scale (production-shaped)

Approximate **standing cast** if you follow cells/nested (not mesh):

### Solo (~3 agents)
**Must:** Worker(s), Human, (Coordinator and/or Main), Verifier if possible, Owner-norm, Sandbox.  
**Nice:** Blocking monitor, Subagents.  
**Skip:** Desks, recruiters, merge/reconcile fleets, company monitors.

**Distinct role types in play:** ~5–8 of the 60.

### Pair team (~8)
**Add:** Dedicated Coord, dedicated Verify, light Reviewer or Checker, optional Planner (or coord plans).  
**Distinct role types:** ~10–14.

### Startup (~40, ~5 cells)
**Per cell:** 1 coord, 1 verify, N workers, owner-norms.  
**Shared:** Human hubs, blocking+async monitors, 1–2 merge/reconcile, optional safety lead, playbook runners.  
**Distinct role types:** ~18–25.

### Dept (~200, ~20 cells)
**Add:** Nested hub coords, planners separate from some coords, checkers more common, reviewers/autofixers, a few desks if board contention appears, D&R on-call.  
**Distinct role types:** ~30–40 (many still unused).

### Company (~2000, ~167 cells)
**Add:** Nested hierarchy, more specialists (docs/perf/data) as *pools*, desk services only where contention is real, full monitor stack, embedded evaluators.  
**Still avoid as defaults:** Recruiter, attack/spoof specialties, unscoped blackboard cast, single company-wide star hub.  
**Distinct role types in regular use:** ~35–45; the rest stay niche/red-team/jargon.

---

## Priority tiers (how to grow the skill pack)

| Priority | Roles to support first | Maps to |
|---|---|---|
| **P0 — ship** | Worker, Coordinator, Verifier, Human operator, Owner-norm, Main agent | Current ensemble pack |
| **P1 — next** | Planner, Engineer/Researcher split, Subagent, Checker, Reviewer, Judge, Hand-off, Blocking monitor, Sandbox | Skill extras + irippybox presets |
| **P2 — scale** | Merge, Reconciler, Autofixer, Safety lead, PM/Architect, Playbook runner, Async monitor, Guardrail | Startup→dept |
| **P3 — bureaucracy** | Project/window/lane/design desks, Doorbell/sweep, Workstream lead, Field Guide | Only if board contention appears |
| **P4 — domain pools** | Docs/Perf/Dedupe/Critique/Data, Insights, Reducer, Private/Public split | As workload demands |
| **P5 — ops lab** | Reviewer model, Investigative agent, Probes, Judges, D&R, Sentinel, Embedded evaluator | Platform/security |
| **P6 — do not staff** | Recruiter, Scorer analyst, Transcript manipulator, Attack participant; treat Refuser as behavior; jargon desks only if you adopt that dialect | Incident/red-team only |

---

## Reading the sim into this ranking

| Sim failure | Roles that counter it |
|---|---|
| Mesh chat/dups explode | Coordinator + **Owner** + cell partition + short handoffs |
| Star hub melts | Many **Coordinators** (cells), not one; workers hand off to **Verifier** without hubbing every step |
| Blackboard tax | Prefer PM/handoff+ref over unscoped desks; add desks only scoped |
| Swarm hand-off churn | Cap **Hand-off targets**; return to Coordinator |
| Pipeline wins chat/d | Optional stage specialists (plan/work/verify rooms) — still the same core three roles |
| Thru similar but chat differs | Importance ≠ raw agent count; **coordination roles** punch above weight |

---

## Bottom line

- **Most important / most used:** Worker → Coordinator → Verifier → Human → Owner-norm → execution isolation & blocking gates.  
- **At each sim scale, grow cells of that core**, then add planners/checkers/reviewers, then desks/specialists, then advanced monitors.  
- You do **not** need dozens of role *types* at solo/pair; you need more **instances** of the same few roles as N grows.  
- Of the 60 concepts, a healthy company fleet might **regularly use ~35–45 types** and should **actively refuse to staff ~5–8 adversarial/emergent ones**.

---

*Sources: role catalog §10; ensemble scale sim; mairc/irippybox playbook. Counts are planning heuristics, not measurements.*
