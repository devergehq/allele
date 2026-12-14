//! Settings search (DEV-1513, frame S7): the box finds settings, not
//! sections.
//!
//! Every pane built from [`super::row::SettingRow`] describes its rows once,
//! as a `&'static [SettingSpec]`, and renders its pane from that list. The
//! same list is the search index, so a row cannot be on screen and missing
//! from search, or the other way round. A pane joins search by listing its
//! specs in [`super::SEARCHABLE`] and answering
//! [`super::SettingsWindowState::setting_row`] for its ids.
//!
//! A pane that has not moved onto rows yet is still found as a whole, by its
//! name and its `Section::keywords`, and its result opens the pane.
//!
//! Results are grouped by [`Scope`]. Only [`Scope::Allele`] exists until
//! DEV-1512 adds workspace and project scopes; those add variants and the
//! rows each scope holds, and the grouping, counting and rendering here
//! already iterate over whatever groups `search` returns.

use std::ops::Range;

use super::Section;

/// One setting as search and its pane know it.
#[derive(Debug)]
pub(crate) struct SettingSpec {
    /// The row's element id. Unique across the window: the pane highlights
    /// the row with it, and results render the row by it.
    pub id: &'static str,
    /// The heading the row sits under in its pane ("Archives").
    pub group: &'static str,
    pub label: &'static str,
    /// The text under the label. Searched, so "trash" finds Keep archives for.
    pub help: &'static str,
    /// The `settings.json` key, when the row has one.
    pub key: Option<&'static str>,
    /// Words people reach for that the label and help do not say ("retention",
    /// "power"). Carried over from the pane's old `Section::keywords`.
    pub keywords: &'static [&'static str],
}

impl SettingSpec {
    /// Every piece of text a query is matched against, lowercased.
    fn haystack(&self, section: Section) -> String {
        let mut text = format!(
            "{}\n{}\n{}\n{}\n{}",
            self.label,
            self.help,
            self.key.unwrap_or_default(),
            self.group,
            section.label()
        );
        for kw in self.keywords {
            text.push('\n');
            text.push_str(kw);
        }
        text.to_lowercase()
    }
}

/// Where a result's value lives. DEV-1512 adds the current workspace and its
/// projects, which sort after Allele in that order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Scope {
    Allele,
}

impl Scope {
    /// The heading over this scope's results.
    pub(super) fn heading(self) -> &'static str {
        match self {
            Scope::Allele => "Allele",
        }
    }
}

/// One search result.
#[derive(Clone, Copy, Debug)]
pub(super) enum Hit {
    /// A setting, shown as its real row.
    Setting {
        section: Section,
        spec: &'static SettingSpec,
    },
    /// A pane not on rows yet, found by its name or keywords.
    Pane { section: Section },
}

impl Hit {
    pub(super) fn section(self) -> Section {
        match self {
            Hit::Setting { section, .. } | Hit::Pane { section } => section,
        }
    }

    /// The row to highlight when this result is opened in its pane.
    pub(super) fn row_id(self) -> Option<&'static str> {
        match self {
            Hit::Setting { spec, .. } => Some(spec.id),
            Hit::Pane { .. } => None,
        }
    }
}

/// The results for one scope.
#[derive(Debug)]
pub(super) struct ScopeGroup {
    pub scope: Scope,
    pub hits: Vec<Hit>,
}

/// Every result, grouped by scope, in the order they are shown.
#[derive(Debug, Default)]
pub(super) struct Results {
    pub groups: Vec<ScopeGroup>,
}

