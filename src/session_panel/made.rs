//! What a session has made so far (DEV-1914): its pull requests, and what the
//! desks recorded about them.
//!
//! Each tool is asked through its own command. A tool that fails says so in
//! its row, so a row that is missing always means there was nothing to show.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::facts::Made;
use super::floor::Posts;

/// How long a tool may take to answer.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);

/// Pull requests asked about, newest first. Each costs a call to GitHub.
pub(crate) const MOST_PULL_REQUESTS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tone {
    Plain,
    Good,
    /// Something here waits for the user.
    Attention,
    Bad,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Opens {
    Url(String),
    ChangesPanel,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    pub label: String,
    pub value: String,
    pub tone: Tone,
    pub opens: Option<Opens>,
}

impl Row {
    fn new(label: impl Into<String>, value: impl Into<String>, tone: Tone) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            tone,
            opens: None,
        }
    }

    fn opening(mut self, url: impl Into<String>) -> Self {
        self.opens = Some(Opens::Url(url.into()));
        self
    }

    fn failed(label: impl Into<String>, why: &Failure) -> Self {
        Self::new(label, why.to_string(), Tone::Bad)
    }
}

/// Which session to ask about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Asked {
    /// Allele's id for the session.
    pub session_id: String,
    pub claude_session_id: String,
    pub clone: Option<PathBuf>,
    /// The pull requests its transcript names, oldest first.
    pub pull_requests: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum Failure {
    #[error("not installed")]
    Missing,
    #[error("no answer in {} s", ANSWER_WITHIN.as_secs())]
    TooSlow,
    #[error("couldn't check: {0}")]
    Refused(String),
    #[error("couldn't read its answer")]
    Unreadable,
}

/// Runs one command and returns what it printed. A seam for the tests.
pub(super) type Run<'a> = dyn Fn(&str, &[&str]) -> Result<String, Failure> + Sync + 'a;

/// Ask every tool, at the same time. Blocks for as long as the slowest takes,
/// so never on the UI thread.
pub(crate) fn gather(asked: &Asked) -> Made {
    let branch = asked.clone.as_deref().and_then(crate::git::current_branch);
    let ticket = branch.and_then(|branch| ticket_in(&branch));
    std::thread::scope(|scope| {
        let posts = scope.spawn(|| super::floor::posts(&asked.session_id, &run));
        let rows = gather_with(asked, ticket.as_deref(), &run);
        let posts = posts.join();
        let posts = posts.unwrap_or_else(|_| Posts::Unreadable(Failure::Unreadable.to_string()));
        Made { rows, posts }
    })
}

fn gather_with(asked: &Asked, ticket: Option<&str>, run: &Run) -> Vec<Row> {
    let newest: Vec<&str> = asked
        .pull_requests
        .iter()
        .rev()
        .take(MOST_PULL_REQUESTS)
        .map(String::as_str)
        .collect();
    let mut rows = Vec::new();
    let mut desks = Vec::new();
    std::thread::scope(|scope| {
        let pulls: Vec<_> = newest
            .iter()
            .map(|url| scope.spawn(|| pull_request(url, run)))
            .collect();
        let drafting = scope.spawn(|| drafting_desk(asked, ticket, run));
        let review = scope.spawn(|| newest.first().map_or(Ok(None), |url| review_desk(url, run)));
        let rules = scope.spawn(|| rulebook(asked, run));
        rows.extend(pulls.into_iter().filter_map(|pull| pull.join().ok()));
        desks.push(("Drafting Desk", drafting.join()));
        desks.push(("Review Desk", review.join()));
        desks.push(("Rulebook", rules.join()));
    });
    let earlier = asked.pull_requests.len() - newest.len();
    if earlier > 0 {
        rows.push(Row::new(
            "Earlier pull requests",
            earlier.to_string(),
            Tone::Plain,
        ));
    }

    // The desks come together or not at all. Someone who has none of them
    // doesn't need to be told so three times.
    let none_installed = desks
        .iter()
        .all(|(_, found)| matches!(found, Ok(Err(Failure::Missing)) | Ok(Ok(None))))
        && desks
            .iter()
            .any(|(_, found)| matches!(found, Ok(Err(Failure::Missing))));
    for (label, found) in desks {
        match found {
            Ok(Ok(row)) => rows.extend(row),
            Ok(Err(Failure::Missing)) if none_installed => {}
            Ok(Err(why)) => rows.push(Row::failed(label, &why)),
            Err(_) => rows.push(Row::failed(label, &Failure::Unreadable)),
        }
    }
    rows
}

