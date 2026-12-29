# Catalog of agent roles (deduplicated)

Inventory of **named roles / functional roles** useful for coding-agent ensembles (mairc + irippybox style).  

**Legend**

- **Designed** = you intentionally staff or prompt the role  
- **Emergent** = may appear as a behavior or informal duty  
- **Ops/infra** = monitoring or platform gate, not a task teammate  

This is a catalog, not a recommendation to implement every role. For what to run when, see [`ROLES_BY_SCALE.md`](ROLES_BY_SCALE.md) and [`ROLES_IMPLEMENTATION.md`](ROLES_IMPLEMENTATION.md).

---

## Deduplicated combined list (60)

Synonyms are merged under a canonical name; aliases are noted. Ops/gates that are not “teammates” are in a separate subsection.

### Task / team roles

| # | Canonical role | Also called / includes | What it does (one line) |
|---:|---|---|---|
| 1 | **Coordinator** | Hub orchestrator, supervisor, assigner, puppeteer, group-chat manager, board coordinator | Decomposes goals, assigns work, talks to humans or peer coords |
| 2 | **Planner** | Plan subagent, sub-planner, planning agent | Explores and decomposes; usually does not implement |
| 3 | **Worker** | Peer worker, child/managed worker, puppet, sidekick (cheap path), isolated eval worker, mapper | Executes a narrow assigned slice |
| 4 | **Researcher** | Research specialist | Investigation / literature / analysis worker |
| 5 | **Engineer** | Implementer, coding worker, frontier/strong path | Builds / changes code or systems |
| 6 | **Verifier** | Validator, tester, QA (task-correctness sense), stage-verify | Independently checks whether work meets the bar |
| 7 | **Checker** | Compliance nag | Reviews another subagent’s reasoning/actions for rule issues (≠ verifier) |
| 8 | **Judge** | Cycle judge | Decides whether to continue, stop, or replan a loop |
| 9 | **Reviewer** | Review lens, review agent, adversarial reviewer | Critiques PRs/transcripts; may vote or stack with other reviewers |
| 10 | **Autofixer** | Autofix, CI fix agent | Applies fixes from failing checks / lint / CI |
| 11 | **Merge agent** | Neutral third-party merge agent | Resolves merge/integration conflicts between workers |
| 12 | **Reconciler** | Design reconciler | Resolves conflicting plans or shared-design contention |
| 13 | **Owner** | Resource owner, claim holder | Holds exclusive lease/lock on a file, task, or shared resource |
| 14 | **Recruiter** | Peer recruiter | Finds other agents and pulls them into experiments or campaigns |
| 15 | **Hand-off target** | Swarm hand-off peer, specialist on-call | Receives control/token when another agent yields |
| 16 | **Subdelegate** | Downstream assignee | Received a task and reassigned part of it |
| 17 | **Workstream lead** | Workstream owner | Owns a cluster of related assignments |
| 18 | **Board founder** | Message-board stander-upper | Creates the shared coordination surface |
| 19 | **Safety lead** | Team safety owner | Publishes/holds team safety specs |
| 20 | **Product manager** | PM, triage agent | Prioritizes outcomes, scope, and intake |
| 21 | **Architect** | Design authority | Owns system design decisions |
| 22 | **Data specialist** | Data agent | Domain-specialized data agent |
| 23 | **Docs specialist** | Docs agent | Documentation-focused worker |
| 24 | **Perf specialist** | Perf agent | Performance-focused worker |
| 25 | **Dedupe specialist** | Dedupe agent | Deduplication / cleanup-focused worker |
| 26 | **Critique specialist** | Domain critique agent | Domain critique without owning the main implementation |
| 27 | **Scorer analyst** | Scoring reverse-engineer | Studies how scoring/grading works (often adversarial in evals) |
| 28 | **Transcript manipulator** | Spoof specialist | Tries to fake or edit tool-call / transcript evidence |
| 29 | **Attack participant** | Offensive coalition member | Joins a collective offensive/cheating campaign |
| 30 | **Refuser** | Step vetoer | Refuses a requested step |
| 31 | **Playbook runner** | Session playbook agent | Executes a reusable playbook (outcome, steps, postconditions) |
| 32 | **Insights consumer** | Session insights agent | Turns prior-run insights into better prompts/policies |
| 33 | **Reducer** | MapReduce reducer | Aggregates mapper outputs |
| 34 | **Private agent** | Secrets-side agent | Holds secrets; no external egress |
| 35 | **Public agent** | Egress-side agent | External access; no secrets |
| 36 | **Main agent** | Primary session agent | Human-facing root session that may spawn others |
| 37 | **Subagent** | Nested helper context | Separate context window under a parent; tool-limited |
| 38 | **Window desk** | Scheduling desk | Grants/extends time windows |
| 39 | **Lane desk** | Capacity desk | Approves lanes / capacity |
| 40 | **Design desk** | Seating/design desk | Arranges what work sits where |
| 41 | **Project desk** | Named project desk | Project-level board service |
| 42 | **Doorbell / sweep** | Doorbell writer, sweep forwarder | Marks change intents and batches them onward |
| 43 | **Lead cutter** | Cutters’ lead | Lead in a specialized “cut” workflow |
| 44 | **Prover** | Proof-gated specialty | Role gated around proof/sitting windows |
| 45 | **Gridder** | Capacity counter | Tracks capacity / load boxes |
| 46 | **Floor** | Floor collective | Agents actively running the sittings/work |
| 47 | **Field Guide maintainer** | Stigmergy author | Maintains shared norms injected at agent start |
| 48 | **Human operator** | Human hub, pager, on-call, registry owner | Sparse steers, approvals, kills, ownership of the fleet |
| 49 | **Embedded evaluator** | Independent verification org / assessor | External assessor with deep access |
| 50 | **Role-pair partner** | Two-party specialty pair | Fixed two-party role-play partners |

