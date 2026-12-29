//! Adding a project end to end over the in-memory network (DEV-2030): the
//! asking Mac's [`crate::remote_adds::add`], two real services with the control
//! stream between them, and the host's [`crate::project_adds`] with a cloner
//! that stays on this Mac.
//!
//! | requirement | test |
//! | -- | -- |
//! | both rights are needed, checked at each request | `each_missing_right_is_refused_and_names_the_switch` |
//! | the project arrives, with progress and no folder of the host | `it_is_added_with_progress_and_without_the_hosts_folder` |
//! | a clone holds up nothing else | `a_running_clone_holds_up_no_other_request` |
//! | a lost connection ends nothing; asking again follows it | `a_lost_connection_leaves_the_clone_running` |
//! | the host's reason reaches the user | `the_hosts_reason_reaches_the_user` |
//! | an Allele from before this says that it is too old | `an_older_allele_is_named_as_too_old` |

#![cfg(test)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::timeout;

use super::control::Unavailable;
use super::follow_tests::{until, Mac};
use super::testing::MemNet;
use super::transport::PeerConnection;
use crate::dispatch::protocol::{ErrorCode, Request, Response};
use crate::git::clone::CloneProgress;
use crate::project_adds::tests::{clones_fine, request, World, URL};
use crate::remote_adds::add;
use crate::status_feed::client::Reachability;

const WAIT: Duration = Duration::from_secs(20);

/// A desk that `world` answers for, and a laptop that follows it.
async fn desk_and_laptop(net: &Arc<MemNet>, world: &World) -> (Mac, Mac) {
    let adds = world.adds.clone();
    let checks = crate::ready::ReadyChecks::unavailable();
    let desk = Mac::start_hosting(net, "Desk", true, Arc::new(Unavailable), adds, checks).await;
    let laptop = Mac::start(net, "Laptop", false).await;
    desk.trust(&laptop, "Laptop");
    laptop.trust(&desk, "Desk");
    connected(&laptop, &desk).await;
    (desk, laptop)
}

async fn connected(laptop: &Mac, desk: &Mac) {
    until(laptop, desk, |h| {
        h.reachability() == Reachability::Connected
    })
    .await;
}

fn grant(desk: &Mac, laptop: &Mac, control: bool, adds: bool) {
    desk.svc.set_control(laptop.id, control).unwrap();
    desk.svc.set_add_projects(laptop.id, adds).unwrap();
}

/// Ask, and also return the progress that arrived.
async fn ask(
    laptop: &Mac,
    desk: &Mac,
) -> (
    Result<(crate::dispatch::protocol::ProjectSummary, bool), String>,
    Vec<CloneProgress>,
) {
    let mut seen = Vec::new();
    let end = timeout(
        WAIT,
        add(&laptop.svc, desk.id, "Desk", request(URL), |p| seen.push(p)),
    )
    .await
    .expect("it ends in time");
    (end, seen)
}

#[tokio::test]
async fn each_missing_right_is_refused_and_names_the_switch() {
    let net = MemNet::new();
    let world = World::new(false, clones_fine);
    let (desk, laptop) = desk_and_laptop(&net, &world).await;
    for (control, adds) in [(false, false), (true, false), (false, true)] {
        grant(&desk, &laptop, control, adds);
        let why = ask(&laptop, &desk).await.0.unwrap_err();
        assert!(why.contains("Add projects"), "{control} {adds}: {why}");
        assert!(why.contains("Settings → Machines"), "{why}");
    }
    assert_eq!(world.clones(), 0);

    // On the same connection: the rights are read at each request.
    grant(&desk, &laptop, true, true);
    ask(&laptop, &desk).await.0.expect("both are on");
    grant(&desk, &laptop, true, false);
    ask(&laptop, &desk).await.0.expect_err("and off again");
}

#[tokio::test]
async fn it_is_added_with_progress_and_without_the_hosts_folder() {
    let net = MemNet::new();
    let world = World::new(false, clones_fine);
    let (desk, laptop) = desk_and_laptop(&net, &world).await;
    grant(&desk, &laptop, true, true);

    let (end, _) = ask(&laptop, &desk).await;
    let (project, already) = end.expect("it is added");
    assert_eq!((project.name.as_str(), already), ("App", false));
    assert_eq!(project.git_remote.as_deref(), Some("github.com/org/app"));
    assert_eq!(project.source_path, "", "the host's folder stays there");

    let (_, already) = ask(&laptop, &desk).await.0.expect("it is there");
    assert!(already);
    assert_eq!((world.clones(), world.host.count()), (1, 1));
}