fn run(program: &str, args: &[&str]) -> Result<String, Failure> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let answer = crate::rt::block_on(async {
        tokio::time::timeout(ANSWER_WITHIN, command.output())
            .await
            .map_err(|_| Failure::TooSlow)
    })?;
    let output = answer.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => Failure::Missing,
        _ => Failure::Refused(e.to_string()),
    })?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    // The Floor gives its reason as JSON, where its answer would be.
    let answer: Option<Value> = serde_json::from_slice(&output.stdout).ok();
    if let Some(why) = answer.as_ref().and_then(|a| a["error"].as_str()) {
        return Err(Failure::Refused(why.to_string()));
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let first = said.lines().find(|line| !line.trim().is_empty());
    Err(Failure::Refused(match first {
        Some(line) => line.trim().to_string(),
        None => format!("{program} failed ({})", output.status),
    }))
}

pub(super) fn json(text: &str) -> Result<Value, Failure> {
    serde_json::from_str(text).map_err(|_| Failure::Unreadable)
}

// ── Pull requests ────────────────────────────────────────────────

/// `owner/repo` and the number in a pull request's address.
fn repo_and_number(url: &str) -> Option<(String, u64)> {
    let mut parts = url.strip_prefix("https://")?.split('/').skip(1);
    let (owner, repo) = (parts.next()?, parts.next()?);
    let number = (parts.next()? == "pull").then(|| parts.next())??;
    Some((format!("{owner}/{repo}"), number.parse().ok()?))
}

fn pull_request(url: &str, run: &Run) -> Row {
    let label = match repo_and_number(url) {
        Some((_, number)) => format!("Pull request {number}"),
        None => "Pull request".to_string(),
    };
    let fields = "state,isDraft,statusCheckRollup";
    // `--` because the address comes from the transcript, and one that began
    // with a dash would be read as an option.
    let found = run("gh", &["pr", "view", "--json", fields, "--", url])
        .and_then(|text| json(&text))
        .and_then(|pull| pull_request_state(&pull));
    match found {
        Ok((value, tone)) => Row::new(label, value, tone).opening(url),
        Err(why) => Row::failed(label, &why).opening(url),
    }
}

fn pull_request_state(pull: &Value) -> Result<(String, Tone), Failure> {
    match pull["state"].as_str() {
        Some("MERGED") => return Ok(("Merged".into(), Tone::Good)),
        Some("CLOSED") => return Ok(("Closed".into(), Tone::Plain)),
        Some("OPEN") => {}
        _ => return Err(Failure::Unreadable),
    }
    let open = if pull["isDraft"].as_bool() == Some(true) {
        "Draft"
    } else {
        "Open"
    };
    let checks = pull["statusCheckRollup"].as_array();
    let (said, tone) = checks_state(checks.ok_or(Failure::Unreadable)?);
    // Many repositories skip most checks on a draft, so a draft is never shown
    // as good to go.
    let tone = match (open, tone) {
        ("Draft", Tone::Good) => Tone::Plain,
        (_, tone) => tone,
    };
    Ok((format!("{open}, {said}"), tone))
}