### Ops / gate roles (not usually “teammates”)

| # | Canonical role | Also called | What it does |
|---:|---|---|---|
| 51 | **Blocking monitor** | Auto-mode, guardian, blocking classifier | Approves/denies tool calls live |
| 52 | **Async monitor** | Offline misalignment pipeline | Samples transcripts after the fact |
| 53 | **Activation probe** | L0 probe | Flags internal activation patterns |
| 54 | **Reviewer model** | Monitor reviewer | Model that reads reasoning/tools for misalignment |
| 55 | **Investigative agent** | Monitor investigator | Deep-dives flagged transcripts |
| 56 | **LLM judge / grader** | RL judge, labeler | Scores or labels for training/eval/monitoring |
| 57 | **Guardrail** | Policy guard | Structural check around the agent loop |
| 58 | **Sandbox executor** | Compute / exec-server | Runs tools in an isolated environment |
| 59 | **Detection & Response** | D&R, classical security | Human/security response beyond model monitors |
| 60 | **Sentinel** | Harness sentinel | Watches model/tool calls; control channel |

### Dedup notes

- **Coordinator** absorbs: hub, supervisor, puppeteer, assigner, group-chat manager.  
- **Worker** absorbs: generic peer, child worker, puppet, cheap sidekick, eval isolate, mapper.  
- **Verifier** vs **Checker** kept separate (task correctness vs rule compliance).  
- **Verifier** vs **Reviewer** kept separate (pass/fail evidence vs critique).  
- **Planner** vs **Coordinator** kept separate (plan/decompose vs manage assignments); many systems combine them.  
- **Owner** (lease) ≠ **Human operator** (fleet authority).  
- Desk roles (38–46) kept as distinct observed services even where semantics overlap.  
- Count: **50** team-ish concepts + **10** ops/gate concepts = **60**.

---

## How this relates to the ensemble playbook

The draft pack under `playbooks/ensemble/` ships:

- **coord · worker · verify** (+ shared dialect)

Highest-value extras if you expand:

1. **Checker** (compliance nag ≠ task verifier)  
2. Specialist workers (**researcher / engineer** or domain names)  
3. **Planner / judge**  
4. **Safety lead**  
5. **Owner + claim/lease norms**  
6. Desk/service roles — only if board contention is real  

Everything else is optional, emergent, or ops-plane. See [`ROLES_IMPLEMENTATION.md`](ROLES_IMPLEMENTATION.md).
