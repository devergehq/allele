//! Which Mac Allele chooses, and what it says about that.
#![cfg(test)]

use std::cell::RefCell;
use std::future::ready as at_once;

use super::*;
use crate::remote::LocalIdentity;

/// A Mac with 8 cores, room on its disk, and the rest from `with`.
fn mac(name: &str, with: serde_json::Value) -> Mac {
    let mut offer = serde_json::json!({
        "project": "p",
        "agent_sessions": 0,
        "agent_limit": 20,
        "started_lately": 0,
        "cores": 8,
        "busy_percent": 30,
        "free_disk": 500 * GB,
    });
    let all = offer.as_object_mut().unwrap();
    all.extend(with.as_object().unwrap().clone());
    let offer: Offer = serde_json::from_value(offer).unwrap();
    let peer = (name != "this Mac")
        .then(|| TrustedPeer::newly_paired(LocalIdentity::ephemeral().id(), name));
    Mac {
        machine: Machine {
            name: name.into(),
            this_mac: peer.is_none(),
            refusal: offer.refusal.clone(),
            offer: Some(Box::new(offer)),
            ..Machine::default()
        },
        peer,
    }
}

macro_rules! mac {
    ($name:expr $(, $key:ident: $value:expr)*) => {
        mac($name, serde_json::json!({ $(stringify!($key): $value),* }))
    };
}

async fn chosen(macs: Vec<Mac>) -> Result<Choice, Vec<String>> {
    let always = |_: &Mac| at_once(Ok(()));
    choose(macs, Instant::now(), &Coming::default(), always).await
}

async fn winner(macs: Vec<Mac>) -> String {
    match chosen(macs).await {
        Ok(choice) => choice.mac.name().to_string(),
        Err(out) => panic!("{out:?}"),
    }
}

async fn left_out(macs: Vec<Mac>) -> Vec<String> {
    match chosen(macs).await {
        Ok(choice) => panic!("chose {}", choice.mac.name()),
        Err(out) => out,
    }
}

#[tokio::test]
async fn the_least_busy_processor_wins_whatever_the_load() {
    let here = mac!("this Mac", busy_percent: 65, load: 2.0);
    let desk = mac!("Desk", busy_percent: 20, load: 90.0);
    let choice = chosen(vec![here, desk]).await.ok().unwrap();
    assert_eq!(
        choice.why,
        "Allele chose Desk: 20 % of the processor in use. \
         The others: this Mac: 65 % of the processor in use"
    );
}

#[tokio::test]
async fn this_mac_wins_a_tie() {
    assert_eq!(
        winner(vec![mac!("Desk"), mac!("this Mac")]).await,
        "this Mac"
    );
    let alone = chosen(vec![mac!("this Mac")]).await.ok().unwrap();
    assert!(
        alone.why.ends_with("There was no other Mac to ask"),
        "{}",
        alone.why
    );
}

/// Four on 8 cores are half the processor.
#[tokio::test]
async fn a_session_that_just_started_counts_as_one_core() {
    let started = || mac!("Desk", busy_percent: 10, started_lately: 4);
    assert_eq!(
        winner(vec![started(), mac!("Lap", busy_percent: 59)]).await,
        "Lap"
    );
    assert_eq!(
        winner(vec![started(), mac!("Lap", busy_percent: 61)]).await,
        "Desk"
    );
}

#[tokio::test]
async fn little_disk_comes_last_and_almost_none_is_left_out() {
    let little = || mac!("Little", busy_percent: 1, free_disk: 49 * GB);
    let enough = mac!("Enough", busy_percent: 99, free_disk: 50 * GB);
    assert_eq!(winner(vec![little(), enough]).await, "Enough");
    let unsure = mac!("Enough", busy_percent: 99, unchecked: true);
    assert_eq!(winner(vec![little(), unsure]).await, "Enough");

    let alone = chosen(vec![mac!("Little", free_disk: 10 * GB)]).await;
    let why = alone.ok().unwrap().why;
    assert!(why.contains("only 10 GB of disk free"), "{why}");

    let out = left_out(vec![mac!("Full", free_disk: 10 * GB - 1)]).await;
    assert_eq!(out, ["Full has only 9 GB of disk free"]);
}

#[tokio::test]
async fn what_is_not_known_puts_a_mac_last_but_not_out() {
    let nothing = serde_json::Value::Null;
    for unknown in [
        mac!("Quiet", free_disk: nothing),
        mac!("Quiet", busy_percent: nothing),
        mac!("Quiet", cores: nothing),
        mac!("Quiet", busy_percent: 1, unchecked: true),
    ] {
        let peer = unknown.peer.clone();
        let machine = unknown.machine.clone();
        assert_eq!(winner(vec![unknown]).await, "Quiet");
        let again = Mac { peer, machine };
        assert_eq!(
            winner(vec![again, mac!("Desk", busy_percent: 90)]).await,
            "Desk"
        );
    }
}