/// How a pull request's checks stand. Only a check that says it succeeded
/// counts as passed: one that is unknown, or never ran, does not.
fn checks_state(checks: &[Value]) -> (String, Tone) {
    // A check that ran twice is listed twice, and the later one counts.
    let mut latest: std::collections::BTreeMap<&str, (&str, &str)> = Default::default();
    for check in checks {
        let name = check["name"].as_str().or(check["context"].as_str());
        let at = check["startedAt"].as_str().unwrap_or_default();
        let done = [&check["conclusion"], &check["state"]];
        let result = done
            .iter()
            .filter_map(|v| v.as_str())
            .find(|v| !v.is_empty());
        let entry = latest.entry(name.unwrap_or_default()).or_insert(("", ""));
        if at >= entry.0 {
            *entry = (at, result.unwrap_or("PENDING"));
        }
    }
    let (mut passed, mut running, mut failed) = (0, 0, 0);
    for (_, result) in latest.values() {
        match *result {
            "SUCCESS" => passed += 1,
            "SKIPPED" | "NEUTRAL" => {}
            "PENDING" | "EXPECTED" => running += 1,
            _ => failed += 1,
        }
    }
    let checks = |n: usize| if n == 1 { "check" } else { "checks" };
    if failed > 0 {
        (format!("{failed} {} failed", checks(failed)), Tone::Bad)
    } else if running > 0 {
        (
            format!("{running} {} running", checks(running)),
            Tone::Plain,
        )
    } else if passed > 0 {
        (format!("{passed} {} passed", checks(passed)), Tone::Good)
    } else {
        ("no checks ran".into(), Tone::Plain)
    }
}

// ── The desks ────────────────────────────────────────────────────

/// The ticket a branch is named after: `feature/dev-1914` is DEV-1914.
fn ticket_in(branch: &str) -> Option<String> {
    let last = branch.trim().rsplit('/').next()?;
    let mut parts = last.split('-');
    let (team, number) = (parts.next()?, parts.next()?);
    let named = !team.is_empty()
        && team.chars().all(|c| c.is_ascii_alphabetic())
        && !number.is_empty()
        && number.chars().all(|c| c.is_ascii_digit());
    named.then(|| format!("{team}-{number}").to_uppercase())
}

fn drafting_desk(asked: &Asked, ticket: Option<&str>, run: &Run) -> Result<Option<Row>, Failure> {
    let list = json(&run("drafting-desk", &["session", "list"])?)?;
    let sessions = list["sessions"].as_array().ok_or(Failure::Unreadable)?;
    let ours = sessions.iter().find(|s| {
        let pull = s["pr_url"].as_str();
        let source = s["source_ref"].as_str();
        pull.is_some_and(|url| asked.pull_requests.iter().any(|p| p == url))
            || source.is_some_and(|source| Some(source) == ticket)
    });
    let Some(ours) = ours else {
        return Ok(None);
    };
    let waiting = ours["needs_you"].as_u64().ok_or(Failure::Unreadable)?;
    let row = if waiting > 0 {
        Row::new(
            "Drafting Desk",
            format!("{waiting} to confirm"),
            Tone::Attention,
        )
    } else {
        Row::new("Drafting Desk", "Nothing to confirm", Tone::Plain)
    };
    Ok(Some(match ours["slug"].as_str() {
        Some(slug) => row.opening(format!("http://127.0.0.1:7341/sessions/{slug}")),
        None => row,
    }))
}

fn review_desk(url: &str, run: &Run) -> Result<Option<Row>, Failure> {
    let Some((repo, number)) = repo_and_number(url) else {
        return Ok(None);
    };
    let number = number.to_string();
    let args = ["review", "find", "--json", "--repo", &repo, "--pr", &number];
    let found = json(&run("review-desk", &args)?)?;
    let reviews = found["reviews"].as_array().ok_or(Failure::Unreadable)?;
    // Newest round first.
    let Some(newest) = reviews.first() else {
        return Ok(None);
    };
    let round = newest["round"].as_u64().ok_or(Failure::Unreadable)?;
    let stands = if !newest["github_review_id"].is_null() {
        "posted"
    } else if !newest["dismissed_at"].is_null() {
        "dismissed"
    } else if newest["started"].as_bool() == Some(true) {
        "in progress"
    } else {
        "not started"
    };
    let row = Row::new(
        "Review Desk",
        format!("Round {round}, {stands}"),
        Tone::Plain,
    );
    Ok(Some(match newest["id"].as_u64() {
        Some(id) => row.opening(format!("http://127.0.0.1:7777/reviews/{id}")),
        None => row,
    }))
}

