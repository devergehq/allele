//! Choose the Mac for a new session: `machine: "auto"` (DEV-2200).
//!
//! ```text
//!   every Mac's offer ─► leave out ─► the one with most room ─► ready check ─► start
//!    at once, 5 s         refuses,     least busy, counting     failed? the     there, or
//!                         no room      what is on its way       next Mac        here
//! ```
//!
//! **What isn't known never leaves a Mac out**, it only puts it further back.
//!
//! Once a Mac is chosen it is as if the agent had named it: a start that fails
//! there doesn't move to another one.

use std::cell::Cell;
use std::cmp::Ordering;
use std::future::Future;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gpui::{AsyncApp, Global};

use super::start::{self, Order};
use super::{app, route, Offer};
use crate::app_services::AppServices;
use crate::dispatch;
use crate::dispatch::protocol::{CreateRequest, ErrorCode, Machine, Request, Response};
use crate::platform::Memory;
use crate::ready::Readiness;
use crate::remote::follow::CallError;
use crate::remote::peers::TrustedPeer;
use crate::remote::PeerId;

/// What an agent gives as `machine`.
pub(super) const AUTO: &str = "auto";

const GB: u64 = 1_000_000_000;

/// A Mac with less free is used only when no other can take the session.
const LITTLE_DISK: u64 = 50 * GB;

/// A Mac with less free is never used.
const NO_DISK: u64 = 10 * GB;

/// A project's ready check counts for this long.
const CHECK_COUNTS: Duration = Duration::from_secs(60 * 60);

/// How long the ready checks of one choice may take together. Two that hang
/// fit in.
pub(super) const CHECKS_LIMIT: Duration = Duration::from_secs(150);

/// How long a create may be on its way before its Mac counts it itself.
const ON_ITS_WAY: Duration = Duration::from_secs(2);

/// The longest that offers are in use: until they are all there, and then while
/// Macs are checked.
const OFFERS_LAST: Duration = super::ANSWER_LIMIT
    .saturating_add(CHECKS_LIMIT)
    .saturating_add(ON_ITS_WAY);

/// A Mac that was asked.
pub(super) struct Mac {
    /// `None` for this one.
    pub(super) peer: Option<TrustedPeer>,
    pub(super) machine: Machine,
}

impl Mac {
    fn id(&self) -> Option<PeerId> {
        self.peer.as_ref().map(|p| p.id)
    }

    fn name(&self) -> &str {
        match self.peer {
            Some(_) => &self.machine.name,
            None => "this Mac",
        }
    }

    /// "Desk has uncommitted changes in the project".
    fn says(&self, what: &str) -> String {
        // That it gave no answer already comes with its name.
        if what.starts_with(self.name()) {
            what.to_string()
        } else {
            format!("{} {what}", self.name())
        }
    }

    /// Why it can't be chosen, whatever the others say.
    fn objection(&self) -> Option<String> {
        if let Some(refusal) = &self.machine.refusal {
            return Some(self.says(refusal));
        }
        let Some(offer) = &self.machine.offer else {
            return Some(self.says("gave no answer"));
        };
        if offer.vitals.memory == Some(Memory::Critical) {
            return Some(self.says("has almost no memory left"));
        }
        let free = offer.vitals.free_disk.filter(|free| *free < NO_DISK)?;
        Some(self.says(&format!("has only {} GB of disk free", free / GB)))
    }

    /// How it compares, with `coming` sessions on their way to it.
    fn rank(&self, coming: usize) -> Rank {
        let offer = self.machine.offer.as_deref();
        let vitals = offer.map(|o| &o.vitals);
        let busy = vitals.and_then(|v| v.busy_percent);
        let cores = vitals.and_then(|v| v.cores).filter(|cores| *cores > 0);
        let started = offer.map_or(0, |o| o.started_lately) + coming;
        Rank {
            little_disk: vitals
                .and_then(|v| v.free_disk)
                .is_none_or(|free| free < LITTLE_DISK),
            unchecked: offer.is_none_or(|o| o.unchecked),
            unmeasured: busy.is_none() || cores.is_none(),
            // A session that has just started doesn't show in the measurement
            // yet. It counts as one core.
            load: f64::from(busy.unwrap_or(0)) + 100.0 * started as f64 / cores.unwrap_or(1) as f64,
            elsewhere: self.peer.is_some(),
        }
    }

