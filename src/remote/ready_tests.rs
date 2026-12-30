//! A ready check end to end over the in-memory network (DEV-2031): the asking
//! Mac's [`crate::remote_ready::check`], two real services with the control
//! stream between them, and the host's [`crate::ready`] running a command.
//!
//! | requirement | test |
//! | -- | -- |
//! | it needs control, checked at each request (R-19) | `it_needs_control` |
//! | the reason and time arrive, not the output (R-9, R-13) | `the_reason_arrives_and_the_output_does_not` |
//! | a check holds up nothing else | `a_running_check_holds_up_no_other_request` |
//! | adding a project asks for its check | `an_add_is_followed_by_a_check` |
//! | an Allele from before this says that it is too old | `an_older_allele_is_named_as_too_old` |

#![cfg(test)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::time::timeout;

use super::control::{RemoteDispatch, Unavailable};
use super::follow_tests::{until, Mac};
use super::testing::MemNet;
use crate::dispatch::protocol::{ErrorCode, Request, Response};
use crate::project_adds::ProjectAdds;
use crate::ready::tests::{World, ID};
use crate::ready::Readiness;
use crate::remote_ready::check;
use crate::status_feed::client::Reachability;

const WAIT: Duration = Duration::from_secs(20);

async fn desk_and_laptop(world: &World, dispatch: Arc<dyn RemoteDispatch>) -> (Mac, Mac) {
    let net = MemNet::new();
    let (adds, checks) = (ProjectAdds::unavailable(), world.checks.clone());
    let desk = Mac::start_hosting(&net, "Desk", true, dispatch, adds, checks).await;
    let laptop = Mac::start(&net, "Laptop", false).await;
    desk.trust(&laptop, "Laptop");
    laptop.trust(&desk, "Desk");
    until(&laptop, &desk, |h| {
        h.reachability() == Reachability::Connected
    })
    .await;
    (desk, laptop)
}

async fn ask(laptop: &Mac, desk: &Mac) -> Result<Option<Readiness>, String> {
    timeout(WAIT, check(&laptop.svc, desk.id, "Desk", ID.into()))
        .await
        .expect("it ends in time")
}

#[tokio::test]
async fn it_needs_control() {
    let world = World::with_ready("true");
    let (desk, laptop) = desk_and_laptop(&world, Arc::new(Unavailable)).await;
    let refused = ask(&laptop, &desk).await.expect_err("view only");
    assert!(refused.contains("Turn on control"), "{refused}");
    assert_eq!(world.looks(), 0, "nothing ran");

    desk.svc.set_control(laptop.id, true).unwrap();
    assert!(ask(&laptop, &desk).await.unwrap().unwrap().ready);
    desk.svc.set_control(laptop.id, false).unwrap();
    ask(&laptop, &desk).await.expect_err("off again");
    assert_eq!(world.looks(), 1);
}

#[tokio::test]
async fn the_reason_arrives_and_the_output_does_not() {
    let world = World::with_ready("echo TOKEN=s3cret; echo no database; exit 1");
    let (desk, laptop) = desk_and_laptop(&world, Arc::new(Unavailable)).await;
    desk.svc.set_control(laptop.id, true).unwrap();
    let found = ask(&laptop, &desk).await.unwrap().expect("a check");
    assert_eq!(found.problem(), Some("no database"));
    assert!(found.checked_at_ms > 0);
    assert!(!format!("{found:?}").contains("s3cret"));

    world.file("allele.json", "{}");
    assert_eq!(ask(&laptop, &desk).await, Ok(None), "no check any more");
}

/// Answers `projects_list` with nothing.
struct Lists;

#[async_trait]
impl RemoteDispatch for Lists {
    async fn call(&self, _: Request, _: Option<crate::dispatch::protocol::AskedBy>) -> Response {
        Response::Projects { projects: vec![] }
    }
}

#[tokio::test]
async fn a_running_check_holds_up_no_other_request() {
    let world = World::with_ready("until [ -e go ]; do sleep 0.02; done");
    let (desk, laptop) = desk_and_laptop(&world, Arc::new(Lists)).await;
    desk.svc.set_control(laptop.id, true).unwrap();
    let asked = ask(&laptop, &desk);
    tokio::pin!(asked);
    let list = laptop.svc.call(desk.id, Request::ProjectsList);
    tokio::select! {
        _ = &mut asked => panic!("the check waits for its file"),
        list = timeout(WAIT, list) => {
            assert!(matches!(list, Ok(Ok(Response::Projects { .. }))), "{list:?}");
        }
    }
    world.file("go", "");
    assert!(asked.await.unwrap().unwrap().ready);
}

/// From the menu to the banner: the project is added on the desk, and the
/// desk is then asked about it.
#[gpui::test]
fn an_add_is_followed_by_a_check(cx: &mut gpui::TestAppContext) {
    use crate::project_adds::tests::{clones_fine, World as Adds, URL};
    cx.executor().allow_parking();
    let (world, adds) = (World::with_ready("true"), Adds::new(false, clones_fine));
    let (desk, laptop) = crate::rt::handle().block_on(async {
        let net = MemNet::new();
        let none = Arc::new(Unavailable);
        let (to_add, checks) = (adds.adds.clone(), world.checks.clone());
        let desk = Mac::start_hosting(&net, "Desk", true, none, to_add, checks).await;
        let laptop = Mac::start(&net, "Laptop", false).await;
        desk.trust(&laptop, "Laptop");
        laptop.trust(&desk, "Desk");
        desk.svc.set_control(laptop.id, true).unwrap();
        desk.svc.set_add_projects(laptop.id, true).unwrap();
        until(&laptop, &desk, |h| {
            h.reachability() == Reachability::Connected
        })
        .await;
        (desk, laptop)
    });

    let repo = tempfile::tempdir().unwrap();
    clones_fine(URL, repo.path()).unwrap();
    let project = crate::project::Project::new("app".into(), repo.path().to_path_buf());
    let add = crate::remote_adds::RemoteAdd {
        peer: desk.id,
        host_name: "Desk".into(),
        project_id: project.id.clone(),
        then: None,
    };
    let fx = crate::app_state::fixture::Fixture::with_projects(vec![project], cx);
    fx.update(cx, |state, _, cx| {
        state.remote = laptop.svc.clone();
        state.add_remote_project(add, cx);
    });
    let started = std::time::Instant::now();
    // This desk's checks know another project, which is an answer as well.
    let said = loop {
        cx.run_until_parked();
        if let Some(said) = fx.update(cx, |state, _, _| state.pull_warning.clone()) {
            break said;
        }
        assert!(started.elapsed() < WAIT, "nobody asked for the check");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        said.contains("is on Desk, but it couldn't be checked"),
        "{said}"
    );
    assert!(said.contains("no such project"), "{said}");
    assert_eq!((adds.host.count(), world.looks()), (1, 1));
}

#[test]
fn an_older_allele_is_named_as_too_old() {
    // What a host answers to a request it can't read: serde's own words.
    let why = serde_json::from_str::<Request>(r#"{"op":"projects_check_next"}"#)
        .expect_err("not an op")
        .to_string();
    let answer = Ok(Response::Error {
        code: ErrorCode::BadRequest,
        message: why,
    });
    let text = crate::remote_ready::refusal_text("Desk", &answer);
    assert!(text.contains("too old"), "{text}");
}
