# Changelog

All notable changes to Allele are documented here. This file holds **curated
highlights**; the full per-PR detail for each release lives in the
auto-generated notes on the [GitHub Releases page](https://github.com/devergehq/allele/releases).

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and Allele aims to follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
While the project is pre-1.0, the `0.MINOR.PATCH` line is used: `MINOR` bumps carry
features and possibly breaking changes, `PATCH` bumps are fixes only.

## [Unreleased]

Changes on `master` awaiting the next tagged release.

## [0.35.0] - 2027-01-02

### Changed
- **A session's message to another session is queued while that one works** (DEV-2335), on
  this Mac and on a paired one, as your own messages are. It used to be refused until the turn
  ended. A permission prompt, a menu or your unsent text there still refuses it. To queue on
  another Mac, that Mac needs this version.

### Fixed
- **Sessions get a real name when you paste the first message** (DEV-1783). They were called
  things like "Pasted Content Bd34 Quick". Questions and dictated notes now get a name too, not
  only coding tasks.

## [0.34.0] - 2027-01-01

### Added
- **Open files from a session on another Mac** (DEV-2198). Click a file in its conversation and
  it comes over, wherever it is on that Mac. Markdown and other text show in the tab, pictures
  open in your image app, and anything else is shown in Finder. It needs control of that Mac,
  files go up to 32 MB, and both Macs need this version.

## [0.33.1] - 2027-01-01

### Fixed
- **Long prompts reach a session on another Mac** (DEV-2263). The message box refused anything
  over 4,000 characters, a limit meant for agents. It is gone for both: a prompt is now only
  refused above 200,000 characters, which is what one message between two Macs can carry. The
  Mac that runs the session needs this version.
- **A session that already waits for permission shows its card when you open it** (DEV-2258).
  The card only came if the session was on screen when Claude asked.
- **The permission card goes away when you answer it** (DEV-2255). After Allow or Reject in the
  Session tab, Claude got the answer but the card stayed there with its buttons, so it looked as
  if nothing had happened.
- **The permission card shows the real risk of a command** (DEV-2257). For Claude sessions the
  badge never saw the command, so `rm -rf` was marked medium instead of high.

## [0.33.0] - 2027-01-01

### Added
- **Suspend and resume a session on another Mac** (DEV-2205). Its row has a Suspend button
  next to Discard, and opening a suspended one starts it again on that Mac. It works for
  every session there, also one started by hand. Agents can't do either. Both Macs need this
  version. Not yet tried between two real Macs.

## [0.32.0] - 2026-12-31

### Added
- **A session can hand its work over** (DEV-2171), with the new agent tool
  `allele_sessions_hand_over`. The new session starts at the top level, as if you had started
  it, so a chain of handovers no longer stops at `dispatch.max_depth`. A session can do this
  once, and starts no more sessions afterwards. Both sessions stay on this Mac, and the old one
  stays open until you close it. A session that takes over from an agent's helper still counts
  towards `dispatch.max_sessions`.

### Fixed
- **A session you interrupt before Claude has answered anything no longer stays "working"**
  (DEV-1851). Claude Code then puts your prompt back in its input box and tells nobody, so the
  light kept pulsing, here and on a paired Mac, and the Mac stayed awake. It now stops within
  about a second, whether you press Escape or use Interrupt. The prompt that came back still
  counts as unsent text, so no agent types over it.
- **Allele no longer adds its own text to a draft of yours** (DEV-1851). Your answer to an
  agent's question, and Away's command, were typed as soon as a session was idle, also behind
  unsent text, and sent together with it. They now wait until Claude's input box is empty, and Allele says so.

## [0.31.0] - 2026-12-31

### Added
- **The Session tab shows the plan Claude wants you to read** (DEV-2191). Claude Code opens
  a plan in a pane of its terminal, which the Session tab doesn't have, so all you saw was a
  short reply about it. The side panel now has a Plan tab while a session has a plan. Click a
  line to comment on it, then send your comments together, or start the plan. After Claude
  changes it, the changed lines are marked. A plan that waits for you is also under "Needs
  you" and above the message box. It works for a session on another Mac too, once both Macs
  have this version. Claude Code doesn't document where it keeps the plan: if that changes,
  the Plan tab stops appearing.
- **A switch for the agents of a paired Mac** (DEV-1778), under Settings → Machines, for each
  Mac that has control. Off, its agents can't start, stop or write to sessions here. You
  still can, from that Mac.
- **Agents can work with sessions on your paired Macs** (DEV-2193). They see them in their
  list, each with its Mac, and can check, prompt, interrupt and discard them. The other Mac
  must give this one control and let its agents in. A prompt from there says which Mac it
  came from.
- **An agent can name the Mac for a new session** (DEV-2199). `allele_sessions_create` takes
  `machine`, and the new `allele_machines_list` shows each Mac: whether it would take the
  project, and how busy it is. The project is found there by its repository. The answer names
  the Mac and warns about commits and files that aren't pushed, because the new session
  doesn't have them. If that Mac can't take it, nothing starts, there or elsewhere.
- **Or Allele chooses the Mac** (DEV-2200). With `auto` as the `machine`, a session starts on
  the Mac with the least busy processor that has the project. A Mac with less than 50 GB of
  disk free is used only if no other can take it, and never below 10 GB. If the project has a
  ready check, it must pass there. The answer says why that Mac was chosen, and so does the
  tooltip of a session on a paired Mac.

### Changed
- **A session on another Mac has a Discard button on its row** (DEV-2204), as one on this Mac
  has. It asks under the row, and says that the session folder goes. It said "workspace",
  which now means the thing that holds your projects.
- **What you do on a paired Mac from here counts as you, not as an agent** (DEV-1194). A
  session you start there is an ordinary one: no "dispatched by an agent", no text added to
  your prompt, and it doesn't count towards the limit for agents. Without a prompt it simply
  opens. Interrupt and Discard work on every session there, also on one started by hand. It
  doesn't take the keyboard from whoever is at that Mac. Both Macs need this version.
- **The alert about a flood of permission checks says what to do** (DEV-2076): if it lasts
  more than ten minutes, save your work and restart the Mac.

### Fixed
- **The lines that stand for folded work can be selected and copied** (DEV-2197), such as
  "12 reads, 3 searches" and "Worked 12m · 3 calls". A drag over them no longer opens them.
- **Clicking away closes the right-click menu of a session on another Mac** (DEV-2203), as it
  does for a session on this one. The file menu in the Reader tab closes the same way.
- **A file path with spaces in it can be clicked in the Session tab** (DEV-2196), when it
  stands in quotes, or starts with `/` or `~/` and is set as code. In plain words nothing
  says where such a path ends.
- **A paired Mac that restarts quickly is reached again by itself** (DEV-2206). It could
  stay "not connected" on this Mac although it was connected, until you restarted Allele
  here. It now comes back within about half a minute.
- **Quitting Allele no longer empties its list on a paired Mac** (DEV-2193). The other Mac
  keeps showing the last known sessions, marked as unreachable, also while Allele starts
  again. The Mac that quits needs this version.
- **An interrupted session no longer shows as running on a paired Mac** (DEV-2193). It did
  until something else happened in its workspace. The Mac it runs on needs this version.
- **A first prompt that starts with a dash reaches Claude** (DEV-1194), such as a list. It
  could be read as an option of the command.
- **Two sessions that start at the same moment no longer spoil each other** (DEV-2211). One
  could lose the note that Claude may trust its folder, and end at once. Allele now also
  waits its turn with Claude Code when it changes `~/.claude.json`, so neither wipes what the
  other has just saved there.
- **An agent hears at once when the session it started has ended** (DEV-2211). It waited two
  minutes and was told that the session was alive.
- **A session that has ended on a paired Mac says so** (DEV-2211), with a link to its screen.
  One that ended before its first answer was an empty page.

## [0.30.0] - 2026-12-30

### Added
- **Add a project to another Mac** (DEV-2030). Right-click a project and choose "Add to
  another Mac…", or pick a Mac in New Session that doesn't have the project yet: it clones
  the repository, and then the session starts. The other Mac signs in to the repository by
  itself, over SSH or HTTPS, and the sidebar shows how far the clone is. It is off until you
  turn on control and "Add projects" for this Mac under Settings → Machines, on the Mac that
  gets the project. The folder for these projects, `~/Projects` unless you change it, is a
  setting there too. That Mac needs this version and an open workspace. Work you haven't
  pushed, `.env` files and databases don't come along.
- **A project can say whether a Mac is ready for it** (DEV-2031). Set a "Ready check"
  command in the project's settings, or `ready` in its `allele.json`. Exit code 0 means
  ready; otherwise the last line it prints is the reason, such as "no .env file". A check
  that takes longer than a minute is stopped and counts as not ready. It runs after a
  project is added from another Mac, and when you ask: from the project's menu, its
  settings, or New Session for a paired Mac. Both Macs show the reason. You can still start
  a session there. The command's full output stays on the Mac that ran it.
- **Build folders left behind are removed once a day** (DEV-1903). This is on unless you
  turned off "Clean up after discarded sessions", and it first looks ten minutes after
  Allele starts. It takes only cargo build folders in the one-folder-per-workspace layout
  whose session or scratch copy is gone, and that did not change for a day. Settings →
  Sessions shows how many went last and how much space that gave back, and
  `~/.allele/clean-up.json` names them. Further places to look in can be added in Settings.
- **Allele says when macOS itself stands still** (DEV-2077): a macOS question has waited a
  minute for your answer, most of your working sessions (four or more) report nothing for
  five minutes, or a flood of permission checks follows. A banner and a notification say
  which. Meanwhile Allele starts nothing by itself, from the moment a question is open:
  sessions that reopen or carry on after a restart or an update wait until it is over, and a
  session that wants to start another is told to try again after two and a half minutes.
  *Start them anyway* on the banner lets them go. You can always start one yourself, and
  Allele ends no program.

### Changed
- New Session no longer picks an unrelated project when the chosen Mac doesn't have this one
  (DEV-2030).

### Fixed
- **Deleting a deeply nested folder no longer crashes Allele** (DEV-2168). Deleting an
  archive whose scratch folder held a few hundred folders inside each other ended the whole
  app. Copying such a folder for a new session, or discarding a session that held one,
  could do the same, and is fixed too. Cleaning up a discarded session also no longer goes
  through a folder that is replaced by a link while it runs, which could delete
  `node_modules` folders outside the session.
- **A paired Mac notices at once what it may do** (DEV-2030). Turning on control for a Mac
  that was already connected had no effect there until it connected again: "Add to another
  Mac…" and New Session kept saying "view only".
- **A working session no longer uses most of a CPU core** (DEV-2081). The pulsing status
  dots and the turning marks redrew the whole window on every display frame. They now move
  in steps, eight times a second, and not at all while the window is covered or hidden. In
  one measurement with a working session, Allele went from 61% of a core to about 6%.

## [0.29.0] - 2026-12-28

### Added
- **One list of projects across paired Macs** (DEV-2029). A session on another Mac now shows
  in the matching project, among this Mac's own, with a short coloured tag for its Mac.
  Search, folding, groups, "active only" and dragging work on every row. When a Mac can't be
  reached, its sessions stay in place in grey. Sessions from projects that aren't in the window
  are a count on the Mac's row under Machines; click it to list them.
- **Each paired Mac has a tag** (DEV-2029): one or two letters and a colour. Pairing suggests
  one, and Settings → Machines changes it. It is kept on this Mac only.
- **Discarding a session cleans up after it** (DEV-1903). Its cargo build folder goes too
  when cargo keeps it outside the session's folder, and so do the build folders of app
  copies in its Claude Code scratch folder. The rest of the scratch folder goes when the
  archive expires or you delete it. What another checkout or a running program uses
  stays. Turn it off under Settings → Sessions, "Clean up after discarded sessions".

## [0.28.0] - 2026-12-28

### Added
- **A Time view in the Session tab's side panel** (DEV-1919). It lists what is worth going
  back to, newest first and with the time: your messages, the questions Claude asked and
  your answers, commits, pull requests, test runs, and notices from the Floor that led to
  something. Click one to go to it in the conversation. It works for a session on another
  Mac too. The panel still opens on Now.
- **"Made so far" lists what it counts** (DEV-2063). A click on "Earlier pull requests"
  lists them with title and state, and each opens on GitHub. "Rulebook" says how many
  rules the session followed and how many got in its way, and lists them with what the
  session wrote. It leads to the Rulebook's page, no longer to raw data.

### Changed
- **"Needs you" shows what the agent says it needs** (DEV-2050), instead of a guess, when
  the session runs a Locus that reports it. Each question has its number and its own
  answer buttons, and is in the conversation only where it was asked. A reply to another
  agent that tells you nothing new is one line.
- **What other agents say is one line** (DEV-2049): who sent it and how it begins. A click
  opens it. The side panel has an Agents tab with each talk, both ways, newest first.
- **Finished work is one line** (DEV-2048): "Worked 12m · 14 calls · 3 notes · 4 files
  changed · 1 failed" stands between your message and the reply. A click opens it.
  Work that is going on stays open, and so does what you are reading. Files that shell
  commands change are counted too.

### Fixed
- **A sentence about "Needs you" is no longer listed in it** (DEV-2091), as if Claude asked
  you something.
- **Many alerts at once play one sound** (DEV-2065). Allele started a sound player for every
  alert, and enough of them can overload macOS's sound service and take the sound away from
  the whole Mac. An alert that arrives while a sound still plays is now silent. Its
  notification still appears.

## [0.27.0] - 2026-12-28

### Added
- **"Needs you" lists everything Claude asked you** (DEV-2047), not only a question at the
  very end of its last reply. It stays while other agents write, until you answer or
  dismiss it, and comes back when Claude says it is still open. A click goes to the
  reply. An answer Claude offers, such as "yes to both", goes in the message box.
- **Your own messages are easy to find** (DEV-2046). The one whose answer you are reading
  stays in a line at the top, and a click goes back to it. Each has a blue mark in the
  scroll bar and shows when you sent it. ⌥↑ and ⌥↓ go to the one before and after.

### Changed
- **Above the conversation: "Your messages", "Replies" and "Failed"** (DEV-2046), in place
  of phases, decisions, outcomes, errors and files. A click goes to the one before.
- **A reply from Claude looks different from a note on the way** (DEV-2045). Each reply has
  "Claude" above it, also when notes came first. What it says between two tool calls is
  quieter and has no name.
- **The conversation shows less that tells you nothing** (DEV-2044). A message that waits
  for Claude has a line only until it is delivered, and only when it is yours. The line
  "Classification: …" is not shown. Blue now means you, so tool names are no longer blue.

### Fixed
- **"Errors" above the conversation counts the calls that failed** (DEV-2044), and a click
  goes to them. It used to count only lines Allele could not read.
- **"You" is no longer above a prompt that Allele or another session wrote** (DEV-2044): a
  dispatched session's brief, and what an interrupted session is told after a restart.

## [0.26.0] - 2026-12-28

### Added
- **Paired Macs can tell that they have the same project** (DEV-2028). Each Mac now says
  which Git repository a project is, without any user name, password or token. When you
  start a session on another Mac, New Session preselects the same repository there, even
  if the project has another name. Both Macs need this version; with an older one,
  projects are matched by name as before.
- **The conversation's scroll bar can be dragged and clicked** (DEV-2017), and "Latest"
  takes you back to the end after scrolling up.
- **Pictures and files can go with a message to a session on another Mac** (DEV-2018).
  Attach, paste or drop them as you do for a session here, up to 32 MB each. They are
  copied to that Mac for the session to read. Needs this version on both Macs.

### Changed
- **Session Sync no longer picks one of two projects that share a name** (DEV-2028) when no
  Git remote tells them apart. It asks you to rename one.
- **A message can be sent to a session on another Mac while it works** (DEV-2016). Claude
  Code queues it, as it does what you type in its own terminal. Needs this version on both
  Macs. Messages from other agents still wait for the turn to end.

### Fixed
- **The side panel of a session on another Mac no longer shows its text one letter to a
  line** (DEV-2013).
- **Opening a long session on another Mac no longer scrolls through all of it**
  (DEV-2014). Its end shows at once, and the rest fills in above it. With an older version
  on the other Mac, it says that it is loading and shows the end when all of it is here.
- **Long text in the message box wraps** (DEV-2015). The box grows to eight rows, then
  scrolls with the caret, and Up and Down move by the rows on screen. "Show" puts a long
  paste in the box in full.

## [0.25.0] - 2026-12-28

### Added
- **A session on another Mac shows the same side panel as a local one** (DEV-1920):
  what needs you, its purpose, what it does now, what it has made and its Floor notices.
  With control permission you can answer its questions from here. Both Macs need this
  version for the panel; with an older one you still get the conversation.

### Fixed
- **Prompts typed by another agent or program are labelled as such in a session on
  another Mac** (DEV-1920). They showed as if you wrote them.
- **When the connection to another Mac drops, its conversation says how old it is**
  (DEV-1920).
- **Claude's question menu no longer shows an Allow and Reject card in the Session tab**
  (DEV-1991). Allow would have picked the menu's first option. The question is in "Needs
  you", as before.

## [0.24.0] - 2026-12-28

### Added
- **"Needs you" shows Claude's own questions** (DEV-1983): its question menu, a plan to
  approve, and a question at the end of a reply, which stays until you reply. A single
  question can be answered with one click.

### Fixed
- **The Floor count in the Session tab no longer counts repeated questions** (DEV-1984).
  A reply that only repeats a question already asked is not "led to something".

## [0.23.0] - 2026-12-27

### Added
- **Check for Updates… in the Allele menu** (DEV-1976) and the command palette. The
  window says what the check found.

### Changed
- **The Session tab's conversation widens with the window** (DEV-1977). It used to stop
  at a fixed width, with empty space on both sides.

## [0.22.0] - 2026-12-27

### Added
- **Pictures an agent sends you show in the Session tab** (DEV-1966), with their
  caption. Other files show as a card with their name. Both used to be a folded tool
  call.

## [0.21.0] - 2026-12-27

### Added
- **What Claude Code suggests saying next shows above the message box** (DEV-1961).
  One click sends it. An unsent message in the box stays where it is.

### Changed
- **Images pasted into the Session tab are numbered and show a preview** (DEV-1959).
  Claude gets the same numbers, so "look at Image 2" means the same to both of you.
- **Pasted messages show without tags in the Session tab** (DEV-1962). Claude Code
  puts `pasted_content` tags around pasted text for Claude; they are no longer shown.

### Fixed
- **An unsent message in the Session tab is no longer lost** (DEV-1957). Text, images
  and files wait in their own session while you look at another one, and after
  `/clear`. Restarting Allele still empties them.
- **A pull request is named once in the Session tab** (DEV-1958), where it first
  appears. Claude Code writes the same one over and over, and each used to get a line.

## [0.20.0] - 2026-12-27

### Added
- **Text in the Session tab can be selected and copied** (DEV-1948), across blocks
  too. Two clicks take a word and three a paragraph. Cmd+C copies.

## [0.19.0] - 2026-12-27

### Added
- **What a session is for, and where it is** (DEV-1916). The Session tab's panel
  shows the purpose, step, progress and next action that the agent reports, and how
  old that is. It fades after 15 minutes. You can write the purpose yourself, and
  leave it empty to get the agent's back. Needs an agent that sends `agent.status`,
  as Locus does from its next release.
- **The Floor in the Session tab's panel** (DEV-1918). One quiet line counts the
  notices the session got. Behind it, the Floor view lists what they led to, what
  the session posted, and the notices that needed nothing, each with the session's
  reply. It never alerts you. Its posts need the next release of the Floor.
- **The Session tab says that Claude is working, and on what** (DEV-1930), with the
  time and a Stop button. Replies show up while Claude writes them (DEV-1931).
- **Model, branch, session id, context used and permission mode** below the message
  box (DEV-1933). Click the id to copy it.
- **`/` and `@` in the message box** (DEV-1934) offer the session's commands and
  skills, and the workspace's files. A command that opens a menu brings the Claude tab
  to the front.
- **Pictures open in your image app** (DEV-1937), or in Finder with a right click.
- **Web addresses and file paths in the Session tab are links** (DEV-1942): in replies,
  thinking, messages, tool calls and notices. A picture opens in your image app, a file
  of the workspace in the Reader, and any other file is shown in Finder.

### Changed
- **Enter sends a message, and Shift+Enter adds a line** (DEV-1932), as in Claude
  Code. Cmd+Enter still sends.
- **Claude's thinking is open** (DEV-1936), and quieter than its replies.

## [0.18.0] - 2026-12-27

### Added
- **A side panel in the Session tab** (DEV-1914). It shows what the session needs
  from you, with the buttons to answer, and what it has made: its pull requests and
  their checks, files changed, and its records in the Drafting Desk, Review Desk and
  Rulebook when you use them. "Hide panel" puts it away for good, and it folds by
  itself when the window is too narrow.

### Changed
- **The Transcript tab is now called Session** (DEV-1914). The Claude tab is still
  the terminal, unchanged.
- **The conversation reads like the terminal** (DEV-1909). It uses the terminal's
  typeface, size and line height, with one empty line between blocks, and follows
  the font size setting while open.
- **A tool call is one line until you open it** (DEV-1910), summed up by its own
  description when it has one. File changes still start open.
- **Long conversations open at once** (DEV-1913). The end shows first and the rest
  fills in behind it, read away from the UI thread. New lines appear as they are
  written instead of twice a second, and a large transcript takes far less memory.

### Fixed
- Removing a session no longer leaves its conversation on screen under the name of
  the session that takes its place in the list (DEV-1914).
- Bold text and headings are bold again in the conversation and in Reader
  previews (DEV-1909).
- A picture a tool returns is a thumbnail that opens larger, instead of pages of
  base64, and long output folds by size as well as by lines (DEV-1910).
- Messages you send with a picture, or while Claude is working, are no longer
  missing from the conversation (DEV-1912).
- Messages from other sessions and from Claude Code name their sender instead of
  saying "You" (DEV-1912).
- A Floor notice is headed "From the Floor", never "You". When nothing came of
  it, the conversation leaves it out and counts it above (DEV-1911).

## [0.17.0] - 2026-12-26

### Changed
- **Agents can send a prompt to any session, including the ones you started (DEV-1805).** `sessions_prompt`, and its MCP tool `allele_sessions_prompt`, used to refuse a session a person started. Interrupting or discarding one is still refused. A prompt from the MCP tool starts with a line that names the session it came from and says it is not from you, so it now takes at most 3,700 characters.

### Fixed
- **A prompt from an agent never lands in your half-written message (DEV-1805).** While a session holds text you have not sent, or you typed in it a moment ago, the answer is `session_busy` and nothing is typed. The same goes for a prompt sent from a paired Mac. A menu, dialog or permission prompt that is open in Claude Code is no longer answered by a prompt's Enter either.

## [0.16.0] - 2026-12-26

### Added
- **Choose which sessions alert you (DEV-1817).** Settings → Alerts has a choice for sessions you started and another for sessions started by another session: Everything, Needs an answer (a permission, a question or a plan) or Nothing. Sounds and notifications both follow it, and a workspace or project can have its own.

### Changed
- **Sessions started by another session alert you only when they need an answer (DEV-1817).** Choose Everything to hear their finished replies again.
- **No alert for the session you are looking at (DEV-1817),** while its window is in front and you are using the Mac. It can be turned off in Settings → Alerts.

### Fixed
- **Sound and notification settings changed for a workspace or project now take effect (DEV-1817).** Settings saved them, but only Allele's own values were used.

## [0.15.0] - 2026-12-26

### Added
- **The Dock icon's menu lists Allele's windows (DEV-1807).** Right-click the icon and pick a window to bring it to the front. A new **Window** menu in the menu bar has the same list.

## [0.14.1] - 2026-12-26

### Changed
- **Notifications say which session wants what (DEV-1191).** The session's name is the title, with its project under it, then what it wants: "Needs permission for Bash: Run the tests", "Has a question for you", "Has a plan for you to review", "Waiting for your next prompt" or "Reply ready". An idle session is no longer called blocked.

### Fixed
- **Notifications come from Allele, and clicking one opens its session (DEV-1191).** They used to show Script Editor's icon and open Script Editor. A click now brings the session's window forward and selects it, opening its workspace again if you had closed it. A paired Mac's session opens in its remote tab, and a pairing request opens the approval card. macOS asks once whether Allele may send notifications. If it is blocking them, Settings → Alerts says so.
- **New sessions get a proper name again when you have many MCP servers set up (DEV-1779).** To name a session, Allele asks Claude Code for a few words about its first prompt. That request also carried the tools of every MCP server you use, which could be more than the model takes. Naming then failed every time, and the session was called after words picked from its prompt. The request now leaves your MCP servers out.
- **Naming works with no model set (DEV-1779).** With `naming.claude.model` set to `null`, Claude Code took the request for the name of a tool and stopped.
- **When naming fails, the log says why (DEV-1779).** Claude Code prints its real error where Allele did not look. The log now has it, without your prompt, paths in your home folder, email addresses or keys.

## [0.14.0] - 2026-12-24

Allele reads your shell's variables and env files once, when it starts. After you change a key, in `~/.zshrc` or in an env file, quit Allele and open it again.

### Added
- **`env_files` in `settings.json` loads variables from files you name (DEV-1538).** Each file holds `NAME=value` lines. The files load in order, and their values win over your shell's. `settings.json` holds only the paths, so no key is written there.
- **`shell_env` in `settings.json` chooses what Allele takes from your login shell (DEV-1538).** `"login"`, the default, takes every exported variable. `"path_only"` takes only `PATH`, as before. `"off"` does not run the shell. `env_files` load in every mode.

### Fixed
- **Sessions get the variables your shell exports, not only `PATH` (DEV-1538).** When you opened Allele from the Dock, Finder or Spotlight, or an update reopened it, API keys, tokens and tool folders set in `~/.zshrc` were missing from every session. A few are still left out, such as those about one terminal. The [guide](docs/projects-and-sessions.md) lists them.
- **Allele opened by an agent no longer passes that agent's session identity on to its own sessions (DEV-1538).**
- **A damaged state file no longer costs you your sessions (DEV-1635).** When Allele could not read a workspace's state file, or `state.json`, it opened with no sessions and then saved over the file. A later launch could move those sessions' folders to the trash. Allele now keeps the damaged file, unchanged, as `<name>.unreadable-<time>`, and says in the window where it is. Until you repair or delete it, Allele cleans up no session folders and no archive expires.

## [0.13.4] - 2026-12-22

### Fixed
- **Launch no longer moves a live session's folder to the trash (DEV-1631).** Session folders still in the old `~/.allele/workspaces/` location move to `~/.allele/sessions/` at launch, but the new path was only recorded in `state.json`. A session kept in a workspace's own state file still named the old path, so the clean-up that follows took its folder for an abandoned one. The move now updates whichever state file holds the session, and a session an earlier launch left pointing at the old path is repaired. The clean-up never takes a folder whose marker or name matches a live session, leaves folders it does not recognise as session folders, and does nothing at a launch where a state file cannot be read or saved.
- **Discarding a session that already had an archive entry keeps the new archive for its full time (DEV-1631).** The older entry's expiry used to delete it.

## [0.13.3] - 2026-12-16

Never tagged or published on its own. These changes first shipped in 0.13.4.

### Fixed
- **Editing `settings.json` no longer puts every project in every open workspace (DEV-1545).** Each workspace window reloads `settings.json` when something else edits it, and it took the file's whole project list, which is every project Allele knows, as its own. The next save then wrote that list to the workspace's `workspace.toml`. A workspace window now takes only its own projects' edits (name and settings) from the file, and never adds or drops a project because of it.
- **A session an agent creates over MCP lands in that agent's own workspace (DEV-1545).** `allele_sessions_create` went to whichever open workspace was most recently in front and had the project. It now prefers the calling session's workspace when that workspace has the project.
- **AGENTS.md says `settings.json`'s project list is not a workspace's (DEV-1545)**, and how to change a workspace's projects or their settings in `workspace.toml`.

## [0.13.2] - 2026-12-15

### Fixed
- **Nothing behind Allele's window shows through the sidebar any more (DEV-1522, DEV-1490).** The sidebar was 85% opaque over the blurred window, so every strip without a fill of its own let the window behind it show through. That covered the header beside the traffic lights, the search row, the "Put N to rest" strip and the space under the list. Over a white window the header and the rest strip's grey text washed out. The sidebar is now an opaque fill, the same colour as its rows, in light and dark.

## [0.13.1] - 2026-12-15

### Fixed
- **Sessions a quit cut off mid-task now actually carry on when Allele reopens (DEV-1516).** In 0.12.2 and 0.13.0 the carry-on from DEV-1499 never prompted anything: its list of sessions was dropped on the first render, before the reopen had added any to it, so every interrupted session came back "interrupted by quit · waiting for you". Carry-on now stays in place while the reopen is still starting sessions. Sessions you started yourself carry on as well as dispatched ones. The log says once at launch whether carry-on is armed and for how many sessions.

## [0.13.0] - 2026-12-15

### Added
- **Settings shows one scope at a time, and every row says where its value comes from (DEV-1512).** A control along the top of Settings picks Allele, a workspace, or a project in it. Workspace settings (⌘,) opens at the window's own workspace. Each row's chip names its scope: grey "From Allele" or "From LightHouse" when inherited, blue "Overrides LightHouse: 24 hours" (with the row tinted) or "Set here" when set at this scope, teal "From allele.json" (locked, with Repo ›) when the repo sets it, and "Adds 2 to Allele's 7" for cleanup paths, which add up. Reset gives back the inherited value. Click a chip to see the whole chain, Allele → workspace → project, and go to any step. The nav says "N set here" per pane, and *Show only overrides* hides everything inherited. Settings only Allele can set (machine, remote access, sync, keep awake, tab usage counting, the dispatch cap, the agent list, browser integration, base infra) stay in their panes, dimmed, saying "Allele only" with Open ›. At Allele scope a value others override says who follows it and who overrides it. A project's own settings (remote, base branch, pulling, fading, cleanup paths, archives, default agent, startup and shutdown commands, drawer terminals, environment and PATH) are on one page at project scope; the Projects pane lists the projects, each with Open ›.
- **Each workspace opens in a window of its own, starting from a welcome window (DEV-1506).** Allele now opens to a welcome window with *Open workspace…*, *New workspace…* and the last five workspaces you opened. A workspace window shows only that workspace's projects, in its order, with its name and colour in the title and sidebar header, and remembers its own size and position. Opening a workspace that is already open brings its window forward. ⌘N (File → New Window) opens the welcome window again, and closing the last workspace window brings it back. A project can be in two workspaces and shows in both windows, each with that workspace's settings. A workspace's sessions are kept in `~/.allele/state/<workspace>.json`. Until your projects are brought into workspaces, *All projects* on the welcome window opens them as before.
- **Bring the projects you already have into workspaces, once (DEV-1508).** On the first launch with projects in `settings.json`, the welcome window offers *Bring in your N projects…*: a grid with a row per project and a column per workspace. Each project is pre-ticked into the column for the folder it lives in (`~/Sites/clients/lighthouse/…` → *Lighthouse*), which is only a suggestion. Rename a column to rename its workspace, add one with *+ Workspace*, and tick a project into as many as you like; each tick is its own entry, starting from the project's current settings. A project's sessions, archives and scratch-pad history go with the first workspace it is ticked into; its other entries start empty. Saving writes one `workspace.toml` per column and moves those sessions into the workspace's state file; `settings.json` is left as it is, and `state.json` is copied to `state.json.before-workspaces-<time>` before it is trimmed. A project left unticked keeps its sessions where they were, and *All projects* stays on the welcome window while any such project still has sessions. *Not now* changes nothing and the offer stays; once the grid is saved it is not offered again.
- **Settings → Alerts, and every Sessions and Appearance setting on one row layout (DEV-1511).** Each row reads left to right: what it does with its help text underneath, the control, whether it is still the default ("Changed · default On"), and Reset. The nav is grouped (Sessions, Projects, This Mac, Integrations) and says how many values each pane has changed. The new Alerts pane edits the two attention sounds (pick from the system sounds, ▶ to hear one), and macOS notifications — settings that could only be changed in `settings.json` before. Sessions gains *Fade idle sessions after* and *Stop idle drawer terminals after*; Appearance gains a live preview of the terminal font and the sidebar's *Show machines above projects* and *Show only active sessions*.
- **Settings → Machines puts the job first, and Settings → Projects lists every project with what it sets (DEV-1511).** A waiting pairing request opens the Machines pane, with Approve and Decline, and the nav says "1 waiting". Paired Macs follow, each with its access and Remove, then *Pair a new machine*. This Mac's name and its fixed machine ID, and the relay, sit below. Projects shows the defaults every project inherits (remote, base branch), then each project with a chip: blue "N of its own", teal "allele.json · N locked", or "Uses Allele's". Filters find them, and *Edit* opens a project's startup, shutdown, drawer terminals, environment and PATH under its row. The "Configuration precedence" paragraph is gone. Both panes answer to settings search: "relay", "pair" or "base branch" return the live row, and "startup" or "env" find Projects.
- **Every Settings pane but General is on the one row layout, and search finds their settings (DEV-1511).** Agents, Naming, Editor, Browser, Infrastructure and Sync now read like the rest: label and help, the control, a chip saying whether the value is the default, and Reset. Agents lists each agent as a row with its switch, *Make default* and its name, path and args. Naming's model rows reset to the model Allele ships with. Infrastructure shows the proxy's status under its switch and the folders it reads. Sync's encryption setup sits under its own row. Searching "traefik", "chrome", "passphrase" or "haiku" returns the live row.
- **Workspaces have a file, and settings resolve across three scopes (DEV-1505).** A workspace is `~/.allele/workspaces/<name>/workspace.toml`: a name, a colour, its own `[settings]` overrides, and its projects by absolute path, each with that workspace's own settings for it. One project can be in several workspaces, and each entry has its own settings; nothing is written into project folders. Settings resolve closest-first (Allele, then workspace, then project, then a repo's `allele.json`), and every value says which scope it came from. Cleanup paths add up across scopes rather than replacing. Settings that belong to the Mac (machine, remote access, sync, keep awake, tab usage counting, the dispatch cap, the agent list, browser integration, base infra) cannot be overridden, and a project cannot override window settings. A file that cannot be read is reported and skipped without losing the others. Nothing opens a workspace yet; windows and menus follow.
- **A project can set its own *Run git pull before creating a session* and archive retention (DEV-1505).** `git_pull_before_new_session`, `rest_after_hours` and `archive_retention_days` are now project settings that override Allele's. Each archive keeps its own clock, so a project's archives are deleted on its own schedule. The sidebar's fading follows the project's own `rest_after_hours` too (DEV-1506).
- **Settings search finds settings, not panes (DEV-1513).** While the search box has text, the pane shows the matching settings as real rows you can change on the spot, with where each one lives above it and the matched words marked. "trash" now finds *Keep archives for* and *Cleanup paths* rather than leaving one nav item. A row matches on its name, its help text, its `settings.json` key (`rest_after_hours` works) and the words its pane already answered to. ↑ ↓ move between results, ↩ opens the row in its pane, scrolled to and highlighted, and esc or an empty box brings back the pane you were on. The nav keeps every pane listed, with a count beside the ones that have results. Panes that have not moved onto the row layout yet are still found as a whole by their keywords.
- **Workspaces get a menu: open, recent, new, add project and close (DEV-1507).** Click the workspace's name in the sidebar header for *New window* (⌘N), *Open workspace…* (⌘O), *Open Recent ▸*, *New workspace…* (⇧⌘N), *Add project…*, *Workspace settings…* (⌘,) and *Close workspace* (⇧⌘W), also in the File menu. *Open workspace…* lists every workspace, most recently opened first, with search; picking one opens it or brings its window forward. *New workspace…* asks for a name and a colour, then projects from folders or other workspaces, or skip; it opens in its own window. *Add project…* adds a folder, or a project from another workspace with a one-off copy of that entry's settings or a fresh start, and never changes the other workspace.
- **Closing a workspace asks first when sessions are working (DEV-1507).** Closing a window (✕, ⇧⌘W or the menu) closes its workspace: its sessions stop and reopen next time it opens. When one is running or waiting on you, a dialog names them, with Cancel; with only finished or idle sessions it just closes. Quitting with several workspaces open shows one dialog that totals them, and every workspace open at quit reopens at the next launch, each in its own window, after an update's relaunch too.