impl Results {
    /// The results in display order, across scopes; ↑ and ↓ walk this.
    pub(super) fn flat(&self) -> impl Iterator<Item = Hit> + '_ {
        self.groups.iter().flat_map(|g| g.hits.iter().copied())
    }

    pub(super) fn len(&self) -> usize {
        self.groups.iter().map(|g| g.hits.len()).sum()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The scope of the result at `cursor` in display order.
    pub(super) fn scope_at(&self, cursor: usize) -> Option<Scope> {
        let mut seen = 0;
        for group in &self.groups {
            seen += group.hits.len();
            if cursor < seen {
                return Some(group.scope);
            }
        }
        None
    }

    /// How many results open `section`, for its count in the nav.
    pub(super) fn count_in(&self, section: Section) -> usize {
        self.flat().filter(|h| h.section() == section).count()
    }

    /// The setting results and the pane results, for the title.
    pub(super) fn counts(&self) -> (usize, usize) {
        self.flat().fold((0, 0), |(s, p), hit| match hit {
            Hit::Setting { .. } => (s + 1, p),
            Hit::Pane { .. } => (s, p + 1),
        })
    }
}

/// The query as search uses it: trimmed and lowercased.
pub(super) fn normalise(query: &str) -> String {
    query.trim().to_lowercase()
}

/// Whether every word of `query` (already normalised) is in `haystack`.
fn matches_all(haystack: &str, query: &str) -> bool {
    let mut words = query.split_whitespace().peekable();
    words.peek().is_some() && words.all(|w| haystack.contains(w))
}

/// How well a spec matches; lower sorts first. The label beats a key or a
/// keyword, which beats the help text.
fn rank(spec: &SettingSpec, query: &str) -> u8 {
    let has = |text: &str| text.to_lowercase().contains(query);
    if has(spec.label) {
        0
    } else if spec.key.is_some_and(has) || spec.keywords.iter().any(|k| has(k)) {
        1
    } else {
        2
    }
}

