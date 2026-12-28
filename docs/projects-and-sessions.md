# Projects & Session Lifecycle

How Allele models projects, how a session is materialised, and how the
per-project **startup** (session-start) and **shutdown** (session-end) hooks
run. This is the authoritative reference for the orchestration system; the
README carries only a short summary.

> **TL;DR**
> - A **project** is a source directory; each **session** is an APFS
>   copy-on-write clone of it — its **session folder** — under
>   `~/.allele/sessions/<project>/<session-id>/`.
> - Session orchestration (drawer terminals, startup/shutdown hooks) is
>   configured in **project settings** (`~/.config/allele/settings.json`, edited via the
>   Settings UI). A project-root **`allele.json`** is still supported and
>   **takes precedence** when present.
> - **startup** runs on session creation *and on every cold-resume*, before the
>   terminals open. **shutdown** runs *only when a session is discarded*.
> - Both hooks run off the UI thread; a slow or failing hook never freezes the
>   app and never strands a clone.

---

## Projects

A **project** is a registered source directory that hosts zero or more
sessions (`src/project/mod.rs`). Each session runs in its own APFS
`clonefile(2)` clone of the source — its **session folder** — stored at:

```
~/.allele/sessions/<project-name>/<session-id>/
```

Until DEV-1504 session folders lived in `~/.allele/workspaces/`. That name now
belongs to workspaces (sets of projects), so on the first launch after the
upgrade Allele moves every session folder to `~/.allele/sessions/` and
re-keys what Claude Code stores by folder path — the conversation folder in
`~/.claude/projects/` and the entry in `~/.claude.json` — so `--resume` and
trust carry over (`src/clone/migrate.rs`). A folder something is still running
in is left where it is and moved on a later launch. Anything inside a session
folder that recorded its own absolute path (a Python virtualenv, some build
caches) still names the old path and needs rebuilding.

Each project carries a `ProjectSettings` (`src/settings.rs`), persisted in
`~/.config/allele/settings.json`:

| Field                 | Purpose                                                                   |
|-----------------------|---------------------------------------------------------------------------|
| `default_branch`      | Base branch for new sessions that don't name one. Fetched from the remote first; the session still gets its own `session-<id>` branch. `None` → the top-level `git_base_branch`; if that is unset too, start from whatever the project has checked out. For judging a session's work (DEV-1260) unset means `<remote>/HEAD`, never a guessed `main`/`master` (DEV-1510). |
| `remote`              | Remote for fetch, rebase and sync identity. `None` → the top-level `git_remote`; if that is unset too, the repo's only remote, and a repo with several shows "Choose a remote" and fetches nothing. Never assumes `origin` (DEV-1510). |
| `terminals`           | Drawer terminals spawned for each session (see below).                    |
| `startup`             | Session-start hook command (see below).                                   |
| `shutdown`            | Session-end hook command (see below).                                     |
| `ready`               | Command that says whether this Mac can work on the project (see [Ready check](#ready-check-ready)). |
| `env`                 | Environment variables for every process a session spawns (see below).     |
| `path_prepend`        | Directories pushed onto the front of `PATH` (see below).                  |
| `session_cleanup_paths` | Extra paths, relative to the clone, stripped for this project on top of the global `session_cleanup_paths` (see [Discard](#end-to-end-flow)). |

The middle three (`terminals`, `startup`, `shutdown`) are the **session
orchestration** fields. They moved here from `allele.json` in the June 2026
work — `allele.json` predates this and still works as an override.

### Creating a session — branch selection

The **New Session** modal (`src/new_session_modal.rs`) has a **branch name**
field with a live hint that resolves three ways:

- **Empty** → a branch name is **auto-generated** (LLM-named from the first prompt).
- **Matches an existing local branch** → that branch is **checked out** in the
  clone (hint: `✓ existing branch — will be checked out`).
- **Anything else** → a **new branch** is created.

This lets you resume work on an existing branch in a fresh isolated clone, not
just start from the default branch.

---

## Configuration sources & precedence

Session orchestration is resolved from two sources, in this order
(`src/main.rs`, `src/session_ops.rs` — `ProjectConfig::load(...).or_else(from_settings)`):

1. **`allele.json`** in the **session clone root** — if present and parseable,
   it wins. (Because it's read from the clone, a session can override its own
   config by editing its copy.)
2. **Project settings** (`~/.config/allele/settings.json`) — the fallback, and the
   recommended place to configure orchestration. Edit it in the **Settings →
   project** pane (`src/settings_window.rs`).

A missing or malformed `allele.json` is silently ignored (a parse failure logs
one warning) and the project-settings values are used instead.

### Feature parity between the two sources

| Capability                       | Project settings | `allele.json` |
|----------------------------------|:----------------:|:-------------:|
| `terminals[]` (drawer tabs)      | ✅               | ✅            |
| `startup` hook                   | ✅               | ✅            |
| `shutdown` hook                  | ✅               | ✅            |
| `ready` check                    | ✅               | ✅            |
| `preview.url`                    | ❌               | ✅            |
| `agent` override                 | ❌               | ✅            |

`preview` and `agent` are currently **`allele.json`-only** — `from_settings()`
does not carry them, and the per-project agent override is read directly from
the project-root `allele.json` (`src/main.rs`). If you need a preview URL or a
per-project agent, use `allele.json`.

### `allele.json` example

```json
{
  "terminals": [
    { "label": "Server",   "command": "./bin/dev -p {{unique_port}}" },
    { "label": "Logs",     "command": "tail -f {{folder}}/log/development.log" },
    { "label": "Terminal", "command": "" }
  ],
  "preview": { "url": "http://127.0.0.1:{{unique_port}}" },
  "agent":   "claude",
  "startup":  "bin/setup",
  "shutdown": "docker compose down",
  "ready":    "bin/ready",
  "env":      { "APP_ENV": "local" },
  "path_prepend": ["/opt/homebrew/opt/php@8.3/bin"]
}
```

### Placeholders

Substituted in every terminal `command`, the `startup`/`shutdown` commands,
`preview.url`, and every `env` value and `path_prepend` entry
(`config::substitute`):

- `{{unique_port}}` — a free TCP port (see [Port allocation](#port-allocation)),
  allocated once per session and shared by every occurrence, so the server tab
  and the preview URL always match. Left unsubstituted if no port is free.
- `{{folder}}` — the session's **clone path** (its session folder, not the
  original source). Use it for absolute paths in log/subprocess
  commands.

One exception: the **agent PTY** is created before the port is allocated, so
`{{unique_port}}` in `env` does not resolve there. It resolves normally in
drawer terminals and in `startup`/`shutdown`.

---

## Session environment (`env`, `path_prepend`)

Unlike the orchestration fields, these apply to **every** process a session
spawns — the agent PTY, each drawer terminal, and the `startup`/`shutdown`
commands — and they apply even to sessions created with orchestration disabled,
because a bare session still needs its toolchain resolved.

- `env` — literal key/value pairs. No `${VAR}` expansion; values are used as
  written (after placeholder substitution).
- `path_prepend` — directories pushed onto the **front** of `PATH`, in declared
  order. It is a separate field because a map value can only *replace* `PATH`,
  whereas what a project needs is to take precedence over the machine default.
  Blank entries are dropped and exact duplicates collapse.

Declaring both `env.PATH` and `path_prepend` is safe: the explicit `PATH` becomes
the base that `path_prepend` is prepended onto, so neither is silently discarded.

### Where the rest of the environment comes from (`shell_env`, `env_files`)

Started from the Dock, Finder or Spotlight, an app gets only macOS's minimal
environment. So at launch Allele asks your login shell (`$SHELL -ilc`) for its
environment and hands that to everything it starts. Two app-wide settings in
`~/.config/allele/settings.json` control it (`src/shell_env.rs`):

```jsonc
"shell_env": "login",          // "login" (default) | "path_only" | "off"
"env_files": ["~/.config/example/keys.env"]
```

| `shell_env` | What is taken from the login shell |
|---|---|
| `login` | Every variable it exports. |
| `path_only` | Only `PATH`, as before DEV-1538. |
| `off` | Nothing; the shell is not run. `env_files` still load. |

Each layer overrides the ones above it:

| | Layer | Set in |
|---|---|---|
| 1 | What Allele was started with | macOS, or the terminal you ran it from |
| 2 | Login shell | your shell startup files, per `shell_env` |
| 3 | Env files, in the order listed | `env_files` |
| 4 | Project `env` and `path_prepend` | `allele.json` or project settings |
| 5 | Terminal basics (`TERM`, the locale) and the agent's own variables | Allele |

A project's `env` can override the terminal basics in layer 5, but not the
agent's own variables.

- **Both are read once, at launch.** After changing a startup file, an env file
  or either setting, restart Allele.
- **Started from a terminal**, Allele already has your shell's environment, so
  layer 2 is skipped. If the terminal's `PATH` is still macOS's own, `PATH`
  alone is taken from the login shell. Env files still load.
- **Started by an agent**, from inside a Claude Code session, Allele reads the
  login shell as it does from the Dock.
- **Loading takes at most 3 seconds.** The shell and the env files are read side
  by side. Whatever hangs or fails is left out and logged. No window opens until
  loading ends.
- **An env file holds `NAME=value` lines**, with or without `export`. Quotes,
  backslashes and `#` comments work as in a shell. Nothing is run or expanded.
  Use single quotes for a value with a literal `$NAME` and for one that spans
  lines.
- **Reading stops at a line Allele cannot use**, such as one that needs
  `$OTHER`, `$(command)` or `~/`, or a quote that is never closed. The log gives
  its line number. The variables before it are kept.
- **An env file that is missing**, larger than 1 MB or not a regular file is
  logged and skipped.
- **Values are never logged** or written to settings. Names from the login shell
  are logged only with `ALLELE_LOG=debug`, and names from env files never. Keep secrets in env files, not in
  `settings.json`, which holds only their paths.
- **Never taken from the shell or an env file:** `HOME`, `ALLELE_*`, variables
  about one terminal or shell (`TERM`, `PWD`, `SHLVL`, `GPG_TTY`, …) and those
  that identify a Claude Code session (`CLAUDECODE`, `CLAUDE_CODE_SESSION_ID`,
  …). Allele started from inside a Claude Code session also drops every
  `CLAUDE_CODE_*` variable it inherited, so its agents don't take on that
  session's identity.

Drawer terminals run your startup files again on top of all this, as any
interactive shell does.

### Precedence is per field

`allele.json` and project settings are layered, not chosen between. Each field
is resolved on its own: `env` declared in `allele.json` wins for `env`,
`path_prepend` declared there wins for `path_prepend`, and whatever the file
leaves out falls back to the settings pane. This matches how the `agent`
override behaves — an `allele.json` with no `agent` key falls through to the
global default rather than meaning "no agent".

So an `allele.json` that exists only to pin terminals does not disturb
environment configured in the settings pane. (It did before DEV-488, silently.)

One consequence: an empty declaration cannot *clear* an inherited value, because
empty is how "undeclared" is spelled for a JSON map or list. To drop a variable,
remove it from project settings rather than writing `"env": {}`.

### Pinning a toolchain — and the one caveat

The motivating case is a project that needs a specific language runtime while
another session, running at the same time, needs a different one:

```json
{ "path_prepend": ["/opt/homebrew/opt/php@8.3/bin"] }
```

**The tool must not also sit on a globally-linked path.** Drawer terminals run
your rc files *after* this environment is set (they are interactive shells — see
[Drawer terminals](#drawer-terminals)), so an rc line like
`export PATH="/opt/homebrew/bin:$PATH"` still outranks `path_prepend`. That is
how interactive shells work, not something Allele can override.

For Homebrew-managed runtimes, stop linking them (`brew unlink php@8.4`) and
select purely by `PATH`. Every version stays usable at its versioned `opt` path,
and nothing is left on the global one to win the race.

### Keep the machine-wide default at the END of PATH

Unlinking is necessary but not sufficient. Having unlinked, the obvious next
step is to put a default back on `PATH` from your shell rc so the tool still
resolves in an ordinary terminal — and the obvious way to write that line
re-creates the problem you just solved:

```sh
# WRONG — outranks path_prepend in every session
export PATH="/opt/homebrew/opt/php@8.4/bin:$PATH"

# RIGHT — a fallback, reached only when nothing else picked a version
export PATH="$PATH:/opt/homebrew/opt/php@8.4/bin"
```

Ordering does the work. Anything that puts a version in front — Allele's
`path_prepend`, a direnv `.envrc`, an interactive switch function — wins, and
the rc default is reached only when none of them applied.

The symptom of getting this wrong is easy to misread: the settings pane shows
the right value, `settings.json` contains it, Allele injects it correctly, and
the terminal still reports the machine default. Nothing is broken; the rc file
simply ran last and put itself first.

---

## Drawer terminals

Each `terminals[]` entry becomes a tab in the bottom drawer
(`spawn_terminals_and_preview`, `src/main.rs`):

- `label` — the tab's display name.
- `command` — piped into the tab's **interactive login shell** (`$SHELL`) as its
  first input, so it runs as if you typed it. Aliases, rc files, and job control
  (Ctrl+C / `bg` / `fg`) all work. When the command exits or you interrupt it,
  the shell stays so you can re-run or do anything else. An empty string leaves
  the shell at a bare prompt.

The drawer opens automatically when a session declares terminals. Switch tabs
with **Cmd+[ / Cmd+]**.

---

## Session-start hook (`startup`)

A one-shot command that runs **before** any drawer terminal or preview is
spawned (`src/main.rs`, `apply_project_config`).

- **When it runs:** on session **creation** *and on every cold-resume*
  (re-materialisation after an app restart). Make it **idempotent**.
- **Where:** via `sh -c` with the **session clone** as the working directory.
- **Threading:** runs on a background executor — never on the UI thread. Its
  stdout is streamed line-by-line to the session's **sidebar status** (e.g. a
  live "Installing dependencies…" indicator) while it runs.
- **Ordering:** terminals and preview wait for it to exit. Use it for
  `bin/setup`, dependency installs, booting a background daemon, or writing a
  Traefik route file the preview URL depends on.
- **Failure policy:** a non-zero exit logs a warning and the session **continues**
  to materialise. A failing hook never blocks the session.

---

## Session-end hook (`shutdown`)

A one-shot command that runs when a session is **discarded**
(`src/session_ops.rs`, the discard/archive pipeline).

- **When it runs:** **only on discard** — *not* on plain close or suspend, which
  keep the clone for later resume.
- **Ordering:** runs **before** the clone is archived and trashed, so
  `{{folder}}` still exists and the working directory is valid.
- **Threading:** the command string is *resolved* on the UI thread (a cheap
  config load + substitution), but the command itself is **executed off the UI
  thread** inside the background archive pipeline. This is deliberate — a slow
  teardown (`docker compose down`, dev-server shutdown, proxy-route cleanup)
  must not give the user a spinning beachball.
- **Failure policy:** a non-zero exit (or a spawn failure) logs a warning and
  teardown **continues**, so a broken hook can't strand a clone on disk.

Use it to tear down whatever `startup` brought up: stop containers, remove the
session's Traefik route file, free external resources.

---

## Ready check (`ready`)

Having the repository doesn't mean that a Mac can work on it: an `.env` file, a
database or a tool can be missing. `ready` is an optional command that finds out
(DEV-2031). Allele only runs it and shows its answer. It knows nothing about what
the project needs.

```sh
#!/bin/sh
# bin/ready
test -e .env || { echo "no .env file"; exit 1; }
pg_isready -q || { echo "the database is not running"; exit 1; }
```

- **Answer:** exit code 0 means ready. Otherwise the last line it prints, on either
  output, is the reason.
- **Where:** via `sh -c` in the project's **source folder**, not in a session, with the
  project's `env` and `path_prepend`. `{{folder}}` is that folder. There is no
  `{{unique_port}}`.
- **When:** after a project is added from another Mac, and when you ask: "Check if Ready"
  in the project's menu, "Check Now" in its settings, or New Session for a paired Mac.
- **Limit:** after 60 seconds it is stopped with everything it started, and the project
  counts as not ready. So does a check that can't be started, and an `allele.json` that
  can't be read.
- **Source:** a `ready` in `allele.json` wins; without one the project settings apply,
  also when the file sets other things. In `allele.json` the command is relative to the
  repository. In the project settings it is resolved as below.
- **Paired Macs** see ready or not, the reason and the time. The output stays on the Mac
  that ran it, in `~/.allele/ready/<project id>.log`, because it can hold secrets. Don't
  print a secret on the last line.

A project that isn't ready can still be used: you decide.

---

## Script-path resolution

For both `startup` and `shutdown`, the command's first token is resolved
(`config::resolve_script_command`):

- Absolute (`/…`) or home (`~/…`) paths are used as-is.
- A relative path that looks like a script (contains `/` or ends in `.sh`) is
  resolved against the project's script directory:

  ```
  ~/.allele/projects/<project-name>/scripts/
  ```

- A bare command word (e.g. `docker`) is left untouched and resolved on `$PATH`.

This lets you keep per-project setup/teardown scripts outside the repo (so they
don't pollute the source) while still referencing them by short relative name.

---

## Port allocation

Allele hands each session one free local TCP port in **`40000..=49999`**
(`config::allocate_port`), shared by every `{{unique_port}}` in its config.

Allocation **skips ports already claimed** by other sessions. Two sources are
unioned (`src/main.rs`, `base_infra::registered_ports`):

1. **Durable Traefik route files** in `~/.allele/base-infra/traefik/dynamic/` —
   parsed for `host.docker.internal:<port>` backends. A **suspended** session
   keeps its route file (suspend doesn't run the session-end teardown) even
   though its dev server is no longer listening, so this is the durable record
   of ownership.
2. **In-memory ports** held by other live sessions in the current run.

A session **excludes its own** route file from the reserved set, so on resume it
reclaims the same port instead of reserving it against itself. If no port in
range is free, `{{unique_port}}` is left unsubstituted and a warning is logged.

> A plain TCP-bind probe alone would see a suspended session's port as free and
> hand it out again, colliding two sessions on one port. The route-file scan is
> what prevents that.

---

## Base infrastructure (Traefik reverse proxy)

Opt-in, toggled in **Settings** (`src/base_infra/mod.rs`). When enabled, Allele
manages **exactly one container and one network** to make multi-session HTTPS
routing work — and nothing more. It is **not** a general Docker orchestrator.

What Allele owns:

- The **`allele`** Docker network (external, shared).
- One **`allele-traefik`** container (Traefik v3.4), with:
  - a **file provider** watching `~/.allele/base-infra/traefik/dynamic/`, and
  - a **docker provider** for containers that self-register via labels.
- TLS certs in `~/.allele/base-infra/certs/`.

Scaffold (written once on first enable, **never overwritten** so your edits
survive):

```
~/.allele/base-infra/
├── docker-compose.yml          # the managed Traefik service (editable)
├── certs/                      # drop wildcard *.pem certs here
└── traefik/
    └── dynamic/
        ├── _middlewares.yml    # shared https-redirect + default-headers
        └── <session>.yml       # per-session route files (written by your startup hook)
```

**The contract:** Allele guarantees the network exists, Traefik is running, and
the dynamic dir is watched. **Your project's `startup` hook writes the
per-session route file** (pointing Traefik at `host.docker.internal:<port>`),
and your `shutdown` hook removes it. Allele does not manage databases, Redis,
Mailpit, or any project service — bring those up on the shared `allele` network
yourself (you can add them to the managed compose file, which Allele only ever
`docker compose up -d`s).

Everything degrades gracefully when Docker is unavailable; enabling the toggle
without Docker running surfaces a clear error rather than failing the app.

---

## Versioning & sharing your config

The directories Allele reads orchestration from are **plain directories you
own**, not opaque managed state:

- `~/.allele/projects/<name>/scripts/` — your `startup` / `shutdown` scripts.
- `~/.allele/base-infra/` — the Traefik compose, dynamic config, and certs.

**Both may be symlinks.** Allele only ever *creates them if missing* and writes
individual scaffold files *if they don't already exist* (`base_infra::ensure_scaffold`,
`config::resolve_script_command`); it never overwrites or replaces a directory
you put there. So you can point either at a directory inside a git repo you
control and Allele reads straight through the link — with no Allele changes and
no risk of your edits being clobbered.

The **recommended convention** for keeping this config under version control —
and for parity across machines — is a personal **config repo** symlinked into
`~/.allele`:

```
~/.allele/config/                    # a git repo you own
├── base-infra/…                     #   ← ~/.allele/base-infra          symlinks here
└── projects/<name>/scripts/…        #   ← ~/.allele/projects/<name>     symlinks here

ln -s ~/.allele/config/base-infra       ~/.allele/base-infra
ln -s ~/.allele/config/projects/<name>  ~/.allele/projects/<name>
```

Commit it, push it, and on another machine clone it and re-create the symlinks —
your session orchestration comes with you.

Two things stay **out of the repo**:

- **Secrets** — TLS private keys, CA material, anything sensitive. Keep them
  `.gitignore`d and regenerate them per-machine with a small setup script that
  runs your cert tooling and creates the `allele` network. No private key should
  travel through git.
- **The project-settings fragment** — `terminals`, `startup`, and `shutdown`
  live in `~/.config/allele/settings.json` alongside every other project, so
  they can't be symlinked as a unit. Version a copy of just your project's entry
  and *merge* it on the target machine — or use a project-root `allele.json`,
  which is a single self-contained file the repo carries directly.

> `allele.json` is the lightest thing to version: one file in your source tree,
> no symlink, travels with the repo it configures. Use it for project-specific
> orchestration; use the symlinked `~/.allele/config` repo when you want to share
> machine-wide setup (base-infra plus several projects' scripts) as a unit.

Allele ships no opinion beyond this — there is no built-in config-repo command.
Structure the repo however suits you; the only guarantee Allele makes is that it
reads these directories through symlinks and won't overwrite them.

---

## End-to-end flow

**Create / resume:**

1. Resolve config: `allele.json` (clone root) → else project settings.
2. Allocate a `{{unique_port}}`, skipping ports other sessions own.
3. Run `startup` (off-thread, streaming status to the sidebar); wait for exit.
4. Spawn the drawer terminals (commands piped into interactive shells).
5. Open the preview URL (if `allele.json` declared one).

**Discard:**

1. Resolve the `shutdown` command on the UI thread.
2. Drop the session (kills the PTY process group).
3. Off-thread: run `shutdown` in the clone → archive the session branch into
   canonical (`refs/allele/archive/<id>`) → trash the clone.
4. Off-thread: strip the trash copy. Restore reads the archive ref and
   re-clones canonical, never the trash copy, so the copy only needs what git
   cannot restore. If the archive was complete (both the auto-commit and the
   fetch succeeded) **and** the trash copy is a clean worktree whose `HEAD` is
   the archived commit, the copy is stripped to **git-ignored files only**.
   Removed: tracked files, untracked non-ignored files, the global plus the
   project's `session_cleanup_paths` (e.g. `["build"]`), every `node_modules`
   and a top-level `vendor`. Kept: `.env`-style local state, `.git` (stashes
   and other local branches live only there), submodule directories, and files
   flagged `assume-unchanged` / `skip-worktree`. Otherwise the copy is kept
   whole apart from the cleanup paths.

5. Off-thread, if the archive was complete: clean up what the session leaves
   outside its workspace (DEV-1903). Deleted now: the cargo build folder that
   only this workspace used, and the build folders of app copies in the
   session's Claude Code scratch folder. Cargo is asked where they are, for the
   workspace before it moves. A build folder is kept when the project's own
   checkout uses it too, when it has no `CACHEDIR.TAG` from cargo, or when it is
   in use. The rest of the scratch folder goes with the archive. Turn all of
   this off with `discard_cleans_up` (Settings → Sessions).

**Once a day** a clean-up looks for build folders that stayed behind
(DEV-1903): of sessions discarded before Allele did the above, and of app
copies an agent deleted from its scratch folder. It looks only where cargo
keeps one folder for each workspace (`{workspace-path-hash}`), plus the places
in `build_folder_places`. A folder goes when what was built in it names a
workspace in `~/.allele/sessions` or in Claude Code's scratch folders, that
workspace is gone, and nothing in it changed for a day. It stays when it names
nobody, when the place can't be reached (a drive that isn't connected), and for
every reason that keeps one on discard. `~/.allele/clean-up.json` lists what
the last clean-up removed and how much space that gave back.

**Delete archive / Delete all archives** delete the archive ref, then remove
that session's `~/.allele/trash/<project>-<id8>-*` entry off the UI thread.
An entry that cannot be removed is logged and left for the retention sweep; an
archive whose ref could not be deleted keeps its trash entry.

**Archive retention (DEV-1472).** At launch and then hourly, each archive older
than `archive_retention_days` (default 14, also in Settings → Sessions) is
deleted as a whole: its `refs/allele/archive/<id>` ref, its Archives row and its
trash entry. Trash entries no archive owns are deleted at the same age, dated by
the unix timestamp in their name. The git and file work runs off the UI thread;
the rows are removed on it, through `AppState`. An archive whose ref cannot be
deleted keeps its row and trash entry and is retried next sweep.

(Plain **close** / **suspend** keep the clone and do **not** run `shutdown`.)