### Changed
- **Session folders move from `~/.allele/workspaces/` to `~/.allele/sessions/` (DEV-1504).** A session's copy-on-write clone is now called its session folder, and `~/.allele/workspaces/` is freed for workspaces. On the first launch after upgrading, Allele moves every existing session folder and re-keys what Claude Code stores by folder path — the conversation in `~/.claude/projects/` and the trust entry in `~/.claude.json` — so sessions still resume their conversations, and archived sessions still restore with theirs. A folder something is still running in is left in place and moved on a later launch; nothing is ever overwritten. Anything inside a session folder that recorded its own absolute path, such as a Python virtualenv, needs rebuilding.
- **Remote and base branch are real settings, and nothing assumes `origin`, `main` or `master` any more (DEV-1510).** Settings → Projects has a new *Defaults for every project* card: Remote and Base branch, both empty ("Detect") by default. A project's own value beats it, and a workspace's will once workspaces exist. Unset, the remote is the repo's only remote, and a repo with several says "Choose a remote" and fetches nothing. Unset, the base branch is whatever `<remote>/HEAD` points at, and shown as "Not set" when that is missing, instead of guessing `main` then `master`. The project panel and the Projects pane say "Detected: upstream/develop" so a detected value never reads like a choice.

### Fixed
- **A project set to a remote other than `origin` now syncs as that remote (DEV-1510).** Sync up and the pull-side project match used `origin`'s URL whatever the project's remote was, so a project on `upstream` identified itself as its fork.