    /// "Desk: 20 % of the processor in use, 1 session started lately".
    fn facts(&self, coming: usize) -> String {
        let offer = self.machine.offer.as_deref();
        let vitals = offer.map(|o| &o.vitals);
        let mut facts = vec![match vitals.and_then(|v| v.busy_percent) {
            Some(busy) => format!("{busy} % of the processor in use"),
            None => "how busy it is isn't known".to_string(),
        }];
        match offer.map_or(0, |o| o.started_lately) + coming {
            0 => {}
            1 => facts.push("1 session started lately".into()),
            n => facts.push(format!("{n} sessions started lately")),
        }
        match vitals.and_then(|v| v.free_disk) {
            Some(free) if free < LITTLE_DISK => {
                facts.push(format!("only {} GB of disk free", free / GB));
            }
            _ => {}
        }
        format!("{}: {}", self.name(), facts.join(", "))
    }

    /// For the log. The load is there to compare with, not to choose by.
    fn log(&self) {
        let vitals = self.machine.offer.as_ref().map(|o| &o.vitals);
        tracing::info!(
            "runner: auto: {}, load {:?} on {:?} cores, memory {:?}, disk {:?}, refuses: {:?}",
            self.facts(0),
            vitals.and_then(|v| v.load),
            vitals.and_then(|v| v.cores),
            vitals.and_then(|v| v.memory),
            vitals.and_then(|v| v.free_disk),
            self.objection(),
        );
    }
}

/// The smallest has the most room. The fields decide in this order.
#[derive(Debug, PartialEq)]
struct Rank {
    /// Less than [`LITTLE_DISK`], or not known.
    little_disk: bool,
    unchecked: bool,
    unmeasured: bool,
    /// Percent of the processor.
    load: f64,
    /// This Mac wins a tie.
    elsewhere: bool,
}

impl Rank {
    fn compare(&self, other: &Self) -> Ordering {
        let flags = |r: &Self| (r.little_disk, r.unchecked, r.unmeasured);
        flags(self)
            .cmp(&flags(other))
            .then(self.load.total_cmp(&other.load))
            .then(self.elsewhere.cmp(&other.elsewhere))
    }
}

/// The sessions on their way to a Mac that it can't have counted yet, so that
/// several choices at the same moment don't all take the same one.
#[derive(Clone, Default)]
pub(super) struct Coming(Arc<Mutex<Vec<Ticket>>>);

impl Global for Coming {}

struct Ticket {
    id: u64,
    mac: Option<PeerId>,
    /// When the Mac was asked to start it. `None` while it is being checked.
    sent: Option<Instant>,
}

/// The Mac that was picked.
struct Pick {
    at: usize,
    ticket: u64,
    /// How many were on their way to each.
    coming: Vec<usize>,
}

impl Coming {
    fn lock(&self) -> MutexGuard<'_, Vec<Ticket>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Pick the best of `macs`, whose offers were asked for at `asked`. Looking
    /// and noting are one step.
    fn pick(&self, macs: &[Mac], asked: Instant) -> Option<Pick> {
        let mut tickets = self.lock();
        tickets.retain(|t| t.sent.is_none_or(|sent| sent.elapsed() <= OFFERS_LAST));
        let coming: Vec<usize> = macs
            .iter()
            .map(|mac| {
                let unseen = |t: &&Ticket| t.sent.is_none_or(|sent| sent + ON_ITS_WAY >= asked);
                let its = tickets.iter().filter(|t| t.mac == mac.id());
                its.filter(unseen).count()
            })
            .collect();
        let ranks: Vec<Rank> = macs.iter().zip(&coming).map(|(m, n)| m.rank(*n)).collect();
        let at = (0..macs.len()).min_by(|a, b| ranks[*a].compare(&ranks[*b]))?;
        let ticket = tickets.iter().map(|t| t.id + 1).max().unwrap_or(0);
        tickets.push(Ticket {
            id: ticket,
            mac: macs[at].id(),
            sent: None,
        });
        Some(Pick { at, ticket, coming })
    }

