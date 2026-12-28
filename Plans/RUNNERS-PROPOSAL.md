# Allele Runners — One List of Work Across Your Macs

**Status:** Proposal (2026-12-28). Step 1, one list, is built and released in 0.29.0
(DEV-2028, DEV-2029). Part 2 describes the code before it.
**Problem:** Allele can start a session on another paired Mac, but you have to
choose the Mac, the project has to be there already, and the result shows in a
separate part of the sidebar. A second Mac adds capacity only when someone
remembers to use it.
**Scope (proposed):** Projects and sessions form **one list**, whichever Mac runs
them. Allele can **choose the Mac** for a new session, and can **set up the
project** there first. A session stays on the Mac where it started.
**Builds on:** `Plans/MULTI-MACHINE-PROPOSAL.md`. Its ownership model, transport,
pairing and permissions stay as they are.
**Tracked in:** the Linear project
[Runners](https://linear.app/deverge/project/runners-16942f1f9230).

---

## Part 1 — The model

A **runner** is a paired Mac that takes new sessions. The Mac you are using is
always one. ("Runtime" would be the other candidate, but the code already uses
that word for the async runtime.)

```mermaid
flowchart LR
  P[You, New Session] --> A{Choose a runner}
  D[An agent or dispatcher] --> A
  A --> L[This Mac]
  A --> M[Paired Mac]
  A --> N[Paired Mac]
  L --> S[One list of projects and sessions]
  M --> S
  N --> S
```

Four rules follow from the multi-machine model:

- **The choice is made once, at the start.** A session is a live process in a
  local APFS clone, so it can't move while it runs. Session Sync remains the way
  to resume one elsewhere.
- **The host stays in charge.** It checks its own limits and settings on every
  request, whatever the asking Mac decided.
- **Each Mac keeps its own setup.** Scratch folders, build folders, tools and
  sign-ins belong to the Mac. No setting or credential is copied.
- **Any Mac can ask.** There is no server. If a runner is unreachable, the others
  carry on.

## Part 2 — What exists, and what is missing

Read at `9923237` (0.25.0).

| Need | Today | Where |
|---|---|---|
| Pairing, permissions, reconnecting | Built | `src/remote/` |
| Live status of sessions on other Macs | Built | `src/remote/follow.rs` |
| Open a remote session and type into it | Built | `src/remote_tab/` |
| Start a session on a Mac you choose | Built, for a person | `src/new_session_modal.rs` |
| Limits on dispatched sessions, per Mac | Built | `src/dispatch/admission.rs` |
| Recognise one repository on two Macs | Built for Session Sync only | `src/sync/identity.rs` |
| Let an agent name a Mac, or ask for `auto` | Designed, not built | DEV-1778 |
| One list of projects | Missing | DEV-2028, DEV-2029 |
| Set up a project on another Mac | Missing | DEV-2030, DEV-2031 |
| Auto in New Session, and rules | Missing | DEV-2032, DEV-2033 |

## Part 3 — Design

### 3.1 One list

Each Mac already lists its projects for its peers, but only with a local id, a
name and a path. Adding the canonical Git remote lets both sides use the matching
that Session Sync has: remote first, then name, and never a name whose remotes
differ (DEV-2028).

The sidebar then puts a remote session under the matching local project, with a
label for its Mac (DEV-2029):

```text
PROJECTS
  allele
    fix the sidebar
    review 412          Laptop
MACHINES
  Laptop    connected
  Desk      unreachable, seen 13:04
```

The Machines section stays for connections, and for projects that this Mac does
not have.

### 3.2 Copy-on-write on another Mac

`clonefile(2)` works within one APFS volume. It can't reach another Mac, and it
doesn't need to: each runner has its own source copy of the project, and sessions
there are cloned from that copy.

A runner without the project gets it once, with an ordinary `git clone` that uses
its own Git credentials (DEV-2030). The runner's owner has to allow this with a
switch that is off by default, because a repository's `allele.json` can run
commands when a session starts.

**Two things don't come with a clone:**

| Missing | What we do |
|---|---|
| Commits that were not pushed | Nothing. The runner works from what is on the remote, and the interface says so |
| `.env` files, databases, local services | A project can have a `ready` command. Each runner reports "ready" or the reason it is not (DEV-2031) |

### 3.3 Choosing the runner

DEV-1778 holds the rules for `auto`. This proposal uses them for people too, so
that there is one implementation (DEV-2032):

1. **Leave out** any Mac that can't take the work: unreachable, not accepting it,
   without the project, at its limit, or short of memory or disk. This proposal
   adds "not ready".
2. **Apply the rules**, if there are any: *prefer* a Mac, or *only* that Mac, by
   project or kind of work (DEV-2033).
3. **Take the least busy** of the rest, by load per core. This Mac wins a tie.

**This Mac stays the default.** Auto is a choice you make, or a setting you
change. If the chosen Mac fails to start the session, you get the reason. Nothing
starts elsewhere without you knowing, because a lost reply could otherwise lead
to two sessions doing the same work.

One detail to change in DEV-1778: it matches projects by name. Once DEV-2028 is
in, it should match by Git remote as described above.

### 3.4 One dispatcher

A dispatcher needs no scheduler of its own. It asks for `auto`, says what kind of
work it has, and records where each session went (DEV-2034). One dispatcher on
one Mac can then use every runner.

If a runner goes to sleep, its work stays assigned to it. Starting it again
elsewhere risks two reviews of the same change.

### 3.5 Usage and accounts

Each Mac is signed in to Claude by itself, and Allele never handles the
credentials. It doesn't matter to Allele whether that is a subscription or an API
key.

- **Totals first.** Usage tools read the transcripts of one Mac. Without a
  combined total, moving work looks like saving tokens (DEV-2035).
- **Choosing by remaining allowance is a spike, not a plan** (DEV-2036). It has to
  show that Allele can read the allowance, and that Anthropic's terms allow
  spreading work this way.

## Part 4 — Phasing

| Step | Delivers | Tickets | Needs |
|---|---|---|---|
| **1 — One list** | A project appears once, with every Mac's sessions | DEV-2028 → DEV-2029 | Nothing |
| **2 — Project setup** | Add a project to another Mac, and see if it is ready | DEV-2030, DEV-2031 | DEV-2028 |
| **3 — Auto** | Allele chooses the Mac, and rules steer it | DEV-2032, DEV-2033 | DEV-1778, DEV-1194 |
| **4 — One dispatcher** | Dispatched work uses every runner | DEV-2034 | DEV-1778 |
| **5 — Usage** | Combined totals, then the allowance spike | DEV-2035, DEV-2036 | Nothing for the totals |

Steps 1 and 2 are useful without the rest: they make choosing a Mac by hand quick
and safe.

## Part 5 — Out of scope (deliberately)

- **Moving a running session**, or restarting it elsewhere when its Mac goes away.
- **Copying secrets, settings or unpushed work** between Macs.
- **Allele without its window.** The full app runs on every runner for now. A
  background-only version means separating session handling from the window code,
  which is worth doing only if the app gets in the way.
- **Linux hosts.** DEV-1258 records why.
- **Sharing agent tools and their records between Macs.** That is separate work.

## Part 6 — Open questions and risks

| Question or risk | How we find out | Where |
|---|---|---|
| Does a paired Mac act as you, or as an agent? Auto for people needs an answer | Decision | DEV-1194 |
| May work be spread over several subscriptions? | Read the terms, or ask Anthropic | DEV-2036 |
| Load per core may say little about a Mac full of waiting sessions | Compare its choices with ours for a week, before Auto becomes anyone's default | DEV-1778 |
| A runner's source copy can fall behind its remote | Existing setting: pull before a new session. Check that it covers remote creates | DEV-2030 |
| A cloned repository runs its own commands on the runner | Off by default, and the runner's owner turns it on | DEV-2030 |
| Two Macs create sessions on each other without end | Each host's own limit still applies, as decided in DEV-1187 | DEV-1778 |