## [0.12.2] - 2026-12-14

### Added
- **Sessions a quit cut off mid-task carry on by themselves when Allele reopens (DEV-1499).** Once a reopened session's agent is up, Allele sends it one prompt to continue where it left off, three sessions at a time, through the same send-and-confirm path as `sessions_prompt`. Its row reads "continuing after restart" until then. Only sessions that were working or on a permission prompt at quit are continued, each at most once, and a session you type into first is left to you. Turn it off in Settings → Sessions (*Continue interrupted sessions after a restart*, on by default) or for one quit with the new tick on the ⌘Q banner. Quit and update always continues them.

### Fixed
- **The "Update now?" prompt no longer covers the session (DEV-1497).** It and the pairing request are now opaque strips at the top of the content column, above the session's header and tabs. The session moves down instead of being hidden under a see-through overlay.
- **"Update now" never closes Allele without updating or reopening it (DEV-1498).** Before quitting, Allele checks that the downloaded update is still there and still signed. If it isn't, Allele stays open, says "The downloaded update is no longer available. Downloading it again…", and fetches it again. If the installer can't start, Allele reopens itself instead of staying closed. A failed install now shows as "Last update failed: …" in the update prompt and in Settings → General, not only in the log. Debug and test builds now keep their own update cache, so they can never delete a real staged update.
- **A session whose work crashes Allele is no longer carried straight back into the crash (DEV-1501).** If Allele went down within 2 minutes of prompting interrupted sessions to carry on, the next launch reopens them marked "interrupted by quit · waiting for you" and prompts none of them. This applies to that one launch only. A clean ⌘Q or Quit and update is unaffected, and so is a crash more than 2 minutes after the prompts.

