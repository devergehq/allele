# One list of projects across Macs

*Drafting Desk package · Ticket DEV-2029 · full tier · 14/14 requirements covered*

The ticket's own text is not in this package. To add it, export with --with-source.

## Deviations from plan

- **R-1** amended (r1→r2): ~~A session on a paired Mac shows under the matching local project, with that Mac's name~~ → A session on a paired Mac shows under the matching local project, with a short coloured tag for that Mac. The full name shows on hover and under Machines. *Reason: Q-1: you chose a tag instead of the full name*
- **D-6** (What stays under Machines) superseded by **D-10**

## Trace

| Requirement | D-1 | D-2 | D-3 | D-4 | D-5 | D-7 | D-8 | D-9 | D-10 | Status |
|---|:-:|:-:|:-:|:-:|:-:|:-:|:-:|:-:|:-:|---|
| **R-1** A session on a paired Mac shows under the matching local project, with a short coloured tag for that Mac. The full name shows on hover and under Machines | ● | ● |  | ● | ● |  |  | ● |  | ✅ Confirmed |
| **R-2** A session on this Mac has no label | ● |  |  |  |  |  |  |  |  | ✅ Confirmed |
| **R-3** When a Mac is unreachable, its sessions stay in place, greyed out, and say so |  |  | ● | ● |  |  |  |  |  | ✅ Confirmed |
| **R-4** Unpairing a Mac removes its sessions from every project |  |  |  | ● |  |  |  |  |  | ✅ Confirmed |
| **R-5** A remote project with no match here stays reachable under Machines |  |  |  |  |  |  |  |  | ● | ✅ Confirmed |
| **R-6** Open, interrupt and discard work as before from the new place |  |  |  |  |  | ● |  |  |  | ✅ Confirmed |
| **R-7** With no paired Mac, the sidebar looks as it did before |  |  |  |  |  |  |  |  | ● | ✅ Confirmed |
| **R-8** Folding a project also folds its sessions on other Macs, and the count on the folded row includes them |  | ● |  |  |  | ● |  | ● |  | ✅ Confirmed |
| **R-9** The text filter finds a session by its Mac's name, and 'active only' applies to sessions on other Macs |  |  |  |  |  | ● |  |  |  | ✅ Confirmed |
| **R-10** A session waiting for you on another Mac is as visible in its project as a local one |  |  |  |  |  | ● |  |  |  | ✅ Confirmed |
| **R-11** A session still starting on another Mac shows in its project at once |  |  |  |  |  | ● |  |  |  | ✅ Confirmed |
| **R-12** Each workspace window shows remote sessions only for the projects in that workspace |  |  |  |  |  |  |  |  | ● | ✅ Confirmed |
| **R-13** R1: matching a remote project to a local one is decided in one place, the matching from DEV-2028 |  |  |  |  |  |  | ● |  |  | ✅ Confirmed |
| **R-14** R4: when the other Mac sends no Git remote and the name does not settle it, the project stays under Machines. Allele does not guess |  |  |  |  |  |  | ● |  | ● | ✅ Confirmed |

● satisfies · ○ illustrates · ❌ nothing satisfies this requirement

## Contents

- [Requirements](requirements.md)
- [D-1 · How a session names its Mac](decisions/D-1.md) · ✅ Confirmed
- [D-2 · Where remote sessions go in a project](decisions/D-2.md) · ✅ Confirmed
- [D-3 · How a tagged row says its Mac is unreachable](decisions/D-3.md) · ✅ Confirmed
- [D-4 · The order of a mixed list](decisions/D-4.md) · ✅ Confirmed
- [D-5 · Who picks a Mac's letters and colour](decisions/D-5.md) · ✅ Confirmed
- [D-6 · What stays under Machines](decisions/D-6.md) · ⚪ Superseded
- [D-7 · Remote rows follow the same rules as local rows](decisions/D-7.md) · ✅ Confirmed
- [D-8 · Matching a remote project to a local one](decisions/D-8.md) · ✅ Confirmed
- [D-9 · Groups with sessions from several Macs](decisions/D-9.md) · ✅ Confirmed
- [D-10 · What stays under Machines](decisions/D-10.md) · ✅ Confirmed

---
*Check this package has not been edited since export:* `drafting-desk verify docs/desk/dev-2029-one-list-of-projects-across-macs`

<!-- drafting-desk manifest-digest: 6d1eccdbfd7a2e70f1e924d33f90c59b655778b2b8ebd98d385868c342a92b2e -->
<!-- drafting-desk package-digest: 849340807d4f31d121f5a9db991710131bcc866b4ea4c6c81b8f276765639701 -->
