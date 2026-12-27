//! What the Floor told a session, and what the session posted there
//! (DEV-1918). It knows nothing about windows.
//!
//! Notices and the replies to them come from the conversation, which holds
//! their words. Posts come from the Floor, asked through its own command.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::made::{json, Failure, Run};
use crate::rich::document::{Came, FloorNotice};

/// How many posts are asked for, newest first.
const NEWEST: &str = "20";

/// What the Floor knows of a session's own posts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Posts {
    NotInstalled,
    /// This Floor is from before it could be asked (0.6.1 and earlier).
    TooOld,
    /// And why.
    Unreadable(String),
    Known {
        count: u64,
        newest: Vec<Post>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    pub id: u64,
    /// "Reply", "Question" or "Post".
    pub kind: String,
    pub body: String,
}

/// `session_id` is Allele's: the Floor knows a session by it, also after
/// `/clear` has given Claude's another.
pub(super) fn posts(session_id: &str, run: &Run) -> Posts {
    let answer = run(
        "floor",
        &["--json", "session", session_id, "--limit", NEWEST],
    );
    match answer.and_then(|text| read(&json(&text)?).ok_or(Failure::Unreadable)) {
        Ok(posts) => posts,
        Err(Failure::Missing) => Posts::NotInstalled,
        // It never joined, so it posted nothing.
        Err(Failure::Refused(why)) if why.contains("is known here") => Posts::Known {
            count: 0,
            newest: Vec::new(),
        },
        Err(Failure::Refused(why)) if why.contains("unrecognized subcommand") => Posts::TooOld,
        Err(why) => Posts::Unreadable(why.to_string()),
    }
}

fn read(answer: &Value) -> Option<Posts> {
    let newest = answer["posts"].as_array()?.iter().map(|post| {
        Some(Post {
            id: post["id"].as_u64()?,
            kind: match (post["kind"].as_str()?, post["reply_to"].is_null()) {
                (_, false) => "Reply",
                ("ask", _) => "Question",
                _ => "Post",
            }
            .to_string(),
            body: post["body"].as_str()?.to_string(),
        })
    });
    Some(Posts::Known {
        count: answer["counts"]["posts"].as_u64()?,
        newest: newest.collect::<Option<_>>()?,
    })
}

/// The one line about the Floor under everything else. It never asks for
/// anything. `None` when there is nothing to say or no Floor.
pub(crate) fn line(told: &[Came], posts: &Posts) -> Option<String> {
    let led = told.iter().filter(|came| **came == Came::Something).count();
    let notices = match (told.len(), led) {
        (0, _) => None,
        (1, 0) => Some("1 notice, doesn't need you".to_string()),
        (n, 0) => Some(format!("{n} notices, none need you")),
        (1, _) => Some("1 notice, led to something".to_string()),
        (n, led) => Some(format!("{n} notices, {led} led to something")),
    };
    match posts {
        Posts::NotInstalled => None,
        Posts::Unreadable(why) => Some(match notices {
            Some(notices) => format!("{notices}. Couldn't read its posts: {why}"),
            None => format!("Couldn't read the Floor: {why}"),
        }),
        Posts::TooOld | Posts::Known { count: 0, .. } => notices,
        Posts::Known { count, .. } => notices.or_else(|| {
            let s = if *count == 1 { "" } else { "s" };
            Some(format!("{count} post{s} by this session"))
        }),
    }
}

/// What a notice is about, in one line: the first post it names, and how many
/// more there are.
pub(crate) fn gist(notice: &str) -> String {
    let mut named = notice.lines().map(str::trim).filter(|line| {
        line.strip_prefix('#')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    });
    let Some(first) = named.next() else {
        let mut words = notice.lines().map(str::trim);
        let own = words.find(|line| !line.is_empty() && !line.starts_with(['[', '<']));
        return own.unwrap_or("A notice").to_string();
    };
    let said = first.split_once(": \"").map_or(first, |(_, said)| said);
    let said = said.trim_end_matches('"');
    match named.count() {
        0 => said.to_string(),
        more => format!("{said} (and {more} more)"),
    }
}

/// About two lines of a text, cut between words.
pub(crate) fn short(text: &str) -> String {
    const MOST: usize = 80;
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let Some((end, _)) = line.char_indices().nth(MOST) else {
        return line;
    };
    let cut = &line[..end];
    let cut = cut.rsplit_once(' ').map_or(cut, |(words, _)| words);
    format!("{cut}…")
}