#[tokio::test]
async fn a_running_clone_holds_up_no_other_request() {
    let net = MemNet::new();
    let world = World::new(true, clones_fine);
    let (desk, laptop) = desk_and_laptop(&net, &world).await;
    grant(&desk, &laptop, true, true);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let (svc, to, log) = (laptop.svc.clone(), desk.id, Arc::clone(&seen));
    let adding = tokio::spawn(async move {
        add(&svc, to, "Desk", request(URL), |p| {
            log.lock().unwrap().push(p.percent)
        })
        .await
    });
    timeout(WAIT, async {
        while !seen.lock().unwrap().contains(&Some(42)) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("progress arrives while it clones");

    let other = laptop.svc.call(desk.id, Request::ProjectsList).await;
    assert!(other.is_ok(), "{other:?}");
    assert!(!adding.is_finished());
    world.go.send(()).unwrap();
    adding.await.unwrap().expect("and then it is added");
}

#[tokio::test]
async fn a_lost_connection_leaves_the_clone_running() {
    let net = MemNet::new();
    let world = World::new(true, clones_fine);
    let (desk, laptop) = desk_and_laptop(&net, &world).await;
    grant(&desk, &laptop, true, true);

    let (svc, to) = (laptop.svc.clone(), desk.id);
    let (told, mut started) = tokio::sync::mpsc::unbounded_channel();
    let adding = tokio::spawn(async move {
        add(&svc, to, "Desk", request(URL), |_| {
            let _ = told.send(());
        })
        .await
    });
    timeout(WAIT, started.recv()).await.expect("it started");
    for conn in desk.accepted() {
        conn.close("host went to sleep");
    }
    let why = timeout(WAIT, adding).await.unwrap().unwrap().unwrap_err();
    assert!(why.contains("won't clone twice"), "{why}");

    connected(&laptop, &desk).await;
    let again = ask(&laptop, &desk);
    let release = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        world.go.send(()).unwrap();
    };
    let ((end, _), ()) = tokio::join!(again, release);
    end.expect("it was still being added");
    assert_eq!((world.clones(), world.host.count()), (1, 1));
}

#[tokio::test]
async fn the_hosts_reason_reaches_the_user() {
    let net = MemNet::new();
    let world = World::new(false, |url, _| Err(format!("no key for {url}")));
    let (desk, laptop) = desk_and_laptop(&net, &world).await;
    grant(&desk, &laptop, true, true);
    let why = ask(&laptop, &desk).await.0.unwrap_err();
    assert!(why.starts_with("Desk couldn't add the project"), "{why}");
    assert!(why.contains("no key for git@github.com"), "{why}");
    assert!(why.contains("no key for https://github.com"), "{why}");
}

/// What an Allele without this op answers is made by its decoder. The text is
/// what this one says about an op that it doesn't know.
#[tokio::test]
async fn an_older_allele_is_named_as_too_old() {
    let unknown = serde_json::from_str::<Request>(r#"{"op":"projects_from_the_future"}"#)
        .unwrap_err()
        .to_string();
    let answer = Ok(Response::Error {
        code: ErrorCode::BadRequest,
        message: unknown,
    });
    let why = crate::remote_adds::refusal_text("Desk", &answer);
    assert!(why.contains("Allele on Desk is too old"), "{why}");
}

/// The real cloner, against the public repository of this app. Needs the
/// network, so it only runs when asked for: `cargo test -- --ignored
/// a_real_repository_is_added`.
#[tokio::test]
#[ignore = "clones over the network"]
async fn a_real_repository_is_added() {
    let net = MemNet::new();
    let world = World::with_git();
    let (desk, laptop) = desk_and_laptop(&net, &world).await;
    grant(&desk, &laptop, true, true);
    let mut seen = Vec::new();
    for already in [false, true] {
        let request = request("https://github.com/devergehq/allele.git");
        let end = add(&laptop.svc, desk.id, "Desk", request, |p| seen.push(p)).await;
        let (project, was) = end.expect("it is added");
        assert_eq!((project.name.as_str(), was), ("allele", already));
    }
    println!("{} updates, last {:?}", seen.len(), seen.last());
    assert!(seen.iter().any(|p| p.percent.is_some()), "{seen:?}");
    assert_eq!(world.folder(), ["allele"]);

    let missing = request("https://github.com/devergehq/no-such-repository.git");
    let why = add(&laptop.svc, desk.id, "Desk", missing, |_| {}).await;
    let why = why.expect_err("it does not exist");
    println!("{why}");
    assert!(why.contains("SSH:") && why.contains("HTTPS:"), "{why}");
    assert_eq!(world.folder(), ["allele"], "nothing half made is left");
}