## [0.12.1] - 2026-12-14

### Changed
- **The README now says releases are notarised (DEV-94).** Download, drag to Applications, double-click. The Gatekeeper workaround is gone. `RELEASING.md`'s secret setup commands use `/usr/bin/base64`, because Homebrew's `base64` silently produced empty secrets.

## [0.12.0] - 2026-12-14

### Added
- **Allele updates itself from GitHub Releases (DEV-1494).** It checks at launch and every 6 hours, downloads the newest release in the background, and stages it only after the sha256, the Developer ID signature (team `X5QKPRCC72`) and the version all check out. A staged update installs when you quit. When no session is working, Allele asks "Update now?"; **Later** waits until a session has worked and gone idle again, or 4 hours. **Quit and Update** (command palette and the Allele menu) installs straight away and asks first if sessions are working; they resume after the relaunch. An **Update ready** pill shows in the sidebar header, and Settings → General has **Check for updates**. Only release builds update: local and `cargo run` builds never check, and a copy running outside a writable folder says to move Allele to Applications. This release is the last one you install by hand.

## [0.11.0] - 2026-12-14

### Added
- **A project can strip its own build output when a session is discarded (DEV-1473).** Set `session_cleanup_paths` in a project's settings (for example `["build"]`) and those paths are removed alongside the global list, after cloning and from the trash copy of a discarded workspace. One workspace's 13 GB `build/` no longer sits in trash. Restore reads the archive, never the trash copy, so nothing is lost.
- **A discarded workspace's trash copy now keeps only what git cannot restore (DEV-1473).** When the session was fully archived, its copy in `~/.allele/trash` is stripped to git-ignored local state such as `.env` and local databases, plus `.git`. Tracked files, build output, `node_modules` and `vendor` are removed, since restore gets all of them from the archive and the project. If the archive could not be confirmed complete, the copy is kept whole apart from the cleanup paths.

### Changed
- **Allele's bundle ID is now `au.com.deverge.allele` (DEV-1488),** replacing `com.allele.app`, ahead of the first Developer ID signed release. macOS treats it as a new app, so it may ask once for permissions it had already granted. Keychain entries keep their names. The minimum macOS in `Info.plist` is now 14.0, matching what Allele supports.
- **Release builds can now be signed with Developer ID and notarised (DEV-94).** Once the signing secrets are added to the repo, the release workflow signs with the hardened runtime, notarises and staples the app, so a downloaded build opens on double-click with no Gatekeeper prompt. Each release also carries an `Allele-vX.Y.Z-macos.zip.sha256` asset. Until the secrets exist, builds stay ad-hoc signed and keep the first-launch instructions in their notes.
- **Delete archive and Delete all archives now also delete the session's copy in `~/.allele/trash` (DEV-1473).** The removal runs in the background; if it fails, the archive is still deleted and the copy waits for the usual trash expiry.
- **Archives now expire as a whole, on one clock (DEV-1472).** A new setting, *Keep archives for* (Settings → Sessions, or `archive_retention_days`, default 14), decides when an archived session is deleted: its archive ref, its row in the Archives list and its copy in `~/.allele/trash` go together. Allele checks at launch and then hourly, so a long-running app no longer lets the trash grow to hundreds of GB, and trash entries no archive owns go at the same age, dated by the time in their name rather than their folder's modified time.

### Fixed
- The Archives list no longer keeps rows for archives whose ref was already pruned at startup (DEV-1472).

## [0.10.0] - 2026-12-04

