//! Tool-activity classification for the routine rail (DEV-35).
//!
//! Most tool calls in a session are routine reads (Read, Grep, Glob, LS) and
//! shell probes (Bash) — individually low-signal but collectively noisy.
//! Mutations (Write, Edit, diffs) are the opposite: few but high-signal, the
//! things a reviewer actually cares about. This module classifies a tool by
//! name so the renderer can:
//!
//!   * collapse routine calls into a compact, expandable rail,
//!   * keep mutations prominent (never rail-collapsed),
//!   * auto-expand anything that errored, and
//!   * aggregate a run of routine calls into a one-line summary.
//!
//! Pure and name-driven so it is trivially unit-testable and shared between
//! the live document and any future transcript reader.

/// How prominent a tool call should be in the narrative.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolClass {
    /// Low-signal reads/searches/shell — collapse into the rail by default.
    Routine,
    /// Writes/edits/diffs — file mutations, always kept prominent.
    Mutation,
    /// Everything else (task delegation, MCP tools, unknown) — shown, but not
    /// forced prominent.
    Notable,
}

impl ToolClass {
    /// Whether calls of this class collapse into the routine rail by default.
    pub fn is_routine(self) -> bool {
        matches!(self, ToolClass::Routine)
    }

    /// Whether calls of this class must stay prominent (never rail-collapsed).
    #[allow(dead_code)]
    pub fn is_prominent(self) -> bool {
        matches!(self, ToolClass::Mutation)
    }
}

/// Classify a tool by its name. Recognises both Claude's PascalCase names and
/// OpenCode-style snake_case aliases.
pub fn classify_tool(tool_name: &str) -> ToolClass {
    match tool_name {
        // Reads, searches, listings, and shell probes: routine.
        "Read" | "read_file" | "Grep" | "grep" | "Glob" | "glob" | "LS" | "ls" | "Bash"
        | "bash" | "NotebookRead" | "WebFetch" | "WebSearch" => ToolClass::Routine,
        // File mutations: prominent.
        "Write" | "write_file" | "Edit" | "edit_file" | "MultiEdit" | "NotebookEdit" | "Apply"
        | "apply_patch" => ToolClass::Mutation,
        // Delegation, MCP, and anything unknown: notable but not forced.
        _ => ToolClass::Notable,
    }
}

/// Whether a tool block should start collapsed, given its class and whether its
/// result (if any) was an error. Errors always start expanded so failures are
/// never hidden, and a file change is the work itself. Everything else is one
/// line until the reader opens it (DEV-1910).
pub fn default_collapsed(class: ToolClass, is_error: bool) -> bool {
    if is_error {
        return false;
    }
    class != ToolClass::Mutation
}

/// Running summary of a contiguous run of routine tool calls, for the rail
/// header (e.g. "12 reads, 3 searches · parser.rs, ledger.rs, …").
///
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RoutineRailSummary {
    pub reads: u32,
    pub searches: u32,
    pub shell: u32,
    pub other_routine: u32,
    /// The files its shell commands wrote.
    wrote: std::collections::BTreeSet<String>,
    /// Notable targets (file names, patterns) in call order, de-duplicated.
    targets: Vec<String>,
}

impl RoutineRailSummary {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one routine call into the summary.
    pub fn record(&mut self, tool_name: &str, target: Option<&str>) {
        match tool_name {
            "Read" | "read_file" | "NotebookRead" => self.reads += 1,
            "Grep" | "grep" | "Glob" | "glob" | "WebSearch" | "WebFetch" => self.searches += 1,
            "Bash" | "bash" => self.shell += 1,
            _ => self.other_routine += 1,
        }
        if let Some(t) = target {
            let t = condense_target(t);
            if !t.is_empty() && !self.targets.iter().any(|x| x == &t) {
                self.targets.push(t);
            }
        }
    }

    pub fn wrote<'a>(&mut self, files: impl Iterator<Item = &'a str>) {
        self.wrote.extend(files.map(str::to_string));
    }

    pub fn total(&self) -> u32 {
        self.reads + self.searches + self.shell + self.other_routine
    }

    /// One-line rail header. `max_targets` caps how many targets are named
    /// before eliding with "…".
    pub fn headline(&self, max_targets: usize) -> String {
        let mut parts: Vec<String> = Vec::new();
        if self.reads > 0 {
            parts.push(format!("{} read{}", self.reads, plural(self.reads)));
        }
        if self.searches > 0 {
            parts.push(format!(
                "{} search{}",
                self.searches,
                if self.searches == 1 { "" } else { "es" }
            ));
        }
        if self.shell > 0 {
            parts.push(format!("{} shell", self.shell));
        }
        if self.other_routine > 0 {
            parts.push(format!("{} other", self.other_routine));
        }
        // Said first after the counts: it is what the reader looks for.
        match self.wrote.len() {
            0 => {}
            1 => parts.push("1 file changed".to_string()),
            n => parts.push(format!("{n} files changed")),
        }
        let mut head = parts.join(", ");
        if !self.targets.is_empty() && max_targets > 0 {
            let shown = self.targets.len().min(max_targets);
            let mut names = self.targets[..shown].join(", ");
            if self.targets.len() > shown {
                names.push_str(", …");
            }
            head.push_str(" · ");
            head.push_str(&names);
        }
        head
    }
}

