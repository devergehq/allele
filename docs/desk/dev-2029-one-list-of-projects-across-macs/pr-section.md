## Design package

Ticket DEV-2029 · 14/14 requirements covered · [full package](docs/desk/dev-2029-one-list-of-projects-across-macs/README.md)

**Deviations from plan**

- **R-1** amended (r1→r2): ~~A session on a paired Mac shows under the matching local project, with that Mac's name~~ → A session on a paired Mac shows under the matching local project, with a short coloured tag for that Mac. The full name shows on hover and under Machines. *Reason: Q-1: you chose a tag instead of the full name*
- **D-6** (What stays under Machines) superseded by **D-10**

**Requirements**

- [x] **R-1** A session on a paired Mac shows under the matching local project, with a short coloured tag for that Mac. The full name shows on hover and under Machines
- [x] **R-2** A session on this Mac has no label
- [x] **R-3** When a Mac is unreachable, its sessions stay in place, greyed out, and say so
- [x] **R-4** Unpairing a Mac removes its sessions from every project
- [x] **R-5** A remote project with no match here stays reachable under Machines
- [x] **R-6** Open, interrupt and discard work as before from the new place
- [x] **R-7** With no paired Mac, the sidebar looks as it did before
- [x] **R-8** Folding a project also folds its sessions on other Macs, and the count on the folded row includes them
- [x] **R-9** The text filter finds a session by its Mac's name, and 'active only' applies to sessions on other Macs
- [x] **R-10** A session waiting for you on another Mac is as visible in its project as a local one
- [x] **R-11** A session still starting on another Mac shows in its project at once
- [x] **R-12** Each workspace window shows remote sessions only for the projects in that workspace
- [x] **R-13** R1: matching a remote project to a local one is decided in one place, the matching from DEV-2028
- [x] **R-14** R4: when the other Mac sends no Git remote and the name does not settle it, the project stays under Machines. Allele does not guess

**Decisions**

- **D-1** How a session names its Mac: *C* over A, B (R-1, R-2) — [why](docs/desk/dev-2029-one-list-of-projects-across-macs/decisions/D-1.md)
- **D-2** Where remote sessions go in a project: *A* over B, C (R-1, R-8) — [why](docs/desk/dev-2029-one-list-of-projects-across-macs/decisions/D-2.md)
- **D-3** How a tagged row says its Mac is unreachable: *B* over A, C (R-3) — [why](docs/desk/dev-2029-one-list-of-projects-across-macs/decisions/D-3.md)
- **D-4** The order of a mixed list: *A* over B, C (R-1, R-3, R-4) — [why](docs/desk/dev-2029-one-list-of-projects-across-macs/decisions/D-4.md)
- **D-5** Who picks a Mac's letters and colour: *B* over A, C (R-1) — [why](docs/desk/dev-2029-one-list-of-projects-across-macs/decisions/D-5.md)
- **D-7** Remote rows follow the same rules as local rows: *One set of rules for search, active only, folding, waiting and starting, used for every row* (R-6, R-8, R-9, R-10, R-11) — [why](docs/desk/dev-2029-one-list-of-projects-across-macs/decisions/D-7.md)
- **D-8** Matching a remote project to a local one: *The sidebar uses the matching from DEV-2028 and has no rules of its own* (R-13, R-14) — [why](docs/desk/dev-2029-one-list-of-projects-across-macs/decisions/D-8.md)
- **D-9** Groups with sessions from several Macs: *A* over B, C (R-1, R-8) — [why](docs/desk/dev-2029-one-list-of-projects-across-macs/decisions/D-9.md)
- **D-10** What stays under Machines: *A* over B, C (R-5, R-7, R-12, R-14) — [why](docs/desk/dev-2029-one-list-of-projects-across-macs/decisions/D-10.md)
