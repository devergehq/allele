//! Finding things in a conversation (DEV-31).
//!
//!   * [`NarrativeIndex`]: what each block says, for search, and the blocks a
//!     reader goes to: your messages, Claude's replies and what failed
//!     (DEV-2046).
//!   * [`UnreadTracker`]: where the reader last caught up to, and what is
//!     unread since.
//!
//! Neither knows of any view, so both are tested directly.

use super::document::BlockId;

/// What a reader goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JumpKind {
    Yours,
    Reply,
    Failed,
}

/// One indexed block.
struct Entry {
    id: BlockId,
    text_lower: String,
}

#[derive(Default)]
pub struct NarrativeIndex {
    entries: Vec<Entry>,
    /// Each in the order of the conversation.
    yours: Vec<BlockId>,
    replies: Vec<BlockId>,
    failed: Vec<BlockId>,
}

impl NarrativeIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record what a block says.
    pub fn record(&mut self, id: BlockId, text: &str) {
        self.entries.push(Entry {
            id,
            text_lower: text.to_lowercase(),
        });
    }

    /// A block says something else now.
    pub fn rewrite(&mut self, id: BlockId, text: &str) {
        for entry in self.entries.iter_mut().rev().filter(|e| e.id == id).take(1) {
            entry.text_lower = text.to_lowercase();
        }
    }

    /// A block to go to. A call fails after later ones were made, so this may
    /// come out of order.
    pub fn mark(&mut self, id: BlockId, kind: JumpKind) {
        let points = match kind {
            JumpKind::Yours => &mut self.yours,
            JumpKind::Reply => &mut self.replies,
            JumpKind::Failed => &mut self.failed,
        };
        if let Err(at) = points.binary_search(&id) {
            points.insert(at, id);
        }
    }

    pub fn points(&self, kind: JumpKind) -> &[BlockId] {
        match kind {
            JumpKind::Yours => &self.yours,
            JumpKind::Reply => &self.replies,
            JumpKind::Failed => &self.failed,
        }
    }

    /// Case-insensitive substring search. Returns the matching blocks in
    /// order. An empty query matches nothing (not everything).
    pub fn search(&self, query: &str) -> Vec<BlockId> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Vec::new();
        }
        let found = self.entries.iter().filter(|e| e.text_lower.contains(&q));
        found.map(|e| e.id).collect()
    }
}

/// "Since last viewed" model. Tracks the highest sequence the reader has caught
/// up to; everything strictly after it is unread.
#[derive(Debug, Default, Clone, Copy)]
pub struct UnreadTracker {
    /// Highest `seq` marked viewed, or `None` if nothing has been viewed.
    last_viewed: Option<usize>,
}

impl UnreadTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Restore a persisted marker (e.g. from session metadata).
    pub fn restore(last_viewed: Option<usize>) -> Self {
        Self { last_viewed }
    }

    pub fn last_viewed(&self) -> Option<usize> {
        self.last_viewed
    }

    /// Whether `seq` is unread (strictly after the last-viewed marker).
    pub fn is_unread(&self, seq: usize) -> bool {
        match self.last_viewed {
            Some(v) => seq > v,
            None => true,
        }
    }

    /// The first unread `seq` given the current highest sequence in the doc,
    /// or `None` when fully caught up. `highest_seq` is the last valid seq.
    pub fn first_unread(&self, highest_seq: Option<usize>) -> Option<usize> {
        let highest = highest_seq?;
        match self.last_viewed {
            Some(v) if v >= highest => None,
            Some(v) => Some(v + 1),
            None => Some(0),
        }
    }

    /// Count of unread entries given the highest seq present.
    pub fn unread_count(&self, highest_seq: Option<usize>) -> usize {
        let Some(highest) = highest_seq else { return 0 };
        match self.last_viewed {
            Some(v) if v >= highest => 0,
            Some(v) => highest - v,
            None => highest + 1,
        }
    }

    /// Mark everything up to and including `seq` as viewed. Never moves the
    /// marker backwards.
    pub fn mark_viewed(&mut self, seq: usize) {
        self.last_viewed = Some(match self.last_viewed {
            Some(v) => v.max(seq),
            None => seq,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_is_case_insensitive_substring() {
        let mut index = NarrativeIndex::new();
        index.record(0, "Fix the parser bug");
        index.record(3, "wrote a file");
        assert_eq!(index.search("PARSER"), [0]);
        assert!(index.search("  ").is_empty());
        assert!(index.search("bread").is_empty());
    }

    #[test]
    fn points_are_in_order_and_there_once() {
        let mut index = NarrativeIndex::new();
        for id in [4, 9, 2, 4] {
            index.mark(id, JumpKind::Failed);
        }
        assert_eq!(index.points(JumpKind::Failed), [2, 4, 9]);
        assert!(index.points(JumpKind::Yours).is_empty());
    }

    #[test]
    fn unread_tracker_defaults_everything_unread() {
        let t = UnreadTracker::new();
        assert!(t.is_unread(0));
        assert_eq!(t.unread_count(Some(4)), 5); // seqs 0..=4
        assert_eq!(t.first_unread(Some(4)), Some(0));
    }

    #[test]
    fn unread_tracker_marks_and_counts() {
        let mut t = UnreadTracker::new();
        t.mark_viewed(2);
        assert!(!t.is_unread(2));
        assert!(t.is_unread(3));
        assert_eq!(t.unread_count(Some(5)), 3); // 3,4,5
        assert_eq!(t.first_unread(Some(5)), Some(3));
        // Fully caught up.
        t.mark_viewed(5);
        assert_eq!(t.unread_count(Some(5)), 0);
        assert_eq!(t.first_unread(Some(5)), None);
    }

    #[test]
    fn mark_viewed_never_moves_backwards() {
        let mut t = UnreadTracker::new();
        t.mark_viewed(5);
        t.mark_viewed(2);
        assert_eq!(t.last_viewed(), Some(5));
    }
}