    fn sent(&self, ticket: u64) {
        if let Some(t) = self.lock().iter_mut().find(|t| t.id == ticket) {
            t.sent = Some(Instant::now());
        }
    }

    /// Nothing was sent, or will be. Only for a ticket that wasn't
    /// [`sent`](Self::sent): one that was goes by itself, and its id with it.
    fn cancel(&self, ticket: u64) {
        self.lock().retain(|t| t.id != ticket);
    }
}

struct Choice {
    mac: Mac,
    ticket: u64,
    /// For the agent, the log and the sidebar.
    why: String,
}

/// The Mac with the most room whose project is ready, or why each can't be it.
/// `check` says why a project isn't ready.
async fn choose<F>(
    macs: Vec<Mac>,
    asked: Instant,
    coming: &Coming,
    check: impl Fn(&Mac) -> F,
) -> Result<Choice, Vec<String>>
where
    F: Future<Output = Result<(), String>>,
{
    let (mut left, mut out) = (Vec::new(), Vec::new());
    for mac in macs {
        match mac.objection() {
            Some(why) => out.push(why),
            None => left.push(mac),
        }
    }
    while let Some(pick) = coming.pick(&left, asked) {
        let checked = check(&left[pick.at]).await;
        let facts: Vec<String> = left
            .iter()
            .zip(&pick.coming)
            .map(|(mac, n)| mac.facts(*n))
            .collect();
        let mac = left.remove(pick.at);
        match checked {
            Ok(()) => {
                return Ok(Choice {
                    why: reason(pick.at, facts, &out),
                    mac,
                    ticket: pick.ticket,
                })
            }
            Err(why) => {
                coming.cancel(pick.ticket);
                out.push(mac.says(&why));
            }
        }
    }
    Err(out)
}

/// "Allele chose Desk: 20 % of the processor in use. The others: this Mac: …".
fn reason(at: usize, mut facts: Vec<String>, out: &[String]) -> String {
    let its = facts.remove(at);
    let mut text = format!("Allele chose {its}");
    if !facts.is_empty() {
        text += &format!(". The others: {}", facts.join("; "));
    } else if out.is_empty() {
        text += ". There was no other Mac to ask";
    }
    if !out.is_empty() {
        text += &format!(". Left out: {}", out.join("; "));
    }
    text
}

/// What the last check found, if it still counts.
fn last_check(offer: &Offer) -> Option<Result<(), String>> {
    let age = Duration::from_secs(offer.checked_secs_ago?);
    let found = offer.readiness.as_ref().filter(|_| age < CHECK_COUNTS)?;
    let ago = match age.as_secs() / 60 {
        0 => "just now".to_string(),
        minutes => format!("{minutes} min ago"),
    };
    // The agent can't ask for a new check, so it has to know who can.
    Some(ready(Some(found)).map_err(|why| {
        format!("{why} (checked {ago}, and \u{201c}Check if Ready\u{201d} there checks again)")
    }))
}

/// A project without a check is ready.
fn ready(found: Option<&Readiness>) -> Result<(), String> {
    match found.and_then(Readiness::problem) {
        None => Ok(()),
        Some(why) => Err(format!("isn't ready for this project: {why}")),
    }
}

/// Whether the project is ready on a Mac. If that isn't known, it is checked
/// there, for as long as is `left`.
async fn is_ready(
    peer: Option<TrustedPeer>,
    offer: Option<Box<Offer>>,
    left: Duration,
    cx: AsyncApp,
) -> Result<(), String> {
    let offer = offer.ok_or("gave no answer")?;
    if let Some(known) = last_check(&offer) {
        return known;
    }
    if left.is_zero() {
        return Err("wasn't checked, because the other checks took too long".into());
    }
    let limit = cx.background_executor().timer(left);
    let found = app::within(check(peer, offer, cx), limit).await;
    found.unwrap_or_else(|| Err("took too long to say whether it is ready".into()))
}