### Added
- **A session waiting on you can be answered from the sidebar (DEV-1359).** A row under a session blocked on a permission shows what it wants, with Allow once and Deny; one that only its terminal can answer gets a button that opens it. Clicking a session's attention marker opens a pop-over with your last prompt, what changed and what it wants now.
- **A session on another Mac shows its conversation, laid out for this window (DEV-1272).** Opening it from the Machines sidebar shows the conversation wrapped to your window, with its last prompt, what changed and what it wants now; you can answer a permission prompt and, with control, send it a prompt. "Show its screen" still shows the terminal as it is there. "Fit to this window" is gone: nothing here changes the size of the other Mac's terminal.

### Fixed
- After you Deny a permission from Allele's buttons, the session now shows as ready for you (★) instead of running for good (DEV-1453).

## [0.9.0] - 2026-12-02

### Added
- **Sessions that were running when you quit reopen on the next launch (DEV-1449).**
  The quit banner now has "Reopen these N sessions next time", ticked by default and
  remembered between quits. On the next launch those sessions restart with
  `claude --resume`, three at a time and the one you were looking at first, each with
  its own project setup. A notice shows "Reopening X of N sessions" with "Stop
  reopening", and the sidebar marks rows waiting their turn and starting. After a
  force quit or crash the sessions that were running reopen too, unless Allele went
  down within a minute of reopening: then nothing reopens and an amber notice offers
  "Reopen them anyway". A session that was mid-task comes back waiting, not carrying
  on, with "Interrupted by quit" in its catch-up strip. Sessions still end on quit;
  the reopen list stays on this Mac and is not synced.
- Finished (★) and permission-blocked (⚠) sessions now count as open and reopen too (DEV-1449):
  the banner reads "N sessions are open", a ★ comes back finished, and a ⚠ comes back
  "Interrupted by quit".

### Fixed
- Discarded sessions no longer keep their build output in `~/.allele/trash` (DEV-1190).
  Each path in `session_cleanup_paths` (which includes `target`, `.next`, `.nuxt` and
  `.turbo` by default) is now also removed from a workspace when it moves to trash, so one
  setting governs both directions. Source, untracked files and git data are kept. Entries
  already in trash are left as they are.
- **Restoring an archived session keeps its project setup (DEV-1450).** A session
  created with project setup "None" or "Startup only" used to come back from the
  archive as "Full", so its next resume ran the startup command, drawer terminals
  and preview. Discard now records the mode on the archive entry and restore brings
  it back. Entries archived before this change have no mode recorded and still
  restore as "Full". Neither session constructor defaults the mode any more: every
  caller has to say which one it means.

## [0.8.0] - 2026-11-26

### Added
- **`sessions_prompt`: hand a dispatched session its next prompt (DEV-1382).** On the
  control socket and as the MCP tool `allele_sessions_prompt`, and on `allele.ext/1`
  behind a new `prompt` capability that any client may ask for. It types the prompt
  into a session that has finished its turn, then waits up to 30 s to see the session
  start on it (`prompted`, or `prompt_delivery_unconfirmed`). It refuses, and types
  nothing, when the session is working, still starting up, or was typed into moments
  ago (`session_busy`, which clears by itself), when only a person can clear it —
  `awaiting_input` of any kind, a startup dialog, or text left unsent
  (`session_awaiting_person`), when it has no agent process or input editor
  (`session_not_live`), or when a person started it (`not_dispatched`). Prompts are 1
  to 4,000 characters, carry no control characters but newline and tab, and may not
  start with `/`, `!` or `#`. Allele keeps no queue: retry on `session_busy`.