/// Search `index` for `query`. `index` lists every section in nav order,
/// with its rows when it is on rows and `None` when it is not.
pub(super) fn search(query: &str, index: &[(Section, Option<&'static [SettingSpec]>)]) -> Results {
    let query = normalise(query);
    if query.is_empty() {
        return Results::default();
    }
    let mut ranked: Vec<(u8, usize, Hit)> = Vec::new();
    for (section, specs) in index {
        match specs {
            Some(specs) => {
                for spec in specs.iter() {
                    if matches_all(&spec.haystack(*section), &query) {
                        let hit = Hit::Setting {
                            section: *section,
                            spec,
                        };
                        ranked.push((rank(spec, &query), ranked.len(), hit));
                    }
                }
            }
            None => {
                if section.matches(&query) {
                    // After every setting: a pane result is a pointer, not
                    // the answer.
                    ranked.push((3, ranked.len(), Hit::Pane { section: *section }));
                }
            }
        }
    }
    // Stable on index order within a rank.
    ranked.sort_by_key(|(rank, order, _)| (*rank, *order));
    let hits: Vec<Hit> = ranked.into_iter().map(|(_, _, hit)| hit).collect();
    if hits.is_empty() {
        return Results::default();
    }
    Results {
        groups: vec![ScopeGroup {
            scope: Scope::Allele,
            hits,
        }],
    }
}

/// The byte ranges of `text` to mark for `query` (already normalised): every
/// occurrence of each of its words, merged where they touch. Matched ASCII
/// case-insensitively, so the ranges always fall on character boundaries.
pub(crate) fn highlight_ranges(text: &str, query: &str) -> Vec<Range<usize>> {
    let lower = text.to_ascii_lowercase();
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for word in query.split_whitespace() {
        if word.is_empty() {
            continue;
        }
        let mut from = 0;
        while let Some(at) = lower[from..].find(word) {
            let start = from + at;
            let end = start + word.len();
            ranges.push(start..end);
            from = end;
        }
    }
    ranges.sort_by_key(|r| r.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for r in ranges {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    merged
}

/// Where the keyboard cursor goes from `current` when moving by `delta`
/// through `len` results. Stops at either end.
pub(super) fn step_cursor(current: usize, delta: isize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    current.saturating_add_signed(delta).min(len - 1)
}

/// The specs of a pane grouped under their headings, in the order they first
/// appear. Panes render from this, so they match what search shows.
pub(super) fn grouped(
    specs: &'static [SettingSpec],
) -> Vec<(&'static str, Vec<&'static SettingSpec>)> {
    let mut groups: Vec<(&'static str, Vec<&'static SettingSpec>)> = Vec::new();
    for spec in specs {
        match groups.iter_mut().find(|(g, _)| *g == spec.group) {
            Some((_, rows)) => rows.push(spec),
            None => groups.push((spec.group, vec![spec])),
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    // Not `super::*` from the window: that brings in `gpui::test`.
    use super::{grouped, highlight_ranges, normalise, search, step_cursor, Hit, Scope};
    use crate::settings_window::{search_index, Section, NAV};

    fn ids(query: &str) -> Vec<&'static str> {
        search(query, &search_index())
            .flat()
            .filter_map(Hit::row_id)
            .collect()
    }

    fn panes(query: &str) -> Vec<Section> {
        search(query, &search_index())
            .flat()
            .filter_map(|h| match h {
                Hit::Pane { section } => Some(section),
                Hit::Setting { .. } => None,
            })
            .collect()
    }

    #[test]
    fn trash_finds_keep_archives_for_and_cleanup_paths() {
        let found = ids("trash");
        assert!(found.contains(&"archive-retention"), "{found:?}");
        assert!(found.contains(&"cleanup-paths"), "{found:?}");
    }

    #[test]
    fn trash_finds_only_rows_that_mention_it() {
        // The old search kept the whole Sessions pane; rows that say nothing
        // about trash must not come back with it.
        let found = ids("trash");
        assert!(!found.contains(&"keep-awake"), "{found:?}");
        assert!(!found.contains(&"pull-before-creating"), "{found:?}");
    }

    #[test]
    fn machines_rows_answer_to_their_words() {
        assert_eq!(ids("relay"), ["relay-url"]);
        assert!(ids("pair").contains(&"pair-new"));
        assert!(ids("computer name").contains(&"machine-name"));
        assert_eq!(ids("remote.allow_connections"), ["allow-remote"]);
    }

    #[test]
    fn projects_rows_answer_to_their_words() {
        assert_eq!(ids("git_base_branch"), ["default-base-branch"]);
        assert!(ids("origin").contains(&"default-remote"));
        // A project's own settings have no row of their own, but still find
        // the pane by name.
        assert!(ids("startup").contains(&"project-own-settings"));
        assert!(ids("path").contains(&"project-own-settings"));
    }

    #[test]
    fn a_settings_json_key_alone_finds_its_row() {
        assert_eq!(ids("rest_after_hours"), ["rest-after"]);
        assert_eq!(ids("archive_retention_days"), ["archive-retention"]);
    }

    #[test]
    fn the_query_is_case_and_space_insensitive() {
        assert_eq!(ids("  TRASH "), ids("trash"));
    }

    #[test]
    fn every_word_must_match() {
        assert_eq!(ids("font size"), ["font-size"]);
        assert!(ids("font zzzz").is_empty());
    }

    #[test]
    fn a_label_match_sorts_before_a_help_match() {
        // "Cleanup paths" says "cleanup" in its label; nothing else should
        // come first.
        assert_eq!(ids("cleanup").first(), Some(&"cleanup-paths"));
    }

    #[test]
    fn panes_not_on_rows_are_found_by_their_keywords() {
        // General is the one pane left off rows (its update panel lives in
        // `update::ui`).
        assert_eq!(panes("upgrade"), [Section::General]);
        assert!(ids("upgrade").is_empty());
    }

    #[test]
    fn the_last_panes_answer_with_rows() {
        assert_eq!(ids("traefik").first(), Some(&"base-infra"));
        assert_eq!(ids("external_editor_command"), ["external-editor"]);
        assert!(ids("chrome").contains(&"browser-integration"));
        assert!(ids("passphrase").contains(&"sync-encryption"));
        assert!(ids("haiku").contains(&"naming-claude-model"));
        assert!(ids("default agent").contains(&"default-agent"));
    }

    #[test]
    fn panes_on_rows_are_not_returned_as_panes() {
        assert!(!panes("trash").contains(&Section::Sessions));
        assert!(!panes("sound").contains(&Section::Alerts));
    }

    #[test]
    fn an_empty_query_has_no_results() {
        assert!(search("   ", &search_index()).is_empty());
    }

    #[test]
    fn results_are_grouped_under_allele() {
        let results = search("trash", &search_index());
        let scopes: Vec<Scope> = results.groups.iter().map(|g| g.scope).collect();
        assert_eq!(scopes, [Scope::Allele]);
    }

    #[test]
    fn each_result_knows_its_scope() {
        let results = search("trash", &search_index());
        assert_eq!(results.scope_at(0), Some(Scope::Allele));
        assert_eq!(results.scope_at(results.len()), None);
    }

    #[test]
    fn nav_counts_follow_the_results() {
        let results = search("trash", &search_index());
        assert_eq!(results.count_in(Section::Sessions), 2);
        assert_eq!(results.count_in(Section::Appearance), 0);
    }

    /// Moving the vocabulary from sections onto rows must not lose a word:
    /// each keyword a pane on rows answered to still finds one of its rows.
    #[test]
    fn every_old_section_keyword_still_finds_a_row() {
        for (section, specs) in search_index() {
            let Some(specs) = specs else { continue };
            for kw in section.keywords() {
                let found = search(kw, &[(section, Some(specs))]);
                assert!(
                    !found.is_empty(),
                    "{} no longer finds anything in {}",
                    kw,
                    section.label()
                );
            }
        }
    }

    #[test]
    fn row_ids_are_unique_across_the_window() {
        let mut seen = std::collections::HashSet::new();
        for (_, specs) in search_index() {
            for spec in specs.unwrap_or_default() {
                assert!(seen.insert(spec.id), "{} is used twice", spec.id);
            }
        }
    }

    #[test]
    fn the_index_lists_every_section_in_nav_order() {
        let nav: Vec<Section> = NAV
            .iter()
            .flat_map(|(_, sections)| sections.iter().copied())
            .collect();
        let index: Vec<Section> = search_index().iter().map(|(s, _)| *s).collect();
        assert!(nav == index);
    }

    #[test]
    fn highlights_cover_every_occurrence_of_every_word() {
        let text = "Deleted when a session moves to trash. Trash it.";
        let ranges = highlight_ranges(text, &normalise("Trash"));
        let marked: Vec<&str> = ranges.iter().map(|r| &text[r.clone()]).collect();
        assert_eq!(marked, ["trash", "Trash"]);
    }

    #[test]
    fn touching_highlights_merge() {
        assert_eq!(highlight_ranges("abcd", "ab bc"), vec![0..3_usize]);
    }

    #[test]
    fn highlights_stay_on_character_boundaries() {
        let text = "Ünïcode \u{2318}= trash";
        for r in highlight_ranges(text, "trash") {
            assert!(text.is_char_boundary(r.start) && text.is_char_boundary(r.end));
        }
    }

    #[test]
    fn the_cursor_stops_at_either_end() {
        assert_eq!(step_cursor(0, -1, 3), 0);
        assert_eq!(step_cursor(1, 1, 3), 2);
        assert_eq!(step_cursor(2, 1, 3), 2);
        assert_eq!(step_cursor(5, 0, 0), 0);
    }

    #[test]
    fn groups_keep_the_order_rows_first_appear_in() {
        let sessions = search_index()
            .into_iter()
            .find(|(s, _)| *s == Section::Sessions)
            .and_then(|(_, specs)| specs)
            .unwrap();
        let headings: Vec<&str> = grouped(sessions).iter().map(|(g, _)| *g).collect();
        assert_eq!(
            headings,
            ["New sessions", "Sidebar", "This Mac", "Archives"]
        );
    }
}