/// Reduce a call's target to something that fits on one line.
///
/// The point of the rail is a *single* line standing in for a run of calls.
/// A tool's input summary does not respect that on its own: a `Bash` target is
/// the whole command, heredoc and all, so an unprocessed target turned the
/// summary into a three-line block and gave back the space the aggregation had
/// just saved.
///
/// First line only, and short.
fn condense_target(target: &str) -> String {
    /// Budget in bytes, which is what the shared truncation helper takes.
    const MAX: usize = 28;
    let first = target.lines().next().unwrap_or("").trim();
    if first.len() <= MAX {
        return first.to_string();
    }
    let cut = crate::rich::truncate_to_char_boundary(first, MAX);
    format!("{}…", cut.trim_end())
}

fn plural(n: u32) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_searches_are_routine() {
        for name in [
            "Read",
            "read_file",
            "Grep",
            "Glob",
            "LS",
            "Bash",
            "WebFetch",
        ] {
            assert!(classify_tool(name).is_routine(), "{name} should be routine");
        }
    }

    #[test]
    fn mutations_are_prominent() {
        for name in ["Write", "Edit", "edit_file", "MultiEdit", "apply_patch"] {
            let c = classify_tool(name);
            assert!(c.is_prominent(), "{name} should be prominent");
            assert!(!c.is_routine());
        }
    }

    #[test]
    fn unknown_tools_are_notable_not_routine() {
        let c = classify_tool("mcp__linear__create_issue");
        assert_eq!(c, ToolClass::Notable);
        assert!(!c.is_routine() && !c.is_prominent());
    }

    #[test]
    fn errors_always_start_expanded() {
        // A routine read normally collapses…
        assert!(default_collapsed(ToolClass::Routine, false));
        // …as does a tool Allele doesn't know…
        assert!(default_collapsed(ToolClass::Notable, false));
        // …but not when it errored.
        assert!(!default_collapsed(ToolClass::Routine, true));
        assert!(!default_collapsed(ToolClass::Notable, true));
        // Mutations never rail-collapse.
        assert!(!default_collapsed(ToolClass::Mutation, false));
    }

    #[test]
    fn summary_counts_by_category() {
        let mut s = RoutineRailSummary::new();
        s.record("Read", Some("parser.rs"));
        s.record("Read", Some("ledger.rs"));
        s.record("Grep", Some("TODO"));
        s.record("Bash", None);
        assert_eq!(s.reads, 2);
        assert_eq!(s.searches, 1);
        assert_eq!(s.shell, 1);
        assert_eq!(s.total(), 4);
    }

    #[test]
    fn summary_dedupes_targets_and_elides() {
        let mut s = RoutineRailSummary::new();
        s.record("Read", Some("a.rs"));
        s.record("Read", Some("a.rs")); // dup
        s.record("Read", Some("b.rs"));
        s.record("Read", Some("c.rs"));
        let head = s.headline(2);
        assert!(head.starts_with("4 reads"));
        assert!(head.contains("a.rs, b.rs, …"), "got: {head}");
    }

    #[test]
    fn a_multiline_target_is_reduced_to_one_line() {
        // A Bash target is the whole command. Left alone it turned the rail's
        // single line into a three-line block.
        let mut s = RoutineRailSummary::new();
        s.record(
            "Bash",
            Some("python3 - <<'PY'\nimport pathlib\np = pathlib.Path(\"x\")"),
        );
        let head = s.headline(3);
        assert!(!head.contains('\n'), "the rail is one line: {head:?}");
    }

    #[test]
    fn a_long_target_is_elided_not_wrapped() {
        let mut s = RoutineRailSummary::new();
        s.record(
            "Bash",
            Some("cargo clippy --all-targets --message-format short 2>&1 | grep -E x"),
        );
        let head = s.headline(1);
        assert!(head.contains('…'), "a long target should elide: {head:?}");
        assert!(head.chars().count() < 60, "still short: {head:?}");
    }

    #[test]
    fn targets_differing_only_past_the_cut_dedupe() {
        // Two heredocs whose first line is identical are the same target as
        // far as a one-line summary is concerned.
        let mut s = RoutineRailSummary::new();
        s.record("Bash", Some("python3 - <<'PY'\nfirst script"));
        s.record("Bash", Some("python3 - <<'PY'\nsecond script"));
        assert_eq!(s.shell, 2, "both calls still counted");
        assert_eq!(
            s.headline(5).matches("python3").count(),
            1,
            "but named once"
        );
    }

    #[test]
    fn headline_singularises() {
        let mut s = RoutineRailSummary::new();
        s.record("Read", None);
        assert_eq!(s.headline(0), "1 read");
    }
}
