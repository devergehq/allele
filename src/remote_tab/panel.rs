//! The side panel of a session on another Mac (DEV-1920). It is drawn as a
//! local one is, from what that Mac sent, and its answers go back there.

use gpui::*;

use super::conversation::{ConversationEvent, ConversationPane};
use crate::catch_up::facts::WantsNow;
use crate::remote::conversation_client::ConversationPhase;
use crate::rich::compose_bar::ComposeBar;
use crate::rich::RichView;
use crate::session_panel::draw::{render_panel, PanelHost, Shown, Ui};
use crate::session_panel::facts::PanelAnswer;
use crate::session_panel::made::Opens;
use crate::session_panel::plan::{self, Draft};
use crate::session_panel::watched::opens_anywhere;

impl ConversationPane {
    /// The panel, or `None` while it is hidden and when the other Mac's
    /// Allele is too old to have sent one.
    pub(super) fn render_side_panel(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.panel_shown {
            return None;
        }
        let facts = self.conversation.panel()?;
        let status = self.conversation.status();
        let wants = status.map_or(WantsNow::default(), |status| status.facts.wants);
        let shown = Shown {
            facts: &facts,
            wants: &wants,
            conversation: Some(self.rich.clone()),
            ui: self.panel_ui.clone(),
            cannot: self.cannot_answer(),
            files: None,
            typing: None,
            draft: self.draft.clone(),
            widest: self.panel_widest,
        };
        Some(render_panel(shown, cx))
    }

    /// Whether Claude has asked something that is still open.
    pub fn asks_you(&self, cx: &App) -> bool {
        !self.rich.read(cx).asks().open().is_empty() || self.plan_card(cx).is_some()
    }

    /// The plan the session waits with.
    pub(super) fn plan_card(&self, cx: &App) -> Option<crate::rich::PlanCard> {
        let facts = self.conversation.panel()?;
        let status = self.conversation.status();
        let wants = status.map_or(WantsNow::default(), |status| status.facts.wants);
        let said = self.rich.read(cx).milestones();
        plan::card(facts.plan.as_ref(), &said, &wants)
    }

    /// Whether the other Mac has sent what a panel shows.
    pub fn has_panel(&self) -> bool {
        self.conversation.offers_panel()
    }

    /// Why nothing can be answered from here. `None` when it can.
    pub(super) fn cannot_answer(&self) -> Option<String> {
        let live = self.conversation.phase() == ConversationPhase::Live;
        cannot_answer(live, self.can_control, &self.host_name)
    }

    fn answer_panel(&mut self, answer: PanelAnswer, cx: &mut Context<Self>) {
        // The buttons are not there then; this is the last word on this Mac.
        let sent = match self.cannot_answer() {
            Some(why) => Err(why),
            None => self
                .conversation
                .answer_panel(answer)
                .map_err(|e| format!("Not sent: {e}.")),
        };
        if let Err(why) = sent {
            self.show_notice(why, cx);
        }
    }
}

pub(super) fn cannot_answer(live: bool, can_control: bool, host: &str) -> Option<String> {
    if !live {
        Some(format!("Not connected to {host}."))
    } else if !can_control {
        Some(format!("View only. Answer it on {host}."))
    } else {
        None
    }
}

impl PanelHost for ConversationPane {
    const TERMINAL: &'static str = "on its screen";
    const EDITS_PURPOSE: bool = false;

    fn ui(&mut self) -> &mut Ui {
        &mut self.panel_ui
    }

    fn conversation(&self) -> Option<Entity<RichView>> {
        Some(self.rich.clone())
    }

    fn message_box(&self, _: &App) -> Option<Entity<ComposeBar>> {
        Some(self.compose.clone())
    }

    fn allow(&mut self, allow: bool, cx: &mut Context<Self>) {
        self.answer(allow, cx);
    }

    fn pick(&mut self, prompt_id: u64, ix: usize, _w: &mut Window, cx: &mut Context<Self>) {
        let option = ix;
        self.answer_panel(PanelAnswer::Menu { prompt_id, option }, cx);
    }

    fn answer_question(&mut self, id: &str, ix: usize, cx: &mut Context<Self>) {
        let (id, choice) = (id.to_string(), ix);
        self.answer_panel(PanelAnswer::Question { id, choice }, cx);
    }

    fn draft(&mut self) -> &mut Draft {
        &mut self.draft
    }

    fn tell(&mut self, text: String, was: Draft, cx: &mut Context<Self>) -> bool {
        // Given back, this would be there twice.
        let mine = std::mem::take(&mut self.draft);
        let went = self.send(text, Vec::new(), Some(was), cx);
        if went {
            self.draft = mine;
        }
        went
    }

    fn open_terminal(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        cx.emit(ConversationEvent::ShowScreen);
    }

    fn open_made(&mut self, opens: &Opens, cx: &mut Context<Self>) {
        // The other Mac leaves out what would open something else here. An
        // address from another machine is checked on this one too.
        if let (true, Opens::Url(url)) = (opens_anywhere(opens), opens) {
            cx.open_url(url);
        }
    }
}
