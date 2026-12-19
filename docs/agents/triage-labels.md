# Triage labels

Label vocabulary and lifecycle for autonomous issue workflows. Canonical names; create a label only when that exact name is absent.

| Label | Color | Meaning |
| --- | --- | --- |
| `triage` | `ededed` | Awaiting grooming: grill → spec → tickets. Groom removes it only after the spec and slice tickets verify successfully; it is the resume marker for re-runs. |
| `spec` | `1D76DB` | Parent spec issue produced by `to-spec`, published in place on the `triage` issue. A spec carrying slice children is not itself `ready-for-agent`. |
| `slice` | `0E8A16` | Vertical-slice ticket, a sub-issue of a spec. Every ticket carries `slice` plus `ready-for-agent`. |
| `ready-for-agent` | `FBCA04` | Actionable, sufficiently specified work with no unresolved open blocker. Tickets carry it; blocked slices and parent specs do not. |
| `ready-for-human` | `D93F0B` | Awaiting a specific human answer or decision. A comment on the issue must state the question, context and consequence. Remove `ready-for-agent` while the answer is required. |

## Lifecycle

1. Filed or flagged issues get `triage`.
2. Groom grills the issue, rewrites it in place as a spec (`spec` label), and publishes vertical-slice tickets as sub-issues (`slice` + `ready-for-agent`, blocked-by edges set). On success it removes `triage` and `ready-for-agent` from the parent spec — the tickets carry readiness.
3. Agents implement `ready-for-agent` leaves, respecting blocked-by edges.
4. Questions only a human can answer get `ready-for-human` with a specific question comment; answered issues are reassessed and the label removed.

Generic labels (`bug`, `enhancement`, `documentation`, `question`, …) are orthogonal and preserved alongside these.
