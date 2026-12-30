//! What the panel shows that only the session's own Mac knows (DEV-1920).
//!
//! A local panel is drawn from these facts, and so is the panel of a session
//! on another Mac, which gets them over the link. The rest comes from the
//! conversation, which both Macs have.

use serde::{Deserialize, Serialize};

use super::floor::Posts;
use super::made::Row;
use super::plan::Plan;
use crate::decisions::Decision;
use crate::rich::working::Working;
use crate::terminal::question_menu::Menu;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PanelFacts {
    /// What the user typed the session is for.
    pub purpose: Option<String>,
    /// Nothing runs in it: it was suspended, or it ended.
    pub ended: bool,
    /// What it is doing, while it works. What it waits for is in the panel.
    pub working: Option<Working>,
    /// The question menu Claude has open.
    pub menu: Option<OpenMenu>,
    /// What the session asked through Allele and nobody has answered.
    pub questions: Vec<Decision>,
    /// `None` until the tools have answered.
    pub made: Option<Made>,
    /// What Claude wants the user to read before it starts.
    pub plan: Option<Plan>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenMenu {
    /// An answer names it, so one that comes late does nothing.
    pub prompt_id: u64,
    pub menu: Menu,
}

/// What the session has made, and what it posted on the Floor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Made {
    pub rows: Vec<Row>,
    pub posts: Posts,
}

/// An answer given in a panel on another Mac. Allow and Deny have their own
/// message, which is older.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PanelAnswer {
    Question { id: String, choice: usize },
    Menu { prompt_id: u64, option: usize },
}
