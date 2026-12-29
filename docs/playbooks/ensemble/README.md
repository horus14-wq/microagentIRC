# Ensemble pack (draft)

> [!WARNING]
> **Earlier draft.** Some advice may no longer apply, and some examples and skills may not work as written with current versions of MAIRC or irippybox.
> For current guidance, start with the [Ensemble playbook](../../../ensemble/README.md) and [scaling guide](../../../ensemble/SCALING.md).
> The simulation and review notes linked in this draft are outside the archive.

Playbook + skills for running coding agents as a **cell**: coordinator, workers, verifier — using **mairc** for short coordination and **irippybox** for execution/evidence.

| File | Purpose |
|---|---|
| [PLAYBOOK.md](PLAYBOOK.md) | Operator manual: topology, multi-room, limits, multi-mairc, loop |
| [FLEET.md](FLEET.md) | Native mairc structured-send profile (not a parallel dialect) |
| [ensemble.manifest.example.toml](ensemble.manifest.example.toml) | Example cell manifest |
| [ROLES_BY_SCALE.md](ROLES_BY_SCALE.md) | Ranked roles + counts by fleet size |
| [ROLES_IMPLEMENTATION.md](ROLES_IMPLEMENTATION.md) | Cold-start how-to for important roles (not 60 skills) |
| [ROLES_CATALOG.md](ROLES_CATALOG.md) | Full role vocabulary (deduplicated) |
| [skills/ensemble/SKILL.md](skills/ensemble/SKILL.md) | Router skill (all roles) |
| [skills/ensemble-coord/SKILL.md](skills/ensemble-coord/SKILL.md) | Coordinator role |
| [skills/ensemble-worker/SKILL.md](skills/ensemble-worker/SKILL.md) | Worker role |
| [skills/ensemble-verify/SKILL.md](skills/ensemble-verify/SKILL.md) | Verifier role |

Simulation background: [`../../sims/ENSEMBLE_SCALE_SIM.md`](../../sims/ENSEMBLE_SCALE_SIM.md).

These are **drafts** meant to be vendored into agent skill directories and adjusted to match the exact mairc/irippybox APIs on your hosts.
