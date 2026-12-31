//! A paired Mac's letters and colour, chosen when it pairs and changed in
//! Settings → Machines (DEV-2029), driven through a real window.
#![cfg(test)]

use std::time::Duration;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};

use crate::app_state::fixture::Fixture;
use crate::remote::pairing::{HostView, Outcome};
use crate::remote::peers::TrustedPeer;
use crate::remote::tag::{MachineTag, TagColor, TagRefused};
use crate::remote::{ClientView, LocalIdentity, PeerId};
use crate::settings_window::{Section, SettingsWindowState};
use crate::text_input::TextInputEvent;

struct Rig<'a> {
    fixture: Fixture,
    view: Entity<SettingsWindowState>,
    vcx: &'a mut VisualTestContext,
}

/// Settings → Machines, open.
fn open(cx: &mut TestAppContext) -> Rig<'_> {
    let fixture = Fixture::new(cx);
    let app = fixture.update(cx, |_, _, cx| cx.entity().downgrade());
    let (view, vcx) = cx.add_window_view(|_, cx| SettingsWindowState::new(cx, app));
    vcx.update(|_, cx| view.update(cx, |this, cx| this.select(Section::Machines, cx)));
    vcx.run_until_parked();
    Rig { fixture, view, vcx }
}

impl Rig<'_> {
    fn pair(&mut self, name: &str) -> PeerId {
        let id = LocalIdentity::ephemeral().id();
        let peer = TrustedPeer::newly_paired(id, name);
        self.fixture.update(self.vcx, |state, _, _| {
            state.remote.registry().add_paired(peer).unwrap()
        });
        self.wait();
        id
    }

    /// Let the window see the service's latest status.
    fn wait(&mut self) {
        self.vcx.executor().advance_clock(Duration::from_secs(1));
        self.vcx.run_until_parked();
    }

    fn click(&mut self, id: &'static str) {
        let at = self.vcx.debug_bounds(id).expect(id).center();
        self.vcx.simulate_click(at, Modifiers::none());
        self.wait();
    }

    fn type_letters(&mut self, text: &str) {
        self.vcx.update(|_, cx| {
            let input = self.view.read(cx).machines.tag_input.clone();
            input.update(cx, |input, cx| {
                input.set_text_silent(text.to_string(), cx);
                cx.emit(TextInputEvent::Changed);
            });
        });
        self.wait();
    }

    /// The saved tag, as "MB Teal".
    fn saved(&mut self, peer: PeerId) -> String {
        let tag = self.fixture.update(self.vcx, |state, _, _| {
            state.remote.registry().get(peer).unwrap().tag.unwrap()
        });
        format!("{} {}", tag.letters(), tag.color().name())
    }

    fn editing(&mut self) -> (Option<PeerId>, String, Option<TagRefused>) {
        self.vcx.update(|_, cx| {
            let machines = &self.view.read(cx).machines;
            (
                machines.editing_tag,
                machines.tag_input.read(cx).text().to_string(),
                machines.tag_error.clone(),
            )
        })
    }
}

#[gpui::test]
fn pairing_asks_for_a_tag_with_the_suggestion_filled_in(cx: &mut TestAppContext) {
    let mut rig = open(cx);
    let mac = rig.pair("MacBook Pro");
    assert_eq!(rig.editing().0, None, "not asked about a Mac paired before");

    let shown = ClientView::Paired {
        peer: mac,
        machine_name: "MacBook Pro".into(),
    };
    rig.fixture
        .update(rig.vcx, |state, _, _| state.remote.show_client(shown));
    rig.wait();
    assert_eq!(rig.editing(), (Some(mac), "MB".into(), None));
    assert_eq!(rig.saved(mac), "MB Teal", "leaving it alone keeps it");

    rig.click("tag-Pink");
    assert_eq!(rig.saved(mac), "MB Pink");
    rig.type_letters("w");
    assert_eq!(rig.saved(mac), "W Pink");

    rig.fixture
        .update(rig.vcx, |state, _, _| state.remote.dismiss_client());
    rig.wait();
    assert_eq!(rig.editing().0, None);
}

/// The Mac that showed the code asks too.
#[gpui::test]
fn both_sides_of_a_pairing_ask(cx: &mut TestAppContext) {
    let mut rig = open(cx);
    let mac = rig.pair("Studio");
    let mut status = rig
        .fixture
        .update(rig.vcx, |state, _, _| state.remote.status());
    status.host = HostView::Ended(Outcome::Paired {
        peer: mac,
        machine_name: "Studio".into(),
    });
    assert_eq!(super::machines::just_paired(&status), Some(mac));
    status.host = HostView::Ended(Outcome::Declined);
    assert_eq!(super::machines::just_paired(&status), None);
}

#[gpui::test]
fn settings_changes_a_tag_and_refuses_one_that_is_taken(cx: &mut TestAppContext) {
    let mut rig = open(cx);
    let (studio, mini) = (rig.pair("Studio"), rig.pair("Mini"));
    assert_eq!(rig.saved(studio), "ST Teal");
    assert_eq!(rig.saved(mini), "MI Indigo");

    rig.click("peer-tag-1");
    assert_eq!(rig.editing(), (Some(mini), "MI".into(), None));
    rig.type_letters("st");
    assert_eq!(rig.saved(mini), "ST Indigo", "same letters, other colour");
    rig.click("tag-Teal");
    assert_eq!(rig.saved(mini), "ST Indigo", "not saved");
    let taken = TagRefused::Taken {
        by: "Studio".into(),
    };
    assert_eq!(rig.editing().2, Some(taken));
    rig.type_letters("");
    assert_eq!(rig.editing().2, Some(TagRefused::Letters));
    assert_eq!(rig.saved(mini), "ST Indigo");

    // The registry refuses it as well, whoever asks.
    let tag = MachineTag::new("ST", TagColor::Teal).unwrap();
    let refused = rig
        .fixture
        .update(rig.vcx, |state, _, _| state.remote.set_tag(mini, tag));
    assert!(refused.is_err());
}

/// Each switch under a Mac changes its own right, and shows only with control.
#[gpui::test]
fn a_macs_switches_change_their_own_right(cx: &mut TestAppContext) {
    let mut rig = open(cx);
    let mac = rig.pair("Studio");
    assert!(rig.vcx.debug_bounds("peer-agents-0").is_none());
    let rights = |rig: &mut Rig| {
        rig.fixture.update(rig.vcx, |state, _, _| {
            let p = state.remote.registry().permissions(mac).unwrap();
            (p.add_projects, p.agents)
        })
    };
    rig.fixture.update(rig.vcx, |state, _, _| {
        state.remote.registry().set_control(mac, true).unwrap()
    });
    rig.wait();
    assert_eq!(rights(&mut rig), (false, true));
    rig.click("peer-agents-0");
    assert_eq!(rights(&mut rig), (false, false));
    rig.click("peer-add-projects-0");
    assert_eq!(rights(&mut rig), (true, false));
    rig.click("peer-agents-0");
    assert_eq!(rights(&mut rig), (true, true));
}