- **A catch-up strip when you switch back into a session (DEV-1353).** Between the tabs
  and the terminal, never over it: your last prompt with one line of Claude's reply,
  the files changed since you last looked (with +/− counts), and what the session wants
  now — nothing, still working, a permission (Allow once / Deny / Answer in terminal,
  through the permission card's own path), or a menu only the terminal can answer
  (plan approval), with Open the terminal. It opens by itself after an absence of
  10 minutes or more and otherwise stays folded to one line. The first key typed goes
  to the terminal and folds it; Esc folds it without typing; **Catch-up** in the session
  header opens it again. Allele now records when you last viewed each session, and the
  work tree at that moment, in `state.json` (`last_viewed_at`, `viewed_tree`).
- **`allele.ext/1`, first rung: a live session feed on the control socket.** A client
  that sends `hello` gets the contract versions, an epoch, its granted capabilities
  (`observe`; `dispatch` too for Allele's own MCP server) and the dispatch limits.
  `subscribe{topics:["sessions"]}` then streams a snapshot followed by deltas
  (`session.added`, `session.status_changed`, `session.removed`, `dispatch.refused`,
  `limits_changed`) with gap-free `seq`, optionally filtered by `group`,
  `descendants_of` or `session_ids`. A client that falls behind is dropped with
  `lagged` and cannot slow the UI. Session entries gain `input`, `turn`, `parent`,
  `dispatched_by` and `started_at`, which `allele_sessions_status` now returns too.
  The wire types and golden fixtures live in the new `allele-contract` crate. Clients
  that never send `hello` get the same bytes as before.
- **One decision list.** A session can ask the developer a question with the new MCP tool
  `allele_decisions_post` (2–4 options, the one it is assuming, what it unblocks) and keep
  working. Every open question from every session appears oldest first in a strip under the
  attention bar, with its count in the strip's header. Click an option to answer, with an
  optional note. Allele types the answer into the asking session as
  `[Your decision via Allele] Q: … → A: …`, and only when that session is idle at its prompt:
  never over a running turn. `allele_decisions_list` and `allele_decisions_withdraw` let a
  session read its answers or drop a question. Limits are 5 open questions per session and
  50 in all, and a question expires after 24 hours. Answered questions stay in a History
  view (**Show/Hide Decision History** in the command palette). Stored in
  `~/.allele/decisions.json`.
- **Remote tabs show how they are connected.** Beside "Live", the header reads
  `direct · 4 ms` or `via relay · 900 ms` and follows iroh's path switches live; a relayed
  link is in the warning colour. Every path change is logged with the peer, path kind and RTT.
- **A log file that survives a normal launch.** `tracing` output now also goes to
  `~/.allele/logs/allele.log` (owner-only, rotated at 5 MiB, four old files kept), so
  logs from an app started with `open` or from Finder are no longer lost.
- **Rest by loss.** Once a session has been idle for a day (`rest_after_hours` in
  settings.json, `0` turns it off), its row says what closing it would lose:
  `nothing unique`, `N commits not on <base>`, `N changed files`, or `workspace missing`.
  Commits are judged with `git cherry` against the project's configured base branch, so
  squash-merged work counts as landed. Idle rows fade with age. **Put N to rest** archives
  every `nothing unique` session in one click, and each can be restored from ARCHIVES.
- **Local tab-usage counters.** Allele counts how many seconds each main tab (Claude,
  Reader, Browser, Transcript), the Changes panel and the Scratch Pad are visible while its
  window is focused, in `~/.allele/tab-usage.json`. Nothing is sent anywhere. Turn it off
  in Settings → Sessions.
- **Paths in Claude's output show what this session changed.** A file path the session
  changed gets a dim `+N −M` chip beside it, matching the Changes panel, whose rows now
  show the same counts. ⌥-hover a path for a one-hunk diff peek (an unchanged file shows
  its first lines); Esc closes it. The path right-click menu adds **Show diff** (opens the
  file in the Changes panel) and **Open at this line in editor**. All of it is drawn over
  the terminal and never typed into it; a path Claude truncated (`src/…/foo.rs`) gets
  nothing.
- **A guide for agents, `~/.allele/AGENTS.md`**, written on every launch and generated from
  the code: every setting with its type and default, the keymap file and every bindable
  action, the MCP tools, and which files an agent may edit versus Allele's private
  `state.json`. It is rewritten only when its content changes. Tests fail when a setting or
  keymap action is missing from it.
- **One named command table.** Every action the keymap, the menus and the command palette
  reach now has one stable name (`allele.toggle_sidebar`, `allele.discard_session`, …) in
  `src/commands.rs`, with its description and default keys. The palette, the built-in key
  bindings and the menus are all read from it, and the agent guide lists every command. The
  palette-only commands (Go to Claude/Reader/Transcript/Browser, the changes panel, New
  Session, Discard Session) can now be bound in `keymap.json` too.
- **Collapsible sidebar.** Click a project header to fold its sessions and archives away;
  click a machine row, or a project heading under it, to fold that too. The MACHINES
  section can be moved above the local projects from its header. Folds and position
  survive a restart.
- A versioned **agent status contract** (`agent.status/1`, specified in
  [docs/locus-status-contract.md](docs/locus-status-contract.md)) replaces reading Locus
  Algorithm phase names out of assistant prose. Locus emits a typed frame as a key in the
  JSON object its hooks already write to stdout; Allele consumes it through
  `src/rich/locus_status.rs` and renders generic fields — session, parent session, backend,
  status, stage, token usage, context usage and cost. Stage labels are free-form data rather
  than a Rust enum, so Locus can rename, add or drop phases without breaking this view.

### Changed
- A `keymap.json` binding to an unknown command no longer stops Allele from launching. The
  binding is skipped and reported in a banner and in the log; the rest of the file applies.
- `assets/default-keymap.json` is gone: the built-in bindings live in the command table.
- The control socket answers a session id it has no record of with its own
  error code, **`session_not_found`**, on `sessions.status`, `sessions.discard`
  and `sessions.interrupt`. It was `bad_request`, the same code as a request
  that could not be parsed, so a caller could tell "that session is gone" only
  by matching the message. The message is unchanged (`no session with id …`),
  so a caller still matching it keeps working. Review Desk's session strip and
  the Locus dispatcher both read this answer and already accept either form.
- Prose phase-header parsing is demoted to a **fallback** for producers that have not adopted
  the contract, and is now attributed: a stage inferred from prose renders dimmed so a guess
  never looks like a reported fact.
- A status frame declaring a contract version Allele does not implement now degrades
  **visibly** — a transcript notice, with the last good stage left on screen — instead of
  silently rendering nothing.
- **Typing into a remote session echoes sooner.** The host sends a screen frame as soon
  as typed input changes the screen, instead of holding it for the next 33 ms frame tick.
  Allele's own echo latency drops from ~21 ms mean (p99 35 ms) to under 0.3 ms. Each
  keystroke adds at most one frame; the 30 frames/s cap is otherwise unchanged.

### Fixed
- **A finished session no longer holds its terminal open (DEV-1377).** A session whose
  agent exited kept one `/dev/ptmx` descriptor for as long as it stayed in the sidebar,
  so a long-running Allele slowly exhausted macOS's machine-wide terminal limit
  (`kern.tty.ptmx_max`, 511 by default) and every new session then failed. The
  descriptor is now released the moment the process exits. If the limit is ever hit,
  the error now says "machine terminal limit reached" instead of "Device not
  configured (os error 6)".
- A dispatched session's `parent` in the session feed and `allele_sessions_status` is now
  its parent's Allele session id, even when the parent's Claude conversation id has
  rotated away from it. Before, `parent` could name an id that matched no `session_id`,
  so `descendants_of` skipped the child. Sessions dispatched before the fix are resolved
  when the feed is built. (DEV-1268)
- A dispatched session finishing provisioning no longer takes the keyboard from the
  session you are typing in. DEV-425 stopped dispatch moving the sidebar selection; its
  new terminal (and its drawer terminals) still grabbed focus. Sessions you start by hand
  take focus as before. (DEV-677)
- **Editing `settings.json` while Allele runs now sticks.** Allele watches the file and
  reloads it when something else changes it, including an editor's write-then-rename, so
  a hand or agent edit takes effect without a restart instead of being undone by the next
  save. The dispatch limits apply to the next `allele_sessions_create`. A save from older
  in-memory values is refused instead of overwriting the edit, and an unsaved change made
  in Allele at the same moment loses to the file. A bad value reloads the same way as at
  launch: only that value takes its default and the file is copied aside. Fixing the file
  now lifts the save block without a restart. Removing a project, or changing its
  `source_path`, applies only while it has no sessions (DEV-1278).
- **One bad value in `settings.json` no longer discards every registered project
  (DEV-428).** A value Allele cannot read — say `"kind": "Generic"` for `"generic"` —
  now costs that one value its default (a malformed project entry costs that entry)
  instead of the whole file; JSON that does not parse at all still loads defaults. Either
  way the file is kept: Allele copies it beside itself as `settings.json.unreadable-<time>`,
  logs the field or line the parser names, shows it in the main window's notice, and
  refuses to save settings for the rest of the run, so nothing is written over it.
- Pasting into a local session (Cmd+V, or a brief Allele delivers) can no longer press
  Enter by itself. Bracketed-paste markers inside the pasted text are now removed before
  the text is wrapped, as remote pastes already did, so a copied `ESC[201~` followed by a
  newline stays pasted text instead of submitting a prompt or approving a permission prompt.
- Answering a permission prompt from the UI (Allow, Reject, or the attention bar's Allow)
  now restarts the session's state age at the answer, instead of letting
  `allele_sessions_status.state_age_secs` keep counting from when it became blocked.
- Tools installed outside the system directories are reachable again from sessions
  started by an Allele you launched from Finder, the Dock, or Spotlight. Allele already
  adopted the login shell's PATH when it detected launchd's stripped GUI environment,
  but the detector counted `/usr/local/bin` as proof of a terminal launch — and that
  directory is line 1 of stock `/etc/paths`, so launchd supplies it to every app. The
  probe was therefore skipped in exactly the case it was written for, and only a
  terminal launch (`cargo run`) appeared to work. Allele now treats a PATH as stripped
  when every entry on it is one macOS supplies itself, so anything from Homebrew,
  cargo, nvm, or `~/.local/bin` marks a genuine terminal launch. Agent hooks that
  shell out to user-installed binaries no longer fail with "command not found".
- Settings changes made from the Settings window (font size, cleanup paths, browser
  integration, git-pull-before-new-session, attention promotion, external editor,
  naming config) went straight to disk instead of through the render-tick
  coordinator, so a burst of changes — dragging the font-size slider, say — wrote
  `settings.json` once per step rather than once per frame.
- Agent configuration changed in the Settings window was never marked for
  persistence, so it could be lost on quit unless some unrelated change happened to
  write `settings.json` first.

### Security
- **Agent-written links are confined to the session's clone.** Links in rich-mode assistant
  text are now clickable. A file or diff link the agent wrote opens only if it resolves
  (symlinks included, checked at click time) inside that session's clone; anything else is
  refused with the reason in the notice banner. Hovering a link shows its full destination,
  so link text cannot disguise where it goes. `file://`, `vscode://` and other custom
  schemes are inert. Links you open yourself are unchanged.

## [0.7.2] - 2026-10-13

### Fixed
- Everything else Allele spawns now carries the data root too, not just the
  agent: a **drawer terminal**, a **`Generic`** agent, an **opencode** agent,
  and a project's `startup`/`shutdown` scripts. 0.7.1 handed the root to the
  Claude adapter and left three doors open, each reproducing the same symptom
  by a different route. The drawer was the one that bit: no adapter runs for a
  bare shell, and a redirected instance has no `ALLELE_HOME` in its own
  environment for one to inherit, so `claude` typed in the drawer of a
  `--sandbox` window resolved the real home and listed the **live** app's
  projects — reproduced live before the fix. A `Generic` agent is handed the
  root the same as Claude: it may be an arbitrary binary the variable means
  nothing to, but the case that matters is a generic entry wrapping `claude`,
  which would otherwise keep exactly the behaviour 0.7.1 fixed. An ordinary
  launch still exports nothing.
- A project that declares its own `ALLELE_HOME` in `allele.json` no longer
  overrides the instance's root for the terminals and scripts that project
  spawns. It only loses when there is an instance root to lose to — on an
  ordinary launch the declared value still stands.
- A redirected instance's sessions now write their hook events under **that**
  instance's root, so `allele_sessions_create` against a `--sandbox`, `--home`
  or `ALLELE_HOME` instance confirms normally instead of reporting
  `prompt_delivery_unconfirmed` after 120 seconds. The receiver script
  hard-coded `$HOME/.allele/events`, and Allele has watched
  `<root>/.allele/events` since DEV-487 — so every redirected instance's events
  landed in the live tree while the instance watched an empty directory, and the
  status change a create waits on could never arrive. The agent had in fact
  received its prompt and answered, which made the error false rather than
  merely pessimistic, and an orchestrator that retried on it would start a
  second session alongside a live one. The events directory is now substituted
  into the script at install time, the way the receiver's own absolute path
  already was. The receiver is rewritten on every launch, so an existing install
  picks this up on next start with no settings migration; an ordinary launch
  keeps writing to `~/.allele/events` exactly as before.
- A data root containing a space now works at all. Claude Code evaluates a hook
  `command` through a shell, and the receiver's path was interpolated into
  `hooks.json` unquoted — so under `--home "/Users/me/My Roots/alpha"` the
  command word-split into a path that does not exist, no hook ever fired, and
  the symptom was indistinguishable from the fix above: no status transitions,
  and every create burning its full 120s budget. Both the receiver path and the
  events directory are now shell-quoted.

## [0.7.1] - 2026-10-12

### Fixed
- A session Allele spawns now inherits the data root of the instance that
  spawned it, so an agent working in a `--sandbox` (or `--home`, or
  `ALLELE_HOME`) window drives **that** instance rather than your live one.
  Claude Code hands its own environment to the MCP servers it launches, and the
  `allele` server is registered globally as a bare `--mcp-serve` with no root in
  it — so an agent in a sandbox window resolved the real home and reached the
  live app, where `allele_sessions_create` would have started a real session
  that nobody opened there. The root travels as `ALLELE_HOME` on the spawned
  agent's environment, on a fresh session and on a resume; an ordinary launch
  exports nothing, because the real home is the root Allele is still entitled
  to resolve for itself — unless it inherited an `ALLELE_HOME` of its own, in
  which case it states a blank, so a child cannot resolve a root its parent
  was launched with a flag to override. Nothing outside Allele is redirected: `~/.claude.json`
  still registers a bare `--mcp-serve`. **The server binary must itself be new
  enough to honour the root** — a `--mcp-serve` built before the fix below
  ignores it, so a stale binary registered there still reaches the live app.
- `--mcp-serve` now resolves its control socket from the same data root the app
  would use, so `allele --mcp-serve --sandbox` (or `ALLELE_HOME=<dir>`, or
  `--home <dir>`) reaches *that* instance. It previously took over the process
  before the root was chosen and always connected to the live app, which made
  `--sandbox` — the documented way to try a change without disturbing the
  instance you are working in — silently untrue for anything driving Allele
  over MCP: an agent aiming at a sandbox could have created a real session in
  the live app. A sandboxed client whose instance is not running now reports
  that sandbox's socket as missing rather than falling back to the live one.
  **The MCP registration is unchanged**, so a client must still be *launched*
  with the flag (or the environment variable) to reach a redirected instance —
  a bare `--mcp-serve`, including the one `~/.claude.json` registers globally,
  still reaches the live app by design. A relative `--home`/`ALLELE_HOME` is
  now made absolute, so the app and the server cannot resolve it against two
  different working directories.

## [0.7.0] - 2026-10-12

### Added
- Sessions can sit in a named **group** in the sidebar. With 36 sessions running — 56 in one
  project — the flat list could not answer "which of these is waiting on me", and the
  sessions a dispatcher started were mixed in with the ones being driven by hand. A group is
  just an optional name on a session: set it in New Session, in Edit Session, or by passing
  `group` to `allele_sessions_create`, and a group exists because a session carries its name.
  Ungrouped sessions still come first with no header, so a project nobody has grouped looks
  exactly as it did. Each group gets a header saying how many of its sessions are running,
  finished and blocked. Groups hold the order the project first saw them, across restarts and
  across a group emptying and refilling, and blocked and pinned sessions sort *inside* their
  group rather than being pulled out of it — the attention bar already covers the alert.
  `allele_sessions_list` and `allele_sessions_status` report each session's group.
- Sidebar groups can now be **managed from their header**. Drag one group header onto
  another to reorder them; click a header to fold its rows away, leaving the header and its
  running / finished / blocked counts; drop a session row on a header, or on a row in
  another group, to move that session into it, and on an ungrouped row to take it out of
  every group — when a project has no ungrouped session there is no such row to drop on, and
  Edit Session is still the way to clear a group. The header's right-click menu offers the
  same without dragging — move up,
  move down, collapse, rename — and renaming a group renames it for every session in it. The
  ungrouped block has a position among the groups rather than always being first: it draws no
  header, so it is placed by moving groups past it. The order, the ungrouped block's position
  and which groups are folded are all saved per project and come back after a restart.

### Changed
- The sidebar now says how many sessions have a live agent behind them. Its status bar
  read `54s · 6 running`, where the first number counted every session in the sidebar —
  suspended and finished ones included — and the second counted only the ones
  actively producing output, so with 25+ sessions open neither answered "how many are
  actually going". It now reads `21/54 active · 6 running`.
- The active-only hint row leads with what it is doing: "Active only · hiding 54 sessions
  and 33 projects", not "Active only · 54 sessions, 33 projects hidden". Both numbers were
  always correct, but the word that gave them their meaning arrived twelve words after the
  first one, so the count read as sessions shown rather than sessions held back.

## [0.6.0] - 2026-09-30

### Added
- The sidebar now shows *why* a session is waiting, not just that it is. A session
  blocked on a permission prompt gets a padlock, one blocked on a question — an
  `AskUserQuestion` or a plan approval — gets a question mark, and one that simply has
  nothing to do gets a receding dot. Shapes differ, not only colours, so the three read
  apart without colour vision. Blocked sessions sort above idle ones, and the attention
  bar's headline splits them: "3 sessions blocked on you · 15 waiting for a prompt"
  rather than one number that could mean either.

### Fixed
- A session that finished its turn no longer degrades to "needs input" a minute later.
  Claude Code fires an idle notification about sixty seconds after a response ends, and
  Allele took it at face value, repainting the mauve "ready to review" star as the peach
  "blocked" triangle. With many sessions open this made the two states impossible to
  tell apart. The idle nudge is now absorbed while a session is ready to review; a real
  permission prompt still escalates.
- The attention bar's **Allow** button no longer appears on prompts where pressing Enter
  is not "allow". It is gated on the tool having a name, and `AskUserQuestion` has one —
  so one click silently selected whichever option happened to be highlighted, with
  nothing recording that an answer had been given or which it was. Allow is now offered
  for permission prompts only.

## [0.5.1] - 2026-09-23

### Fixed
- Creating a session no longer freezes other apps. A workspace clone used to be one
  `clonefile(2)` call per top-level folder, and APFS blocks every other process's file
  saves for the whole call — 15 seconds for a large `node_modules`, long enough to
  beachball any app that saves on its main thread. Clones now run in chunks of at most
  2,000 entries with a short pause between them (worst stall measured: 0.3 s), one
  clone at a time. Deleting a workspace is paced the same way, and the post-clone file
  work no longer runs on Allele's UI thread.

## [0.5.0] - 2026-09-22

### Added
- The limits on MCP-dispatched sessions are now configurable. By default a session
  a human started may dispatch, the sessions it dispatches may not, and at most 20
  dispatched sessions exist at once — unchanged. An orchestrator whose workers need
  to dispatch an independent reviewer or investigator of their own can now be given
  one more level by adding `"dispatch": { "max_depth": 2, "max_sessions": 30 }` to
  `~/.config/allele/settings.json` (edit it while Allele is quit; it is read at
  launch). A refused dispatch now says which depth the caller is at and what the
  limit is, rather than "dispatched sessions may not dispatch", which is no longer
  true in general.

### Changed
- The transcript has been reworked to read like a document rather than a log of
  boxed messages. Assistant prose renders as one continuous, measured column
  with no per-message speaker chrome, and a whole turn's prose flows together as
  a single document. Markdown headings, lists and tables are laid out on a
  consistent rhythm, and code fences are syntax-highlighted. Code blocks and
  diffs scroll sideways instead of wrapping, so long lines stay intact. Routine
  tool calls collapse into a one-line rail you can expand, and long tool output
  is clamped with a control to reveal the rest rather than being silently
  truncated.
- The attention bar collapses. It now opens with a summary header — a count of
  the sessions waiting on you, and a chevron — and clicking that header folds
  the per-session rows away and back. Even expanded, the list is capped at six
  rows and scrolls past that. Running twenty-odd sessions used to mean an
  attention bar that took most of the window and a terminal you could not read;
  the count is the part worth glancing at, so collapsing keeps it and gives the
  space back. The collapsed choice persists across restarts, and a bar with
  nothing waiting still renders nothing at all.
- A project's **default branch** setting now does something. It has been
  editable, saved and shown as "Project setting" while changing nothing at all;
  set it and new sessions are based on that branch, fetched from the remote
  first so you start from the current tip rather than whatever the project
  happened to have checked out. Naming a branch in the new-session dialog still
  wins, leaving it blank still starts from the project's current branch, and
  the session still gets its own branch either way — the default branch is the
  starting point, not somewhere sessions pile up. If it names a branch that
  exists neither locally nor on the remote, the session is not created rather
  than quietly starting somewhere else.
- The workspace status poller now looks at the session you are on, not all of
  them. It ran `git status` once per session clone every fifteen seconds; on a
  machine with eighty-three clones one pass took over two minutes, so it was
  running essentially without pause, and because `git status` stats every file
  it held filesystem locks the whole time — which other applications on the
  machine felt more than Allele did. The cost scaled with how many clones you
  had accumulated rather than with anything you were doing. It is now bounded
  by the single repository you are looking at.

### Removed
- The per-session dirty dot in the sidebar, and its "Uncommitted changes in
  workspace" tooltip, along with the project tile's "Changed workspaces"
  metric. Knowing whether every workspace has uncommitted work was what
  required walking every clone, and it is the session's business — yours or
  the agent's — not the app's. The session you are on still shows its changed
  count in the header, and the changes panel is unaffected.
- Merge-and-close, and with it Allele's opinion on how session work gets
  integrated. The session row's "Merge and close" button, the archive
  browser's "Merge" action, the project-level merge strategy
  (merge / squash / rebase+merge) and sync-remote-first toggles, and the
  per-session strategy override in the session header are all gone. A session
  clones the project and you do the work; what happens to the branch
  afterwards is yours to decide, and for most people that is already a pull
  request. The archive browser keeps restore and delete, and discarding a
  session still archives its work into a canonical git ref first — archiving
  is now unconditional, since nothing can put a session's work into canonical
  ahead of time. Existing `settings.json` files carrying `merge_strategy` or
  `rebase_before_merge` load exactly as before; the keys are ignored.

### Fixed
- Allele no longer beachballs while a session is being dispatched. The window
  could stop responding for tens of seconds at a time — worst while a dispatch
  was provisioning and you were resuming other sessions alongside it — then
  recover on its own once provisioning finished. Three separate pieces of work
  were running on the thread that draws the window: a scan of every directory
  under `~/.claude/projects`, repeated on every frame, to decide whether each
  session could be resumed; a sweep of `~/.allele/events`, which had grown to
  months of history; and a rewrite of the whole of `state.json` on every frame
  that anything had changed. Each is cheap against an idle disk and slow under
  the load a dispatch generates, which is why the freeze needed both things
  happening at once before it appeared — and why it went unreproduced for so
  long when either was tested on its own. Resumability is now remembered and
  refreshed on a timer, the event directory is pruned, and `state.json` and
  `settings.json` are written at most twice a second and off the drawing
  thread. Quitting still flushes everything to disk first.
- A newly created session reliably receives its first prompt. Dispatched
  sessions, and ones you start yourself with an opening message, could come up
  idle having never submitted anything. The prompt was typed into the agent's
  terminal on a fixed timer that raced the agent's own startup, so it either
  landed before anything was listening and was swallowed, or arrived as visible
  escape characters. Claude sessions are now handed the prompt as an argument
  when the process starts — already submitted before the terminal exists, so
  there is nothing left to race. Other agents still receive it by typing, but
  only once their terminal reports that it can accept one, with a bounded wait
  and retries rather than a single guess.
- Dispatching a session while another is still being created no longer returns
  the wrong one. `sessions.create` identified what it had just made by
  comparing the project's session list before and after the call, which ignored
  the sessions still being cloned — so with anything else in flight it returned
  an id belonging to a different caller. The consequences were quiet rather
  than loud: the new session was recorded as human-created, so it did not count
  against the dispatch cap and could not be discarded through the MCP tools,
  and the keystrokes meant to submit its prompt went to another session's
  terminal instead. Creation now reports the id it actually minted.
- `settings.json` can no longer be left truncated by a crash. It was written by
  emptying the file and then writing over it, so losing power or filling the
  disk in between left it half-written, and the next launch fell back to
  defaults — taking the project list, the agent configuration, the sync
  settings and the dispatch limits with it. It is now written to a temporary
  file and moved into place, the way `state.json` always has been, so either
  the new settings are complete on disk or the old ones are untouched.
- Allele no longer leaks processes. Every notification sound, system
  notification and hand-off to `open` was spawned and then forgotten, and Rust
  does not clean up a child process you stop holding onto — so each one stayed
  in the process table as a zombie until the app quit. One long-running machine
  had accumulated 3,351 of them. They are now waited on, and a test asserts it
  stays that way.
- Clicks in the sidebar no longer reach the terminal underneath. A mouse
  release was forwarded to the Claude Code TUI even when the press it belonged
  to had landed on the sidebar, so selecting a session could also trigger
  whatever sat under the cursor in the terminal. A release is now forwarded
  only when its matching press was.

### Security
- Session event files and prompt sidecars are no longer world-readable. Every
  session's opening prompt is written to `~/.allele/events`, and those are the
  briefs sessions are dispatched with, so they routinely carry whatever context
  you gave them; the event streams beside them record tool names and input
  summaries. Both were readable by any process running as you, in a directory
  that was itself listable, and were kept for the life of the session. The
  directory is now created private, new files are written private, and a sweep
  at startup tightens whatever an existing install has already accumulated —
  on the machine this was found on, four months of briefs.

## [0.4.0] - 2026-08-30

### Added
- `script/cut-release.sh` automates the release prep from `RELEASING.md`: it bumps
  `Cargo.toml`, `Cargo.lock` and `Info.plist` together, rolls `[Unreleased]` into a
  dated changelog section, refreshes the compare links and commits — with `--dry-run`,
  `--pr` and `--tag` modes, and guards for a dirty tree, a stale `master`, an existing
  tag, an empty `[Unreleased]`, and a tag that disagrees with `Cargo.toml`.

## [0.3.0] - 2026-08-30

Project-scoped environments, an isolated data root for testing Allele in Allele, and
a leaner default for MCP-dispatched sessions.

### Added
- Projects can declare their own environment. `env` sets literal variables and
  `path_prepend` pushes directories onto the front of `PATH`, and both reach
  every process a session spawns — the agent PTY, each drawer terminal, and the
  `startup`/`shutdown` hooks — including sessions created with orchestration
  disabled. This lets two sessions running at the same time use different
  toolchain versions, which a machine-global switch like `brew link` cannot do.
  See `docs/projects-and-sessions.md` for the one caveat about rc files.
  Both are editable from the project settings pane, alongside the existing
  terminals and startup/shutdown fields.
- Allele can run against an isolated data root, so it can be tested in Allele
  without a second instance sharing `state.json`, the workspaces root, settings,
  hooks or the MCP control socket with the live one. `--sandbox` uses
  `~/.allele-sandbox` and scaffolds a throwaway git project to open sessions
  against; `--home <dir>` (or `ALLELE_HOME`) picks any root. A redirected
  instance is marked SANDBOX in its title bar and sidebar. Data owned by other
  tools — `~/.claude`, agent binaries — is never redirected, so a sandbox drives
  your real agent against throwaway projects.
- "Skip startup procedures" on the New Session dialog — creates a session with its own
  workspace clone and branch but runs none of the project's orchestration: no startup
  command, no drawer terminals, no preview, and no shutdown command when it closes. For
  asking a question or doing a short investigation in a project without spinning up its
  dev servers. The choice persists across suspend/resume and can be changed later from
  Edit Session.
- Sidebar "active only" view (⌘⇧E, or the funnel button in the sidebar header):
  hides sessions with no live agent — suspended and ended — along with any project
  left with nothing to show, so a tree of dozens of parked sessions collapses to
  just the work in flight. Nothing is deleted; toggling back restores the full tree.
- "Delete all" on the sidebar ARCHIVES header — clears every archived session in a
  project in one confirmed step, instead of one ✕-and-confirm per row. Hover-revealed,
  and gated by the same inline prompt as a single delete.
- The transcript now surfaces session events it previously ignored, as compact
  one-line notices: a pull request opened, an artifact published, a file edited
  outside Claude, a plan accepted, a queued message, and hook errors.

### Changed
- Sessions dispatched over the MCP (`allele_sessions_create`) now run **none** of the
  project's orchestration by default, where they previously ran its `startup` command.
  A worker clones a workspace, does one job and is discarded, and most never touch the
  project's services — they run the test binary directly, or against SQLite — so
  provisioning a database, a server and a bundler on every dispatch was a cost paid by
  all of them to be used by few. A dispatcher whose work does need them now says so:
  `orchestration: "startup_only"` for the startup command without the drawer terminals,
  `"full"` for the whole setup. The New Session dialog is unaffected — a human still
  gets the project's full setup unless they choose otherwise.

### Fixed
- A project's `allele.json` no longer silently discards `env` and `path_prepend`
  configured in the settings pane. Presence of the file used to switch the whole
  environment over to it, so a file pinning only terminals left the settings-pane
  values written to disk, shown in the UI, and never applied. Each field now
  falls back on its own, matching how the `agent` override already worked.
- Dispatched sessions can now reach the session that dispatched them. A session has
  two names — allele's label, which the sidebar and auto-naming both rewrite, and the
  Claude Code process name, fixed at spawn — and messaging resolves against the second.
  A worker handed the first found it resolved to nothing and stalled holding finished
  work. Allele now derives a durable `uds:` address from each session's agent process,
  injects the dispatcher's address into the worker's first prompt automatically, and
  reports a `reply_to` for every session from `sessions_list`, `sessions_status` and
  `sessions_create`. Renaming a session no longer affects messaging, and a worker with
  no reachable dispatcher is told so up front instead of discovering it at send time.
- Archive delete confirmations no longer survive a project reorder or removal. An armed
  prompt carries a project index, so it could reappear against a different project's
  archives once the indices shifted underneath it.
- Naming an existing branch in "New session with details" no longer silently starts
  the session on a stale copy of it. Because a workspace is an APFS clone of the
  source repo, every branch you have ever checked out there already exists locally,
  so the old local-first lookup always won and the remote was never consulted —
  which meant long-lived rebased or PR-stacked branches quietly began from an
  out-of-date base. Branch resolution is now remote-first: it always fetches, then
  moves the workspace's copy of the branch onto the remote tip. The `origin/` prefix
  is now optional (`origin/feature/x` and `feature/x` are the same request), and the
  remote is taken from the project's configured remote rather than assuming `origin`.
  If the branch can't be confirmed up to date — unreachable remote, or uncommitted
  changes in the source repo blocking the checkout — the session is refused with an
  explanation instead of quietly starting from the wrong base.
- The transcript no longer fills with `⚠ unsupported event` JSON dumps. Claude Code
  writes a lot of session bookkeeping — titles, modes, agent names, file-history
  backups, context plumbing — interleaved with the conversation, and every line the
  parser didn't model was rendered raw. On a real corpus that was roughly 40% of the
  transcript. Those types are now modelled and skipped, and any *future* event type
  Claude Code introduces is recorded without being rendered, so the reading view
  degrades quietly instead of filling with JSON. Nothing is lost: the session ledger
  still retains every original line verbatim.
- Settings sections scroll vertically. Projects, Sessions, Naming, Editor, Browser and
  Appearance all clipped their lower content in a short window, with no way to reach it
  but resizing the window.
- New sessions no longer fail with `Failed to create PTY: Too many open files
  (os error 24)` once a project has many sessions open. macOS gives apps launched
  from Finder/Dock a soft file-descriptor limit of 256, which a few dozen sessions'
  worth of PTYs exhausts; Allele now raises its own limit at startup before
  anything spawns.

## [0.2.0] - 2026-07-25

The large batch of work merged after the 0.1.0 baseline.

### Added
- Native "Lab Instrument" UI refresh: transparent unified titlebar, SF Pro chrome,
  semantic design-token theming, sidebar vibrancy, SVG icon language, and purposeful
  motion (breathing status dots, animated toggles, modal/drawer entrances).
- Drag-and-drop reordering for projects and sessions in the sidebar.
- Right-click context menus for project headers, and a per-session git dirty indicator.
- Settings: branch/remote text inputs and a per-session merge-strategy override.
- Agent UI capture bridge — `Allele --capture-ui` writes a PNG + machine-readable
  UI context without macOS Screen Recording permission.
- Word/line keyboard navigation in session text-input modals.
- Restore button to reactivate a discarded/archived session.
- Agent event-integration adapter layer (adds OpenCode alongside Claude Code).
- Governance & release infrastructure: automated versioned macOS release pipeline,
  this changelog, and `RELEASING.md`.

### Fixed
- Login-shell `PATH` now adopted under launchd's bare environment.
- Metal window capture routed through Core Graphics.
- Interactive session-naming modal no longer fires twice.
- A user-chosen branch is no longer auto-renamed.
- Session tracking now follows Claude's session-id rotation on `/clear`.
- Context-menu dismissal and vibrancy-hole resize-handle fixes.
- Workspace dirty-status poller could write a `git status` result onto the wrong
  session when the session list changed while the check was in flight.
- Session header reported `0 changed` on a dirty workspace until the changes panel
  was opened, and its next-action label looked like a button but did nothing.
- Sidebar discard/delete confirmations overflowed the sidebar, putting their
  buttons out of reach.
- Settings window opened too small, and the Infrastructure section squashed the
  section list and search box; settings search now matches keywords, not just
  section labels.

### Changed
- Repository ownership moved to **Deverge Consulting Pty Ltd** (`devergehq/allele`);
  `LICENSE`, `NOTICE`, and `CLA.md` updated accordingly.

### Removed
- `ROADMAP.md` — the historical phase log is retired. The roadmap now lives in Linear
  (Deverge / DEV); a published, always-current roadmap page is planned.

## [0.1.0] - 2026-07-02

Initial pre-alpha baseline — the state of the project at PR #34, before the large
merge batch. Core proof-of-concept complete and runnable.

### Added
- GPUI (Metal) window with sidebar + main terminal area.
- Real PTY-backed terminal rendering via `alacritty_terminal` with a cell-accurate
  grid renderer (256-colour + truecolor, cursor shapes, selection, in-terminal search,
  URL detection, 10k-line scrollback).
- Embedded, unmodified `claude` CLI running in a real PTY with full output fidelity.
- Multi-session management with sidebar switching (Cmd+1-9) and 6 status states.
- Session persistence and cold resume across restarts via `claude --resume`.
- APFS `clonefile(2)` copy-on-write workspaces with auto-trust in `~/.claude.json`,
  trash system with 14-day TTL, and orphan sweep.
- Claude Code hook integration for attention routing.
- Git plumbing for session branches, auto-commit, archive refs, and an archive
  browser with merge/delete actions.
- Per-session drawer terminal panel and auto-naming of sessions from the first prompt.

[Unreleased]: https://github.com/devergehq/allele/compare/v0.35.0...HEAD
[0.35.0]: https://github.com/devergehq/allele/compare/v0.34.0...v0.35.0
[0.34.0]: https://github.com/devergehq/allele/compare/v0.33.1...v0.34.0
[0.33.1]: https://github.com/devergehq/allele/compare/v0.33.0...v0.33.1
[0.33.0]: https://github.com/devergehq/allele/compare/v0.32.0...v0.33.0
[0.32.0]: https://github.com/devergehq/allele/compare/v0.31.0...v0.32.0
[0.31.0]: https://github.com/devergehq/allele/compare/v0.30.0...v0.31.0
[0.30.0]: https://github.com/devergehq/allele/compare/v0.29.0...v0.30.0
[0.29.0]: https://github.com/devergehq/allele/compare/v0.28.0...v0.29.0
[0.28.0]: https://github.com/devergehq/allele/compare/v0.27.0...v0.28.0
[0.27.0]: https://github.com/devergehq/allele/compare/v0.26.0...v0.27.0
[0.26.0]: https://github.com/devergehq/allele/compare/v0.25.0...v0.26.0
[0.25.0]: https://github.com/devergehq/allele/compare/v0.24.0...v0.25.0
[0.24.0]: https://github.com/devergehq/allele/compare/v0.23.0...v0.24.0
[0.23.0]: https://github.com/devergehq/allele/compare/v0.22.0...v0.23.0
[0.22.0]: https://github.com/devergehq/allele/compare/v0.21.0...v0.22.0
[0.21.0]: https://github.com/devergehq/allele/compare/v0.20.0...v0.21.0
[0.20.0]: https://github.com/devergehq/allele/compare/v0.19.0...v0.20.0
[0.19.0]: https://github.com/devergehq/allele/compare/v0.18.0...v0.19.0
[0.18.0]: https://github.com/devergehq/allele/compare/v0.17.0...v0.18.0
[0.17.0]: https://github.com/devergehq/allele/compare/v0.16.0...v0.17.0
[0.16.0]: https://github.com/devergehq/allele/compare/v0.15.0...v0.16.0
[0.15.0]: https://github.com/devergehq/allele/compare/v0.14.1...v0.15.0
[0.14.1]: https://github.com/devergehq/allele/compare/v0.14.0...v0.14.1
[0.14.0]: https://github.com/devergehq/allele/compare/v0.13.4...v0.14.0
[0.13.4]: https://github.com/devergehq/allele/compare/v0.13.2...v0.13.4
[0.13.3]: https://github.com/devergehq/allele/compare/v0.13.2...840c87a
[0.13.2]: https://github.com/devergehq/allele/compare/v0.13.1...v0.13.2
[0.13.1]: https://github.com/devergehq/allele/compare/v0.13.0...v0.13.1
[0.13.0]: https://github.com/devergehq/allele/compare/v0.12.2...v0.13.0
[0.12.2]: https://github.com/devergehq/allele/compare/v0.12.1...v0.12.2
[0.12.1]: https://github.com/devergehq/allele/compare/v0.12.0...v0.12.1
[0.12.0]: https://github.com/devergehq/allele/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/devergehq/allele/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/devergehq/allele/compare/v0.9.0...v0.10.0
[0.9.0]: https://github.com/devergehq/allele/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/devergehq/allele/compare/v0.7.2...v0.8.0
[0.7.2]: https://github.com/devergehq/allele/compare/v0.7.1...v0.7.2
[0.7.1]: https://github.com/devergehq/allele/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/devergehq/allele/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/devergehq/allele/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/devergehq/allele/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/devergehq/allele/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/devergehq/allele/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/devergehq/allele/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/devergehq/allele/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/devergehq/allele/releases/tag/v0.1.0