async fn check(peer: Option<TrustedPeer>, offer: Box<Offer>, cx: AsyncApp) -> Result<(), String> {
    let project = offer.project.ok_or("doesn't have this project")?;
    let failed = |why: String| format!("couldn't check whether it is ready: {why}");
    let Some(peer) = peer else {
        let Some(asked) = cx.update(|cx| crate::ready::app::ask(&project, cx)) else {
            return Err(failed("Allele is still starting".into()));
        };
        let found = asked.answer().await.map_err(failed)?;
        return ready(found.as_ref());
    };
    let Some(remote) = cx.update(|cx| cx.try_global::<AppServices>().map(|s| s.remote.clone()))
    else {
        return Err(failed("Allele is still starting".into()));
    };
    match route::ask(&remote, peer.id, Request::ProjectsCheck { project }).await {
        Ok(Response::ProjectChecked { readiness }) => ready(readiness.as_ref()),
        Ok(Response::Error { message, .. }) => Err(failed(message)),
        Ok(_) => Err(failed("it gave an answer to another question".into())),
        Err(e) => Err(failed(format!("it {e}"))),
    }
}

/// Start what `request` asks for on the Mac with the most room.
pub(super) fn forward(request: CreateRequest, reply: Sender<Response>, cx: &mut AsyncApp) {
    cx.spawn(async move |cx| {
        let answer = run(request, cx).await;
        // A client that hung up is normal, not an error.
        let _ = reply.send(answer);
    })
    .detach();
}

async fn run(mut request: CreateRequest, cx: &mut AsyncApp) -> Response {
    let (job, coming) = cx.update(|cx| {
        let job = start::job(&request, cx);
        (job, cx.default_global::<Coming>().clone())
    });
    let asked = Instant::now();
    let caller = request.caller_session_id.as_deref();
    let macs = start::survey(&job.project, caller, cx).await;
    macs.iter().for_each(Mac::log);

    let app = cx.clone();
    let until = Instant::now() + CHECKS_LIMIT;
    let choice = choose(macs, asked, &coming, |mac| {
        let left = until.saturating_duration_since(Instant::now());
        let (peer, offer) = (mac.peer.clone(), mac.machine.offer.clone());
        is_ready(peer, offer, left, app.clone())
    });
    let Choice { mac, ticket, why } = match choice.await {
        Ok(choice) => choice,
        Err(reasons) => {
            let message = format!(
                "No Mac can take this session now: {}. Nothing was started",
                reasons.join("; ")
            );
            tracing::info!("runner: auto: {message}");
            return Response::Error {
                code: ErrorCode::MachineRefused,
                message,
            };
        }
    };
    tracing::info!("runner: auto: {why}");
    let Some(peer) = mac.peer else {
        coming.sent(ticket);
        request.machine = None;
        let mut answer = dispatch::create_here(request, cx).await;
        if let Response::Created { session } = &mut answer {
            session.chosen_because = Some(why);
        }
        return answer;
    };
    let Some(remote) = cx.update(|cx| cx.try_global::<AppServices>().map(|s| s.remote.clone()))
    else {
        coming.cancel(ticket);
        return Response::Error {
            code: ErrorCode::Internal,
            message: "Allele is shutting down. Nothing was started".into(),
        };
    };
    let id = peer.id;
    let order = Order {
        peer,
        job,
        why: Some(why),
    };
    start_there(order, ticket, &coming, |op| route::ask(&remote, id, op), cx).await
}

/// [`start::carry_out`], with the ticket counting until the create leaves: that
/// Mac is asked again first, and can be slow to answer.
async fn start_there<F>(
    order: Order,
    ticket: u64,
    coming: &Coming,
    ask: impl Fn(Request) -> F,
    cx: &mut AsyncApp,
) -> Response
where
    F: Future<Output = Result<Response, CallError>>,
{
    let left = Cell::new(false);
    let ask = |op| {
        if matches!(op, Request::SessionsCreate(_)) {
            coming.sent(ticket);
            left.set(true);
        }
        ask(op)
    };
    let answer = start::carry_out(order, ask, cx).await;
    if !left.get() {
        coming.cancel(ticket);
    }
    answer
}

#[path = "auto_tests.rs"]
mod tests;
