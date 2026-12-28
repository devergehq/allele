//! A ready check end to end over the in-memory network (DEV-2031): the asking
//! Mac's [`crate::remote_ready::check`], two real services with the control
//! stream between them, and the host's [`crate::ready`] running a command.
//!
//! | requirement | test |
//! | -- | -- |
//! | it needs control, checked at each request (R-19) | `it_needs_control` |
//! | the reason and time arrive, not the output (R-9, R-13) | `the_reason_arrives_and_the_output_does_not` |
//! | a check holds up nothing else | `a_running_check_holds_up_no_other_request` |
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
    async fn call(&self, _: Request) -> Response {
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