#[tokio::test]
async fn when_none_can_every_mac_says_why() {
    let mut gone = mac!("Gone");
    gone.machine.offer = None;
    gone.machine.refusal = Some("Gone isn't connected right now".into());
    let out = left_out(vec![
        mac!("this Mac", refusal: "has no agent set up"),
        gone,
        mac!("Full", memory: "critical"),
    ])
    .await;
    assert_eq!(
        out,
        [
            "this Mac has no agent set up",
            "Gone isn't connected right now",
            "Full has almost no memory left",
        ]
    );
}

/// All ten see the same offers.
#[tokio::test]
async fn ten_at_once_spread_over_two_idle_macs() {
    let coming = Coming::default();
    let asked = Instant::now();
    let (here, desk) = (mac!("this Mac"), mac!("Desk"));
    let mut names = Vec::new();
    for at in 0..10 {
        let macs = [&here, &desk].map(|m| Mac {
            peer: m.peer.clone(),
            machine: m.machine.clone(),
        });
        let choice = choose(macs.into(), asked, &coming, |_| at_once(Ok(()))).await;
        let choice = choice.ok().unwrap();
        names.push(choice.mac.name().to_string());
        // Some were sent by then, and some weren't.
        if at % 2 == 0 {
            coming.sent(choice.ticket);
        }
    }
    let there = names.iter().filter(|n| *n == "Desk").count();
    assert_eq!(there, 5, "{names:?}");
}

/// Or it would count twice: here, and in the Mac's own offer.
#[test]
fn a_session_its_mac_has_counted_is_not_counted_here() {
    let coming = Coming::default();
    let macs = [mac!("Desk")];
    let start = Instant::now();
    let first = coming.pick(&macs, start).unwrap();
    let count = |asked| {
        let pick = coming.pick(&macs, asked).unwrap();
        coming.cancel(pick.ticket);
        pick.coming[0]
    };
    let later = Instant::now() + ON_ITS_WAY * 2;
    assert_eq!(count(later), 1, "still being checked");
    coming.sent(first.ticket);
    assert_eq!(count(start), 1, "asked before it was sent");
    assert_eq!(count(start + ON_ITS_WAY / 2), 1, "it may not be there yet");
    assert_eq!(count(Instant::now() + ON_ITS_WAY * 2), 0);
}

/// That Mac is asked again first. Until the create leaves, others count it, and
/// a start that is refused before that is given up.
#[gpui::test]
fn a_session_counts_until_its_create_has_left(cx: &mut gpui::TestAppContext) {
    cx.executor().allow_parking();
    for refused in [false, true] {
        let coming = Coming::default();
        let desk = mac!("Desk");
        let ticket = coming.pick(&[desk], Instant::now()).unwrap().ticket;
        let request = serde_json::json!({ "project": "app", "name": "Worker", "prompt": "go" });
        let order = Order {
            peer: TrustedPeer::newly_paired(LocalIdentity::ephemeral().id(), "Desk"),
            job: start::Job {
                project: serde_json::from_value(serde_json::json!({ "name": "app" })).unwrap(),
                folder: None,
                request: serde_json::from_value(request).unwrap(),
            },
            why: None,
        };
        let (reply, told) = std::sync::mpsc::channel();
        let tickets = coming.clone();
        cx.update(|cx| {
            cx.spawn(async move |cx| {
                let sent = RefCell::new(Vec::new());
                let ask = |op| {
                    sent.borrow_mut().push(tickets.lock()[0].sent.is_some());
                    let refusal = refused.then_some("is full");
                    let offer = mac!("Desk", refusal: refusal).machine.offer.unwrap();
                    at_once(match op {
                        Request::RunnerOffer { .. } => Ok(Response::RunnerOffer { offer }),
                        _ => Err(CallError::Dropped),
                    })
                };
                start_there(order, ticket, &tickets, ask, cx).await;
                let _ = reply.send(sent.into_inner());
            })
            .detach();
        });
        let sent = (0..2_000).find_map(|_| {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
            told.try_recv().ok()
        });
        let (sent, left) = (sent.expect("in time"), coming.lock().len());
        if refused {
            assert_eq!((sent, left), (vec![false], 0));
        } else {
            assert_eq!((sent, left), (vec![false, true], 1));
        }
    }
}

#[tokio::test]
async fn the_next_mac_is_chosen_when_the_project_is_not_ready() {
    let checked = RefCell::new(Vec::new());
    let coming = Coming::default();
    let macs = vec![
        mac!("Desk", busy_percent: 1),
        mac!("Lap", busy_percent: 50),
        mac!("Mini", busy_percent: 90),
    ];
    let check = |mac: &Mac| {
        checked.borrow_mut().push(mac.name().to_string());
        let ready = mac.name() != "Desk";
        at_once(ready.then_some(()).ok_or("isn't ready: no key".into()))
    };
    let choice = choose(macs, Instant::now(), &coming, check).await;
    let choice = choice.ok().unwrap();
    assert_eq!(choice.mac.name(), "Lap");
    assert!(
        choice.why.ends_with("Left out: Desk isn't ready: no key"),
        "{}",
        choice.why
    );
    assert_eq!(
        *checked.borrow(),
        ["Desk", "Lap"],
        "only the winner is checked"
    );
    assert_eq!(coming.lock().len(), 1, "nothing is on its way to Desk");
}

