//! Long-lived polling tasks started once at launch (DEV-624).
//!
//! Extracted verbatim from `fn main()`, which had grown to 1,088 lines. These
//! four tasks run for the life of the app and share one shape: a timer, a read
//! of something outside the process, and a fold of the result into `AppState`
//! on the foreground thread.
//!
//! Every filesystem read here belongs on the background executor — the
//! foreground scans these replaced were what froze the UI during a dispatch
//! (DEV-602, DEV-609).

use std::collections::HashMap;

use gpui::{App, Context, EntityId, WeakEntity};

use crate::app_state::AppState;
use crate::session::rest;
use crate::transcript::session_is_resumable;
use crate::{debug_capture, git, hooks, interrupted};

/// Start what polls on behalf of the whole process. Called once, from
/// `app_services::start`, before any window opens (DEV-1506). These run at
/// `App` scope, so they outlive any one window, and reach the windows through
/// `crate::open_windows`.
pub(crate) fn spawn_app(cx: &mut App) {
    // Paired Macs' sessions waiting for the user: notify and redraw (DEV-1164).
    crate::remote_attention::spawn(cx);
    // Announce pairing requests while Settings is closed (DEV-1188).
    crate::pairing_alert::spawn_watcher(cx);
    // Check GitHub Releases, stage updates, install on quit (DEV-1494).
    crate::update::spawn(cx);
    // Hold off idle sleep while any session is working (DEV-1156).
    crate::session::keep_awake::spawn(cx);
    // Expire stale questions and send answers to sessions gone idle (DEV-1267).
    crate::decisions::spawn_sweeper(cx);
    spawn_hook_events(cx);
}

/// The hook-event watcher: reads `~/.allele/events/*.jsonl` every 250ms and
/// hands each new event to the window holding its session.
///
/// One per process, because reading an event consumes it: two watchers would
/// each see half of them (DEV-1506).
fn spawn_hook_events(cx: &mut App) {
    // Fast-forward existing files so we don't flood the user with
    // pre-existing events from a previous app session.
    cx.spawn(async move |cx| {
        let mut watcher = hooks::EventWatcher::new();
        // One per window, keyed by its `AppState`: each remembers how far it
        // has read its own running sessions' transcripts.
        let mut interrupts: HashMap<EntityId, interrupted::InterruptWatcher> = HashMap::new();
        watcher.initialize_offsets();

        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(250))
                .await;

            let windows = cx.update(crate::open_windows::states);
            interrupts.retain(|id, _| windows.iter().any(|w| w.entity_id() == *id));

            // Claude Code emits no hook when a turn is
            // interrupted, so this is the only way a session
            // leaves `Running` after one. See DEV-432.
            for window in &windows {
                let w = interrupts.entry(window.entity_id()).or_default();
                interrupted::poll_once(w, window, cx).await;
            }

            // Which ids may own a file in the events dir, across every
            // window. Read on the foreground because it walks AppState, but
            // it touches no disk — the pruning it feeds does, and that
            // happens below, off-thread.
            let mut live = std::collections::HashSet::new();
            let mut away_pending = Vec::new();
            for window in &windows {
                if let Ok((ids, away)) =
                    window.read_with(cx, |this, _cx| (this.live_event_ids(), this.away_pending()))
                {
                    live.extend(ids);
                    if away {
                        away_pending.push(window.clone());
                    }
                }
            }

            // Scanning the events directory is filesystem work
            // — a read_dir plus an open and fstat per file,
            // four times a second, over a directory nothing
            // ever pruned (830 files / 133MB when this was
            // found). Only folding the events into AppState
            // needs the foreground, so the scan moves off it,
            // mirroring `interrupted::poll_once` above, and
            // takes the prune with it. See DEV-602.
            //
            // With no window open nothing is live, so nothing is pruned
            // either: the last window closing must not empty the directory.
            let prune = !windows.is_empty();
            let (returned, events) = cx
                .background_executor()
                .spawn({
                    let mut w = std::mem::take(&mut watcher);
                    async move {
                        let events = w.poll();
                        if prune {
                            w.maybe_prune(&live);
                        }
                        (w, events)
                    }
                })
                .await;
            watcher = returned;

            if events.is_empty() && away_pending.is_empty() {
                continue;
            }

            // Each event goes to the window that claims it: the one holding
            // its session, or (after a `/clear`) the one with a session in its
            // working directory. Windows that got events publish and drain.
            let mut touched: Vec<WeakEntity<AppState>> = away_pending;
            for event in events {
                let owner = windows.iter().find(|w| {
                    w.read_with(cx, |this, _cx| this.claims_hook_event(&event))
                        .unwrap_or(false)
                });
                let Some(owner) = owner else {
                    tracing::warn!(
                        "hook-event: no open window holds {:?} kind={:?} cwd={:?}",
                        event.session_id,
                        event.kind,
                        event.cwd
                    );
                    continue;
                };
                let _ = owner.update(cx, |this: &mut AppState, cx| {
                    this.apply_hook_event(event, cx);
                });
                if !touched.iter().any(|t| t.entity_id() == owner.entity_id()) {
                    touched.push(owner.clone());
                }
            }
            for window in touched {
                let _ = window.update(cx, |this: &mut AppState, cx| {
                    // Status changes already publish through
                    // `mark_state_dirty`; this catches the rest (an attention
                    // kind changing while the status holds) on the same tick.
                    this.publish_status_feed();
                    // After the events, so a queued Away sees this tick's
                    // status. Covers interrupted turns too: `poll_once` above
                    // has already moved those out of `Running` (DEV-1157).
                    this.drain_away_queue(cx);
                });
            }
        }
    })
    .detach();
}

