# Requirements · One list of projects across Macs

| Ref | Kind | Requirement | Origin | Rev | Status |
|---|---|---|---|---|---|
| R-1 | criterion | A session on a paired Mac shows under the matching local project, with a short coloured tag for that Mac. The full name shows on hover and under Machines | ticket | r2 | ✅ Confirmed |
| R-2 | criterion | A session on this Mac has no label | ticket | r1 | ✅ Confirmed |
| R-3 | criterion | When a Mac is unreachable, its sessions stay in place, greyed out, and say so | ticket | r1 | ✅ Confirmed |
| R-4 | criterion | Unpairing a Mac removes its sessions from every project | ticket | r1 | ✅ Confirmed |
| R-5 | criterion | A remote project with no match here stays reachable under Machines | ticket | r1 | ✅ Confirmed |
| R-6 | criterion | Open, interrupt and discard work as before from the new place | ticket | r1 | ✅ Confirmed |
| R-7 | criterion | With no paired Mac, the sidebar looks as it did before | ticket | r1 | ✅ Confirmed |
| R-8 | functional | Folding a project also folds its sessions on other Macs, and the count on the folded row includes them | agent (inferred) | r1 | ✅ Confirmed |
| R-9 | functional | The text filter finds a session by its Mac's name, and 'active only' applies to sessions on other Macs | agent (inferred) | r1 | ✅ Confirmed |
| R-10 | functional | A session waiting for you on another Mac is as visible in its project as a local one | agent (inferred) | r1 | ✅ Confirmed |
| R-11 | functional | A session still starting on another Mac shows in its project at once | agent (inferred) | r1 | ✅ Confirmed |
| R-12 | functional | Each workspace window shows remote sessions only for the projects in that workspace | agent (inferred) | r1 | ✅ Confirmed |
| R-13 | functional | R1: matching a remote project to a local one is decided in one place, the matching from DEV-2028 | agent (inferred) | r1 | ✅ Confirmed |
| R-14 | functional | R4: when the other Mac sends no Git remote and the name does not settle it, the project stays under Machines. Allele does not guess | agent (inferred) | r1 | ✅ Confirmed |

### R-1

Source: "A session on a paired Mac shows under the matching local project, with that Mac's name"

- r2 (2026-12-28T01:15:25Z): ~~A session on a paired Mac shows under the matching local project, with that Mac's name~~ → A session on a paired Mac shows under the matching local project, with a short coloured tag for that Mac. The full name shows on hover and under Machines. Reason: Q-1: you chose a tag instead of the full name

### R-2

Source: "A session on this Mac has no label"


### R-3

Source: "When a Mac is unreachable, its sessions stay in place, greyed out, and say so"


### R-4

Source: "Unpairing a Mac removes its sessions from every project"


### R-5

Source: "A remote project with no match here stays reachable under Machines"


### R-6

Source: "Open, interrupt and discard work as before from the new place"


### R-7

Source: "With no paired Mac, the sidebar looks as it did before"