#[test]
fn a_check_counts_for_an_hour() {
    let offer = |ready: bool, age: u64| {
        let found = serde_json::json!({ "ready": ready, "reason": "no key", "checked_at_ms": 1 });
        let mac = mac!("Desk", readiness: found, checked_secs_ago: age);
        last_check(&mac.machine.offer.unwrap())
    };
    assert_eq!(offer(true, 3599), Some(Ok(())));
    let failed = offer(false, 3599).unwrap().unwrap_err();
    let again = "and \u{201c}Check if Ready\u{201d} there checks again)";
    let why = "isn't ready for this project: no key";
    assert_eq!(failed, format!("{why} (checked 59 min ago, {again}"));
    let failed = offer(false, 59).unwrap().unwrap_err();
    assert_eq!(failed, format!("{why} (checked just now, {again}"));
    assert_eq!(offer(true, 3600), None);
    assert_eq!(last_check(&mac!("Desk").machine.offer.unwrap()), None);
}

/// The checks before it can use up the time. What is known needs none.
#[gpui::test]
async fn a_known_result_counts_when_no_time_is_left(cx: &mut gpui::TestAppContext) {
    let ask = |mac: Mac| is_ready(None, mac.machine.offer, Duration::ZERO, cx.to_async());
    let found = |ready: bool| serde_json::json!({ "ready": ready, "checked_at_ms": 1 });
    let known = |ready| mac!("Desk", readiness: found(ready), checked_secs_ago: 5);
    assert_eq!(ask(known(true)).await, Ok(()));
    let failed = ask(known(false)).await.unwrap_err();
    assert!(failed.starts_with("isn't ready"), "{failed}");
    let unknown = ask(mac!("Desk")).await.unwrap_err();
    assert!(unknown.starts_with("wasn't checked"), "{unknown}");
}

/// Through the drain's own door, with this Mac as the only one.
#[gpui::test]
fn auto_goes_the_way_of_a_session_here(cx: &mut gpui::TestAppContext) {
    use crate::app_state::fixture::{Fixture, FixtureSpec};
    use crate::dispatch::server::Origin;
    use crate::project::Project;

    cx.executor().allow_parking();
    let folder = tempfile::tempdir().unwrap();
    crate::git::git_init(folder.path()).unwrap();
    let mut project = Project::new("app".into(), folder.path().to_path_buf());
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    project.readiness = Some(Readiness {
        ready: true,
        reason: None,
        checked_at_ms: now.unwrap().as_millis() as u64,
    });
    let agent = serde_json::json!({ "id": "a", "path": "/bin/sh" });
    let settings = crate::settings::Settings {
        agents: vec![serde_json::from_value(agent).unwrap()],
        ..Default::default()
    };
    let spec = FixtureSpec {
        projects: vec![project],
        settings,
        ..FixtureSpec::default()
    };
    let mac = Fixture::build(spec, cx);

    let ask = |cx: &mut gpui::TestAppContext| {
        let request = Request::SessionsCreate(CreateRequest {
            project: "app".into(),
            name: "Worker".into(),
            prompt: "go".into(),
            orchestration: Default::default(),
            caller_session_id: None,
            caller_reply_to: None,
            // The create refuses it before it makes anything, or this test
            // would start a real session.
            group: Some("x".repeat(10_000)),
            machine: Some("Auto".into()),
            chain: Vec::new(),
            session_id: None,
        });
        let (reply, answer) = std::sync::mpsc::channel();
        let mut app = cx.to_async();
        assert!(route::forward(&request, Origin::ThisMac, &reply, &mut app));
        let found = (0..2_000).find_map(|_| {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
            answer.try_recv().ok()
        });
        match found.expect("in time") {
            Response::Error { code, message } => (code, message),
            other => panic!("{other:?}"),
        }
    };

    let (code, text) = ask(cx);
    assert_eq!(code, ErrorCode::BadRequest, "from the create: {text}");

    mac.window
        .update(cx, |state, _, _| {
            let last = state.projects[0].readiness.as_mut().unwrap();
            (last.ready, last.reason) = (false, Some("no key".into()));
        })
        .unwrap();
    let (code, text) = ask(cx);
    assert_eq!(code, ErrorCode::MachineRefused);
    assert_eq!(
        text,
        "No Mac can take this session now: this Mac isn't ready for this project: no key \
         (checked just now, and \u{201c}Check if Ready\u{201d} there checks again). Nothing was started"
    );
}