/// Start one window's pollers. Called as each workspace window is built.
pub(crate) fn spawn_window(cx: &mut Context<AppState>) {
    spawn_viewers_redraw(cx);
    // Local tab-usage counters: sample and periodically persist (DEV-1265).
    crate::usage::spawn_poller(cx);
    // Reload settings.json when something other than Allele edits it (DEV-1278).
    crate::settings_reload::spawn(cx);

    // Git workspace-status poller (DEV-9). Every 15s, run a
    // porcelain status for the *active* session's clone on the
    // background executor and update its changed count. It
    // polled every clone and fed a per-session dirty dot until
    // DEV-684; see the note at the collection site below.
    cx.spawn(async move |this, cx| {
        // The first pass runs immediately. `Session::resumable`
        // starts as `None`, and a rehydrated session's Resume
        // affordance should not be missing for the first 15
        // seconds after launch (DEV-602).
        let mut interval = std::time::Duration::ZERO;
        loop {
            cx.background_executor().timer(interval).await;
            interval = std::time::Duration::from_secs(15);

            // Collect clone paths, not (p_idx, s_idx). The
            // status runs across an await during which the
            // user can reorder or remove sessions, which would
            // land a result on the wrong session's row.
            let Ok((targets, resumable_targets, verdict_jobs)) =
                this.update(cx, |this: &mut AppState, cx| {
                    // Idle-drawer parking rides this tick rather than
                    // adding a loop of its own: the threshold is
                    // minutes, so 15s is ample resolution, and one
                    // timer is one thing to reason about (DEV-445).
                    this.reap_idle_drawers(cx);

                    // Only the session the user is actually looking at (DEV-684).
                    //
                    // This used to be every clone with a `clone_path`. On a tree of
                    // 83 clones that measured 153s per pass against a nominal 15s
                    // interval — a 91% duty cycle, permanently, whether or not any
                    // session was active. The cost scaled with the number of
                    // registered clones, not with anything the user was doing.
                    //
                    // Nothing needs the breadth any more: the dirty dot that wanted
                    // a flag per session went with it (decided as DEV-686 D2,
                    // removed here in DEV-684), and the only
                    // remaining consumer is the active session's "{n} changed"
                    // header. The changes drawer folds its own observation back via
                    // `record_workspace_change_count`, so this tick only covers the
                    // case where the drawer was never opened.
                    let t: Vec<_> = this
                        .active_session()
                        .and_then(|s| s.clone_path.clone())
                        .into_iter()
                        .collect();
                    // Loss verdicts (DEV-1260) ride the same tick: only idle
                    // sessions without a verdict for their current `last_active`
                    // are listed, so once the sidebar has settled this is empty
                    // and costs no git at all.
                    (t, this.resumable_targets(), this.loss_verdict_jobs())
                })
            else {
                break; // AppState dropped — app is exiting
            };
            if targets.is_empty() && resumable_targets.is_empty() && verdict_jobs.is_empty() {
                continue;
            }

            // Resumability rides this tick for the same reason
            // idle-drawer parking does. Both are filesystem
            // work — one porcelain status for the active
            // session, and per session a stat plus a scan of
            // ~/.claude/projects — so they share one timer and
            // one background hop rather than each growing a
            // loop of their own.
            let (results, resumable, verdicts) = cx
                .background_executor()
                .spawn(async move {
                    let results = targets
                        .into_iter()
                        .map(|cp| {
                            let count = git::working_tree_change_count(&cp);
                            (cp, count)
                        })
                        .collect::<Vec<_>>();
                    let resumable = resumable_targets
                        .into_iter()
                        .map(|(id, clone_path)| {
                            let ok = session_is_resumable(clone_path.as_deref(), &id);
                            (id, ok)
                        })
                        .collect::<Vec<_>>();
                    let verdicts = verdict_jobs
                        .into_iter()
                        .map(|job| {
                            let verdict = rest::compute(&job);
                            (job, verdict)
                        })
                        .collect::<Vec<_>>();
                    (results, resumable, verdicts)
                })
                .await;

            if this
                .update(cx, |this: &mut AppState, cx| {
                    let mut changed = false;
                    for (repo, count) in results {
                        let current = this
                            .projects
                            .iter()
                            .flat_map(|p| p.sessions.iter())
                            .find(|s| s.clone_path.as_deref() == Some(&*repo))
                            .map(|s| s.git_dirty_count);
                        if current != Some(count) {
                            this.record_workspace_change_count(&repo, count);
                            changed = true;
                        }
                    }
                    for (id, ok) in resumable {
                        if this.record_resumable(&id, ok) {
                            changed = true;
                        }
                    }
                    for (job, verdict) in verdicts {
                        // Stored against the `last_active` it was computed
                        // for: if the session woke up mid-pass, the entry is
                        // already stale and the next idle tick redoes it.
                        if this
                            .loss_verdicts
                            .store(&job.session_id, job.last_active, verdict)
                        {
                            changed = true;
                        }
                    }
                    if changed {
                        cx.notify();
                    }
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();

    // Agent-facing capture requests arrive through a tiny file
    // protocol so shell agents need no Accessibility permission.
    cx.spawn(async move |this, cx| loop {
        cx.background_executor()
            .timer(std::time::Duration::from_millis(250))
            .await;
        if !debug_capture::take_request() {
            continue;
        }
        if this
            .update(cx, |state: &mut AppState, cx| {
                state.capture_ui_requested = true;
                cx.notify();
            })
            .is_err()
        {
            break;
        }
    })
    .detach();

    // Redraw the MACHINES section (DEV-1163) when a paired host's feed
    // changes. Checked on a 1 s timer rather than awaited, so nothing here
    // depends on which executor drives the watch channel. While a host is
    // unreachable its "last seen 4m ago" ages, so it is redrawn every 30 s
    // even with no news.
    cx.spawn(async move |this, cx| {
        let Ok(mut host_changes) = this.update(cx, |state: &mut AppState, _| {
            state.remote.hosts().subscribe_changes()
        }) else {
            return;
        };
        const AGEING_REDRAW: std::time::Duration = std::time::Duration::from_secs(30);
        let mut last_redraw = std::time::Instant::now();
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(1))
                .await;
            let changed = host_changes.has_changed().unwrap_or(false);
            if changed {
                host_changes.borrow_and_update();
            }
            let redrew = this.update(cx, |state: &mut AppState, cx| {
                let ageing = last_redraw.elapsed() >= AGEING_REDRAW
                    && state.remote.hosts().any_unreachable();
                if changed || ageing {
                    cx.notify();
                    true
                } else {
                    false
                }
            });
            match redrew {
                Ok(true) => last_redraw = std::time::Instant::now(),
                Ok(false) => {}
                Err(_) => break,
            }
        }
    })
    .detach();

    // Rich Sidecar transcript tailer poll. Runs on a much
    // gentler cadence than the old 120ms spinner timer so
    // it doesn't drive full AppState re-renders that trigger
    // spurious terminal resizes and destroy scrollback.
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(500))
                .await;

            if this
                .update(cx, |state: &mut AppState, cx| {
                    // Drain the transcript tailer (if built) and
                    // feed events into the RichView. Runs
                    // regardless of which main tab is visible so
                    // the document stays current when the user
                    // flips to Transcript. No cx.notify() here —
                    // the RichView entity updates itself.
                    state.poll_transcript_tailer(cx);
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

/// Redraw when a paired Mac attaches to or detaches from a session, so the
/// tab's "<Machine> is viewing" chip (DEV-1166) appears and clears at once.
/// Waits on the viewers' change channel: no wakeups while nothing changes,
/// and unlike the render tick it runs while the display sleeps.
fn spawn_viewers_redraw(cx: &mut Context<AppState>) {
    cx.spawn(async move |this, cx| {
        let Ok(mut changes) = this.read_with(cx, |state, _| state.remote.viewers().subscribe())
        else {
            return;
        };
        while changes.changed().await.is_ok() {
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                break; // AppState dropped — app is exiting
            }
        }
    })
    .detach();
}