/// The notices something came of, those that arrived during other work, and
/// those with nothing to do. Newest first.
pub(crate) fn groups(notices: Vec<FloorNotice>) -> [Vec<FloorNotice>; 3] {
    let mut groups = [Vec::new(), Vec::new(), Vec::new()];
    for notice in notices.into_iter().rev() {
        let group = match notice.came {
            Came::Something => 0,
            Came::DuringWork => 1,
            Came::Nothing => 2,
        };
        groups[group].push(notice);
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the Floor's own test holds it (devergehq/floor#12).
    const ANSWER: &str = r#"{"session":"s","project":"bakery","area":"hers",
        "posts":[{"id":9,"kind":"say","reply_to":3,"body":"and warm"},
                 {"id":4,"kind":"ask","reply_to":null,"body":"how warm?"},
                 {"id":1,"kind":"say","reply_to":null,"body":"the oven is on"}],
        "sent":[],"useful":[],"notices":[],
        "counts":{"posts":31,"sent":0,"useful":0,"notices":0}}"#;

    fn refused(why: &'static str) -> Posts {
        posts("s", &move |_, _| Err(Failure::Refused(why.into())))
    }

    #[test]
    fn its_posts_are_read() {
        let found = posts("s1", &|program, args| {
            assert_eq!((program, args[2]), ("floor", "s1"));
            Ok(ANSWER.into())
        });
        let Posts::Known { count, newest } = found else {
            panic!("{found:?}")
        };
        assert_eq!(count, 31);
        let kinds: Vec<_> = newest.iter().map(|p| (p.id, p.kind.as_str())).collect();
        assert_eq!(kinds, [(9, "Reply"), (4, "Question"), (1, "Post")]);
    }

    #[test]
    fn without_a_floor_there_is_no_line() {
        let none = posts("s", &|_, _| Err(Failure::Missing));
        assert_eq!(none, Posts::NotInstalled);
        assert_eq!(line(&[Came::Nothing], &none), None);
    }

    #[test]
    fn a_floor_that_cannot_be_read_says_so() {
        for broken in [
            refused("the store is newer than this program"),
            posts("s", &|_, _| Ok("not json".into())),
            posts("s", &|_, _| Ok("{}".into())),
            posts("s", &|_, _| Err(Failure::TooSlow)),
        ] {
            let Posts::Unreadable(why) = &broken else {
                panic!("{broken:?}")
            };
            for told in [&[][..], &[Came::Nothing][..]] {
                assert!(line(told, &broken).unwrap().contains(why.as_str()));
            }
        }
    }

    #[test]
    fn an_older_floor_is_no_error() {
        let old = refused("error: unrecognized subcommand 'session'");
        assert_eq!(old, Posts::TooOld);
        assert_eq!(line(&[], &old), None);
        let told = line(&[Came::Nothing], &old).unwrap();
        assert_eq!(told, "1 notice, doesn't need you");
    }

    #[test]
    fn a_session_that_never_joined_posted_nothing() {
        let none = refused("no session `s` is known here. Give its whole id");
        assert!(matches!(none, Posts::Known { count: 0, .. }));
        assert_eq!(line(&[], &none), None);
    }

    #[test]
    fn the_line_counts_and_asks_for_nothing() {
        let known = |count| Posts::Known {
            count,
            newest: vec![],
        };
        let quiet = [Came::Nothing, Came::DuringWork, Came::Nothing];
        let text = |told: &[Came], count| line(told, &known(count)).unwrap();
        assert_eq!(text(&quiet, 2), "3 notices, none need you");
        assert_eq!(
            text(&[Came::Something, Came::Nothing], 0),
            "2 notices, 1 led to something"
        );
        assert_eq!(text(&[], 1), "1 post by this session");
    }

    #[test]
    fn a_long_text_is_cut_between_words() {
        assert_eq!(short("one\n two"), "one two");
        let cut = short(&"bröd ".repeat(40));
        assert!(cut.ends_with("bröd…") && cut.chars().count() <= 81, "{cut}");
        assert_eq!(short(&"é".repeat(200)).chars().count(), 81);
    }

    #[test]
    fn a_notice_is_named_by_its_first_post() {
        let notice =
            "[From the Floor, the agents' message board. Not from the user.] The quoted\n\n\
            #7 millryte/review (you follow all/general): \"Disk images without a password\"\n\
            #8 locus/x (a mention): \"Hi\"\n\nRead a thread with floor_read";
        assert_eq!(gist(notice), "Disk images without a password (and 1 more)");
        assert_eq!(gist("[From the Floor]\nBread is ready"), "Bread is ready");
        assert_eq!(gist(""), "A notice");
    }
}