fn rulebook(asked: &Asked, run: &Run) -> Result<Option<Row>, Failure> {
    let found = json(&run("rulebook", &["list", "--json"])?)?;
    let rules = found["list"].as_array().ok_or(Failure::Unreadable)?;
    let used = rules
        .iter()
        .filter(|rule| {
            let uses = rule["applied"].as_array().into_iter().flatten();
            uses.filter_map(|used| used["by"].as_str())
                .any(|by| is_this_session(by, asked))
        })
        .count();
    let value = match used {
        0 => return Ok(None),
        1 => "1 rule changed something".to_string(),
        n => format!("{n} rules changed something"),
    };
    let row = Row::new("Rulebook", value, Tone::Plain);
    Ok(Some(row.opening("http://127.0.0.1:4778/rules")))
}

/// Sessions sign with their whole id, or with their project and the first
/// eight characters of it.
fn is_this_session(by: &str, asked: &Asked) -> bool {
    [&asked.session_id, &asked.claude_session_id]
        .into_iter()
        .filter_map(|id| Some((id, id.get(..8)?)))
        .any(|(id, short)| by.contains(id.as_str()) || by.ends_with(&format!("/{short}")))
}

/// The pull requests a transcript names, oldest first. Each gets a record of
/// its own, written again and again.
pub(super) fn pull_requests_in(transcript: &std::path::Path) -> Vec<String> {
    use std::io::BufRead as _;
    let Ok(file) = std::fs::File::open(transcript) else {
        return Vec::new();
    };
    let mut named = Vec::new();
    for line in std::io::BufReader::new(file).lines() {
        let Ok(line) = line else { break };
        // Most lines are something else, and can be very long.
        if !line.contains("\"pr-link\"") {
            continue;
        }
        let Ok(record) = json(&line) else { continue };
        let url = record["prUrl"].as_str().map(str::to_string);
        let ours = record["type"].as_str() == Some("pr-link");
        named.extend(url.filter(|url| ours && !named.contains(url)));
    }
    named
}

// ── Files ────────────────────────────────────────────────────────

/// What the working copy holds that no commit does.
pub(crate) fn files_changed(
    files: &[crate::git::ChangedFile],
    stats: &crate::git::LineStats,
    error: Option<&str>,
) -> Option<Row> {
    let mut row = if let Some(error) = error {
        Row::new("Files changed", error, Tone::Bad)
    } else if files.is_empty() {
        return None;
    } else {
        // A file staged and then changed again is listed twice.
        let paths: std::collections::HashSet<_> = files.iter().map(|f| &f.path).collect();
        let mut value = format!("{} not committed", paths.len());
        let (added, removed) = stats.values().fold((0, 0), |(a, r), stat| {
            (a + stat.added as usize, r + stat.removed as usize)
        });
        if added + removed > 0 {
            value.push_str(&format!(", +{added} −{removed}"));
        }
        Row::new("Files changed", value, Tone::Plain)
    };
    row.opens = Some(Opens::ChangesPanel);
    Some(row)
}

