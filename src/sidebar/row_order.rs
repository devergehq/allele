//! The order of a project's rows when some of its sessions run on other Macs
//! (DEV-2029).
//!
//! `Project.sessions` stays the order of the sessions on this Mac. This is the
//! list with the paired Macs' sessions in it: it says which places are theirs,
//! and the places left over are filled from `Project.sessions`, so the two can
//! never disagree. With no remote session in a project the list is empty and
//! nothing about it is saved.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::remote::PeerId;
use crate::remote_sessions::RemoteSessionKey;
use crate::sidebar::groups::same_group;
use crate::state::SavedRow;

/// One session row in a project, on this Mac or another.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RowKey {
    Local(String),
    Remote(RemoteSessionKey),
}

/// Whether `dragged` may be dropped into `target` (`None`: the rows with no
/// group). A session on another Mac keeps the group that Mac gave it.
pub(crate) fn may_join(dragged: &RowKey, group: Option<&str>, target: Option<&str>) -> bool {
    match dragged {
        RowKey::Local(_) => true,
        RowKey::Remote(_) => match (group, target) {
            (Some(a), Some(b)) => same_group(a, b),
            (None, None) => true,
            _ => false,
        },
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowOrder {
    rows: Vec<RowKey>,
}

impl RowOrder {
    /// A list of this Mac's sessions only.
    pub(crate) fn of_local<'a>(ids: impl Iterator<Item = &'a str>) -> Self {
        Self {
            rows: ids.map(|id| RowKey::Local(id.to_string())).collect(),
        }
    }

    pub(crate) fn from_saved(saved: &[SavedRow]) -> Self {
        let rows = saved
            .iter()
            .filter_map(|row| match &row.peer {
                None => Some(RowKey::Local(row.session.clone())),
                // An id that is not one can match no Mac, so its place goes.
                Some(peer) => peer.parse::<PeerId>().ok().map(|peer| {
                    RowKey::Remote(RemoteSessionKey {
                        peer,
                        session_id: row.session.clone(),
                    })
                }),
            })
            .collect();
        Self { rows }
    }

    pub(crate) fn to_saved(&self) -> Vec<SavedRow> {
        self.rows
            .iter()
            .map(|row| match row {
                RowKey::Local(id) => SavedRow {
                    peer: None,
                    session: id.clone(),
                },
                RowKey::Remote(key) => SavedRow {
                    peer: Some(key.peer.to_string()),
                    session: key.session_id.clone(),
                },
            })
            .collect()
    }

    /// Every row in order. Empty when the project has no remote session.
    pub(crate) fn rows(&self) -> &[RowKey] {
        &self.rows
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    fn has_remote(&self) -> bool {
        self.rows.iter().any(|r| matches!(r, RowKey::Remote(_)))
    }

    /// Bring the list up to date: drop what is gone, put what is new at the
    /// end, and give this Mac's sessions `local`'s order in the places they
    /// have. Returns whether there is something new to save.
    pub(crate) fn settle(
        &mut self,
        local: &[&str],
        remote: &[RemoteSessionKey],
        gone: impl Fn(&RemoteSessionKey) -> bool,
    ) -> bool {
        if self.rows.is_empty() && remote.is_empty() {
            return false;
        }
        let before = self.rows.clone();
        let here: HashSet<&str> = local.iter().copied().collect();
        self.rows.retain(|row| match row {
            RowKey::Local(id) => here.contains(id.as_str()),
            RowKey::Remote(key) => !gone(key),
        });
        let known: HashSet<RowKey> = self.rows.iter().cloned().collect();
        let locals = local.iter().map(|id| RowKey::Local(id.to_string()));
        let remotes = remote.iter().cloned().map(RowKey::Remote);
        self.rows
            .extend(locals.chain(remotes).filter(|row| !known.contains(row)));
        if !self.has_remote() {
            self.rows.clear();
        }
        let mut order = local.iter();
        for row in &mut self.rows {
            if let RowKey::Local(id) = row {
                if let Some(next) = order.next() {
                    *id = next.to_string();
                }
            }
        }
        self.rows != before
    }

    /// Put `from` where `to` is and shift the rest, as a drop on a row does.
    /// `false`, with nothing changed, when either is not in the list.
    pub(crate) fn move_row(&mut self, from: &RowKey, to: &RowKey) -> bool {
        let at = |key: &RowKey| self.rows.iter().position(|r| r == key);
        let (Some(from), Some(to)) = (at(from), at(to)) else {
            return false;
        };
        if from == to {
            return false;
        }
        let row = self.rows.remove(from);
        self.rows.insert(to, row);
        true
    }
}

/// How long a connected Mac must leave a session out before its place is
/// forgotten. A Mac that has just started reports none until its windows have
/// loaded, and a dragged order must survive that.
const FORGET_AFTER: Duration = Duration::from_secs(60);

/// What this Mac knows about a session that has a saved place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Presence {
    /// Its Mac lists it, or cannot be asked now.
    Kept,
    /// Its Mac is connected and does not list it.
    Missing,
    /// Its Mac is no longer paired.
    Unpaired,
}

/// Since when each session with a saved place has been missing.
#[derive(Debug, Default)]
pub(crate) struct Missing(HashMap<RemoteSessionKey, Instant>);

impl Missing {
    /// Which of `placed` are gone for good, as of `now`.
    pub(crate) fn gone(
        &mut self,
        placed: impl IntoIterator<Item = RemoteSessionKey>,
        presence: impl Fn(&RemoteSessionKey) -> Presence,
        now: Instant,
    ) -> HashSet<RemoteSessionKey> {
        let mut still_missing = HashMap::new();
        let mut gone = HashSet::new();
        for key in placed {
            match presence(&key) {
                Presence::Kept => {}
                Presence::Unpaired => {
                    gone.insert(key);
                }
                Presence::Missing => {
                    let since = self.0.get(&key).copied().unwrap_or(now);
                    if now.duration_since(since) >= FORGET_AFTER {
                        gone.insert(key);
                    } else {
                        still_missing.insert(key, since);
                    }
                }
            }
        }
        self.0 = still_missing;
        gone
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::LocalIdentity;

    fn mac() -> PeerId {
        LocalIdentity::ephemeral().id()
    }

    fn key(peer: PeerId, id: &str) -> RemoteSessionKey {
        RemoteSessionKey {
            peer,
            session_id: id.into(),
        }
    }

    /// The list as text: `a` is here, `*b` is on another Mac.
    fn text(order: &RowOrder) -> String {
        let name = |r: &RowKey| match r {
            RowKey::Local(id) => id.clone(),
            RowKey::Remote(k) => format!("*{}", k.session_id),
        };
        order.rows().iter().map(name).collect::<Vec<_>>().join(" ")
    }

    fn mixed(peer: PeerId) -> RowOrder {
        let mut order = RowOrder::default();
        order.settle(&["a", "b"], &[key(peer, "x"), key(peer, "y")], |_| false);
        assert_eq!(text(&order), "a b *x *y");
        order
    }

    #[test]
    fn with_no_remote_session_there_is_no_list_and_nothing_to_save() {
        let mut order = RowOrder::default();
        assert!(!order.settle(&["a", "b"], &[], |_| false));
        assert!(order.is_empty());
    }

    #[test]
    fn a_new_session_joins_at_the_end_wherever_it_runs() {
        let peer = mac();
        let mut order = mixed(peer);
        let remote = [key(peer, "x"), key(peer, "y")];
        assert!(order.settle(&["a", "b", "c"], &remote, |_| false));
        assert_eq!(text(&order), "a b *x *y c");
        let remote = [key(peer, "z"), key(peer, "x"), key(peer, "y")];
        assert!(order.settle(&["a", "b", "c"], &remote, |_| false));
        assert_eq!(text(&order), "a b *x *y c *z");
        assert!(
            !order.settle(&["a", "b", "c"], &remote, |_| false),
            "settled already, so nothing to save"
        );
    }

    #[test]
    fn a_row_moves_to_where_it_is_dropped() {
        let peer = mac();
        let mut order = mixed(peer);
        assert!(order.move_row(&RowKey::Remote(key(peer, "y")), &RowKey::Local("a".into())));
        assert_eq!(text(&order), "*y a b *x");
        assert!(order.move_row(&RowKey::Local("a".into()), &RowKey::Remote(key(peer, "x"))));
        assert_eq!(text(&order), "*y b *x a");
        assert!(!order.move_row(&RowKey::Local("gone".into()), &RowKey::Local("a".into())));
    }

    #[test]
    fn local_rows_follow_the_projects_own_order() {
        let peer = mac();
        let mut order = mixed(peer);
        order.move_row(&RowKey::Remote(key(peer, "x")), &RowKey::Local("b".into()));
        assert_eq!(text(&order), "a *x b *y");
        // Something else reordered the sessions on this Mac.
        order.settle(&["b", "a"], &[key(peer, "x"), key(peer, "y")], |_| false);
        assert_eq!(text(&order), "b *x a *y");
    }

    #[test]
    fn a_place_is_kept_while_the_session_is_not_known_to_be_gone() {
        let peer = mac();
        let mut order = mixed(peer);
        order.move_row(&RowKey::Remote(key(peer, "x")), &RowKey::Local("a".into()));
        assert!(!order.settle(&["a", "b"], &[], |_| false));
        assert_eq!(text(&order), "*x a b *y");
        assert!(order.settle(&["a", "b"], &[], |k| k.session_id == "x"));
        assert_eq!(text(&order), "a b *y");
        assert!(order.settle(&["a", "b"], &[], |_| true));
        assert!(order.is_empty(), "no remote session left");
    }

    #[test]
    fn the_order_survives_saving() {
        let peer = mac();
        let order = mixed(peer);
        assert_eq!(RowOrder::from_saved(&order.to_saved()), order);
        let damaged = [SavedRow {
            peer: Some("not a machine".into()),
            session: "x".into(),
        }];
        assert!(RowOrder::from_saved(&damaged).is_empty());
    }

    #[test]
    fn a_place_goes_only_after_a_minute_missing() {
        let peer = mac();
        let k = key(peer, "x");
        let mut missing = Missing::default();
        let start = Instant::now();
        let mut at = |secs, presence| {
            !missing
                .gone([k.clone()], |_| presence, start + Duration::from_secs(secs))
                .is_empty()
        };
        assert!(!at(0, Presence::Missing));
        assert!(!at(59, Presence::Missing));
        assert!(!at(59, Presence::Kept), "it came back");
        assert!(!at(60, Presence::Missing), "so the minute starts again");
        assert!(at(120, Presence::Missing));
        assert!(at(121, Presence::Unpaired), "unpairing does not wait");
    }

    #[test]
    fn a_remote_session_stays_in_its_group() {
        let remote = RowKey::Remote(key(mac(), "x"));
        assert!(may_join(&remote, Some("Review"), Some("review")));
        assert!(may_join(&remote, None, None));
        assert!(!may_join(&remote, Some("review"), Some("build")));
        assert!(!may_join(&remote, Some("review"), None));
        assert!(!may_join(&remote, None, Some("review")));
        let local = RowKey::Local("a".into());
        assert!(may_join(&local, Some("review"), None));
    }
}