/// Under the pull requests, as in the design.
pub(crate) fn add_files(rows: &mut Vec<Row>, files: Option<Row>) {
    let at = rows.iter().take_while(|r| r.label.contains("ull request"));
    let at = at.count();
    rows.splice(at..at, files);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PULL: &str = "https://github.com/devergehq/allele/pull/384";

    fn asked(pull_requests: &[&str]) -> Asked {
        Asked {
            session_id: "1c564b98-846d-46b6-a259-4a42d6a6c766".into(),
            claude_session_id: "77777777-846d-46b6-a259-4a42d6a6c766".into(),
            clone: Some("/clone".into()),
            pull_requests: pull_requests.iter().map(|s| s.to_string()).collect(),
        }
    }

    /// Every tool installed, with nothing to say about this session.
    fn quiet(program: &str, _args: &[&str]) -> Result<String, Failure> {
        Ok(match program {
            "gh" => json!({"state": "MERGED", "isDraft": false, "statusCheckRollup": []}),
            "drafting-desk" => json!({"sessions": []}),
            "review-desk" => json!({"reviews": []}),
            "rulebook" => json!({"list": []}),
            _ => unreachable!("{program}"),
        }
        .to_string())
    }

    fn find<'a>(rows: &'a [Row], label: &str) -> &'a Row {
        rows.iter().find(|r| r.label == label).unwrap()
    }

    fn check(name: &str, at: &str, conclusion: &str) -> Value {
        json!({"name": name, "startedAt": at, "conclusion": conclusion})
    }

    #[test]
    fn nothing_to_show_is_no_row() {
        assert_eq!(gather_with(&asked(&[]), Some("DEV-1914"), &quiet), []);
    }

    #[test]
    fn a_pull_request_says_where_it_stands_and_opens() {
        let rows = gather_with(&asked(&[PULL]), Some("DEV-1914"), &quiet);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "Pull request 384");
        assert_eq!(rows[0].value, "Merged");
        assert_eq!(rows[0].opens, Some(Opens::Url(PULL.into())));
    }

    #[test]
    fn only_a_check_that_succeeded_counts_as_passed() {
        let said = |checks: &[Value]| checks_state(checks).0;
        assert_eq!(said(&[]), "no checks ran");
        assert_eq!(said(&[check("a", "1", "SKIPPED")]), "no checks ran");
        assert_eq!(said(&[check("a", "1", "SUCCESS")]), "1 check passed");
        let running = [check("a", "1", "SUCCESS"), check("b", "1", "")];
        assert_eq!(said(&running), "1 check running");
        let unknown = [check("a", "1", "SUCCESS"), check("b", "1", "STALE")];
        assert_eq!(checks_state(&unknown), ("1 check failed".into(), Tone::Bad));
        let status = json!({"context": "c", "state": "SUCCESS"});
        assert_eq!(said(&[status]), "1 check passed");
    }

    #[test]
    fn a_draft_never_looks_good_to_go() {
        let checks = [check("a", "1", "SUCCESS"), check("b", "1", "SKIPPED")];
        let mut pull = json!({"state": "OPEN", "isDraft": true, "statusCheckRollup": checks});
        let said = pull_request_state(&pull).unwrap();
        assert_eq!(said, ("Draft, 1 check passed".into(), Tone::Plain));
        pull["isDraft"] = json!(false);
        assert_eq!(pull_request_state(&pull).unwrap().1, Tone::Good);
        pull["state"] = json!("SOMETHING NEW");
        assert!(pull_request_state(&pull).is_err());
    }

    #[test]
    fn the_later_run_of_a_check_counts() {
        let rerun = [check("a", "2", "SUCCESS"), check("a", "1", "FAILURE")];
        assert_eq!(checks_state(&rerun).0, "1 check passed");
        let broke = [check("a", "1", "SUCCESS"), check("a", "2", "FAILURE")];
        assert_eq!(checks_state(&broke).0, "1 check failed");
    }

    #[test]
    fn a_tool_that_fails_says_so_in_its_row() {
        let rows = gather_with(
            &asked(&[PULL]),
            Some("DEV-1914"),
            &|program, args| match program {
                "gh" => Err(Failure::Refused("not signed in".into())),
                "review-desk" => Err(Failure::Missing),
                "rulebook" => Ok("not json".into()),
                _ => quiet(program, args),
            },
        );
        assert_eq!(rows[0].value, "couldn't check: not signed in");
        assert_eq!(rows[0].tone, Tone::Bad);
        assert_eq!(find(&rows, "Review Desk").value, "not installed");
        assert_eq!(find(&rows, "Rulebook").value, "couldn't read its answer");
    }

    #[test]
    fn someone_without_the_desks_is_not_told_so() {
        let rows = gather_with(
            &asked(&[PULL]),
            Some("DEV-1914"),
            &|program, args| match program {
                "gh" => quiet(program, args),
                _ => Err(Failure::Missing),
            },
        );
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn the_desks_are_matched_to_this_session() {
        let rows = gather_with(
            &asked(&[PULL]),
            Some("DEV-1914"),
            &|program, args| match program {
                "drafting-desk" => Ok(json!({"sessions": [
                    {"slug": "other", "source_ref": "DEV-1", "pr_url": null, "needs_you": 9},
                    {"slug": "ours", "source_ref": "DEV-1914", "pr_url": null, "needs_you": 2},
                ]})
                .to_string()),
                "review-desk" => {
                    assert!(args.contains(&"devergehq/allele") && args.contains(&"384"));
                    let newest = json!({"id": 8, "round": 2, "started": true,
                    "github_review_id": null, "dismissed_at": null});
                    Ok(json!({ "reviews": [newest] }).to_string())
                }
                "rulebook" => Ok(json!({"list": [
                    {"applied": [{"by": "allele/1c564b98"}, {"by": "allele/1c564b98"}]},
                    {"applied": [{"by": "claude 77777777-846d-46b6-a259-4a42d6a6c766"}]},
                    {"applied": [{"by": "email-client/5053aab3"}]},
                ]})
                .to_string()),
                _ => quiet(program, args),
            },
        );
        let desk = find(&rows, "Drafting Desk");
        assert_eq!(desk.value, "2 to confirm");
        assert_eq!(desk.tone, Tone::Attention);
        let at = "http://127.0.0.1:7341/sessions/ours";
        assert_eq!(desk.opens, Some(Opens::Url(at.into())));
        assert_eq!(find(&rows, "Review Desk").value, "Round 2, in progress");
        assert_eq!(find(&rows, "Rulebook").value, "2 rules changed something");
    }

    #[test]
    fn many_pull_requests_are_counted_not_dropped() {
        let urls: Vec<String> = (1..=6).map(|n| format!("{}{n}", &PULL[..41])).collect();
        let urls: Vec<&str> = urls.iter().map(String::as_str).collect();
        let rows = gather_with(&asked(&urls), Some("DEV-1914"), &quiet);
        assert_eq!(rows[0].label, "Pull request 6");
        assert_eq!(rows.len(), MOST_PULL_REQUESTS + 1);
        assert_eq!(find(&rows, "Earlier pull requests").value, "2");
    }

    #[test]
    fn a_branch_names_its_ticket() {
        assert_eq!(ticket_in("feature/dev-1914\n").as_deref(), Some("DEV-1914"));
        assert_eq!(ticket_in("MOB-12-some-words").as_deref(), Some("MOB-12"));
        assert_eq!(ticket_in("master"), None);
        assert_eq!(ticket_in("allele/session/1c564b98"), None);
        assert_eq!(ticket_in("release-0"), Some("RELEASE-0".into()));
    }

    #[test]
    fn a_program_that_is_not_there_is_missing() {
        let found = run("allele-no-such-program", &[]);
        assert!(matches!(found, Err(Failure::Missing)));
        let refused = run("sh", &["-c", "echo >&2; echo no >&2; exit 3"]);
        assert_eq!(refused.unwrap_err().to_string(), "couldn't check: no");
    }

    /// Asks the real tools: `ALLELE_SESSION=<id> ALLELE_PULLS=<url>,<url>
    /// cargo test ask_the_real -- --ignored --nocapture`.
    #[test]
    fn a_reason_given_as_json_is_read() {
        let script = r#"echo '{"error":"no session is known here"}'; exit 1"#;
        let why = run("sh", &["-c", script]).unwrap_err();
        assert!(
            why.to_string().ends_with("no session is known here"),
            "{why}"
        );
    }

    #[test]
    #[ignore]
    fn ask_the_real_tools() {
        let id = std::env::var("ALLELE_SESSION").unwrap();
        let pulls = std::env::var("ALLELE_PULLS").unwrap_or_default();
        let asked = Asked {
            session_id: id.clone(),
            claude_session_id: id,
            clone: std::env::current_dir().ok(),
            pull_requests: pulls.split(',').map(str::to_string).collect(),
        };
        let started = std::time::Instant::now();
        for row in gather(&asked).rows {
            println!("{row:?}");
        }
        println!("took {:?}", started.elapsed());
    }
}
