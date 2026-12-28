//! The short coloured tag that says which paired Mac a session runs on
//! (DEV-2029).
//!
//! One or two letters and a colour, kept with the paired Mac in `peers.json`.
//! It is this Mac's own label: it is never sent, so two Macs may show a third
//! one differently. No two paired Macs have the same letters *and* colour.

use serde::{Deserialize, Deserializer, Serialize};

use super::peers::TrustedPeer;

/// Most letters a tag has.
pub const MAX_LETTERS: usize = 2;

/// A tag's colour, by name: `theme` holds the values. None of them is a
/// session status colour, so a tag never reads as a status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TagColor {
    Teal,
    Indigo,
    Pink,
    Brown,
    Slate,
    Cyan,
}

impl TagColor {
    pub const ALL: [Self; 6] = [
        Self::Teal,
        Self::Indigo,
        Self::Pink,
        Self::Brown,
        Self::Slate,
        Self::Cyan,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Teal => "Teal",
            Self::Indigo => "Indigo",
            Self::Pink => "Pink",
            Self::Brown => "Brown",
            Self::Slate => "Slate",
            Self::Cyan => "Cyan",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MachineTag {
    letters: String,
    color: TagColor,
}

/// Why letters or a tag were refused, in the words Settings shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagRefused {
    Letters,
    Taken { by: String },
}

impl std::fmt::Display for TagRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Letters => write!(f, "Use one or two letters or digits."),
            Self::Taken { by } => write!(
                f,
                "\u{201c}{by}\u{201d} already has these letters in this colour. Change one of them."
            ),
        }
    }
}

impl MachineTag {
    /// `letters` trimmed and in capitals; refused unless one or two letters or
    /// digits are left.
    pub fn new(letters: &str, color: TagColor) -> Result<Self, TagRefused> {
        let letters = letters.trim().to_uppercase();
        let count = letters.chars().count();
        if count == 0 || count > MAX_LETTERS || !letters.chars().all(char::is_alphanumeric) {
            return Err(TagRefused::Letters);
        }
        Ok(Self { letters, color })
    }

    pub fn letters(&self) -> &str {
        &self.letters
    }

    pub fn color(&self) -> TagColor {
        self.color
    }
}

/// Read a peer's tag. Anything unusable becomes "no tag", which gets a
/// suggestion: an error here would make all of `peers.json` unreadable, and
/// this Mac would then trust no machine at all because of a label.
pub(super) fn lenient<'de, D: Deserializer<'de>>(d: D) -> Result<Option<MachineTag>, D::Error> {
    #[derive(Deserialize)]
    struct Raw {
        letters: String,
        color: TagColor,
    }
    let value = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value::<Raw>(value)
        .ok()
        .and_then(|raw| MachineTag::new(&raw.letters, raw.color).ok()))
}

/// Whether `peer` may have `tag`: refused when another paired Mac has it.
pub fn check_free<'a>(
    peers: impl IntoIterator<Item = &'a TrustedPeer>,
    peer: super::PeerId,
    tag: &MachineTag,
) -> Result<(), TagRefused> {
    match peers
        .into_iter()
        .find(|p| p.id != peer && p.tag.as_ref() == Some(tag))
    {
        Some(other) => Err(TagRefused::Taken {
            by: other.machine_name.clone(),
        }),
        None => Ok(()),
    }
}

/// Give every peer without a tag a suggested one, in pairing order, and a new
/// one to a peer whose tag an earlier peer already has.
pub(super) fn fill_missing(peers: &mut [TrustedPeer]) {
    for i in 0..peers.len() {
        let repeated = peers[..i]
            .iter()
            .any(|p| p.tag.is_some() && p.tag == peers[i].tag);
        if peers[i].tag.is_some() && !repeated {
            continue;
        }
        let taken: Vec<MachineTag> = peers
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .filter_map(|(_, p)| p.tag.clone())
            .collect();
        peers[i].tag = Some(suggest(&peers[i].machine_name, &taken));
    }
}

/// A tag for a Mac called `name`, sharing neither letters nor colour with
/// `taken` while there are any left of each.
pub fn suggest(name: &str, taken: &[MachineTag]) -> MachineTag {
    let options = letter_options(name);
    let letters = options
        .iter()
        .find(|l| taken.iter().all(|t| t.letters != **l))
        .or(options.first())
        .cloned()
        .unwrap_or_else(|| "M".to_string());
    let used = |c: &TagColor| taken.iter().filter(|t| t.color == *c).count();
    let color = TagColor::ALL
        .into_iter()
        .min_by_key(used)
        .unwrap_or(TagColor::Teal);
    MachineTag { letters, color }
}

/// Letters that could stand for `name`, best first: "MacBook Pro" is MB, then
/// MP, then MA, and so on to M with every letter and digit.
fn letter_options(name: &str) -> Vec<String> {
    let words = words(name);
    let spelled: Vec<char> = words.concat().chars().collect();
    let first = spelled.first().copied().unwrap_or('M');
    let initials = words.iter().skip(1).filter_map(|w| w.chars().next());
    let seconds = initials
        .chain(spelled.iter().skip(1).copied())
        .chain('A'..='Z')
        .chain('0'..='9');
    let mut options: Vec<String> = Vec::new();
    for second in seconds {
        if let Ok(tag) = MachineTag::new(&format!("{first}{second}"), TagColor::Teal) {
            if !options.contains(&tag.letters) {
                options.push(tag.letters);
            }
        }
    }
    options
}

/// The words in a computer name. "Sam's MacBook Pro" is Mac, Book, Pro: the
/// owner's name is on every Mac they have, so it tells none of them apart.
fn words(name: &str) -> Vec<String> {
    let parts: Vec<&str> = name.split_whitespace().collect();
    let owner = |w: &str| w.ends_with("'s") || w.ends_with("\u{2019}s");
    let kept = parts.iter().filter(|w| parts.len() == 1 || !owner(w));
    let mut words: Vec<String> = Vec::new();
    for part in kept {
        for run in part.split(|c: char| !c.is_alphanumeric()) {
            let mut previous_lower = false;
            let mut word = String::new();
            for c in run.chars() {
                if c.is_uppercase() && previous_lower {
                    words.push(std::mem::take(&mut word));
                }
                previous_lower = c.is_lowercase();
                word.push(c);
            }
            words.push(word);
        }
    }
    words.retain(|w| !w.is_empty());
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::LocalIdentity;

    fn tag(letters: &str, color: TagColor) -> MachineTag {
        MachineTag::new(letters, color).unwrap()
    }

    fn peer(name: &str) -> TrustedPeer {
        TrustedPeer::newly_paired(LocalIdentity::ephemeral().id(), name)
    }

    #[test]
    fn letters_are_one_or_two_and_in_capitals() {
        assert_eq!(tag(" mb ", TagColor::Teal).letters(), "MB");
        assert_eq!(tag("7", TagColor::Teal).letters(), "7");
        for bad in ["", "  ", "abc", "a!", "a b"] {
            assert_eq!(
                MachineTag::new(bad, TagColor::Teal),
                Err(TagRefused::Letters),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_suggestion_comes_from_the_name() {
        let letters = |name| suggest(name, &[]).letters().to_string();
        assert_eq!(letters("MacBook Pro"), "MB");
        assert_eq!(letters("Sam\u{2019}s MacBook Pro"), "MB");
        assert_eq!(letters("Mac mini"), "MM");
        assert_eq!(letters("Studio"), "ST");
        assert_eq!(letters("desk-mac.local"), "DM");
        assert_eq!(letters("\u{1f5a5}"), "MA", "a name with no letters");
        assert_eq!(letters("X"), "XA");
    }

    #[test]
    fn a_suggestion_shares_neither_letters_nor_colour() {
        let mut taken = Vec::new();
        for _ in 0..TagColor::ALL.len() {
            let next = suggest("MacBook Pro", &taken);
            assert!(taken
                .iter()
                .all(|t: &MachineTag| t.letters != next.letters && t.color != next.color));
            taken.push(next);
        }
        // Out of colours: the letters still differ.
        let next = suggest("MacBook Pro", &taken);
        assert!(taken.iter().all(|t| t.letters != next.letters));
    }

    #[test]
    fn missing_and_repeated_tags_are_filled_and_others_kept() {
        let mut peers = [peer("Studio"), peer("Laptop"), peer("Mini")];
        peers[0].tag = Some(tag("AB", TagColor::Pink));
        peers[1].tag = Some(tag("AB", TagColor::Pink));
        fill_missing(&mut peers);
        assert_eq!(peers[0].tag, Some(tag("AB", TagColor::Pink)));
        assert_eq!(peers[1].tag.as_ref().unwrap().letters(), "LA");
        assert_eq!(peers[2].tag.as_ref().unwrap().letters(), "MI");
    }

    #[test]
    fn a_tag_another_mac_has_is_refused_by_name() {
        let mut peers = [peer("Studio"), peer("Laptop")];
        fill_missing(&mut peers);
        let studio = peers[0].tag.clone().unwrap();
        assert_eq!(
            check_free(&peers, peers[1].id, &studio),
            Err(TagRefused::Taken {
                by: "Studio".into()
            })
        );
        assert_eq!(check_free(&peers, peers[0].id, &studio), Ok(()));
        let same_letters = tag(
            studio.letters(),
            TagColor::ALL
                .into_iter()
                .find(|c| *c != studio.color())
                .unwrap(),
        );
        assert_eq!(check_free(&peers, peers[1].id, &same_letters), Ok(()));
    }

    /// An unreadable label must not cost the user their trusted list.
    #[test]
    fn a_damaged_tag_leaves_the_rest_of_the_peer_readable() {
        let good = peer("Studio");
        for bad in [
            r#"{"letters":"TOOLONG","color":"teal"}"#,
            r#"{"letters":"AB","color":"plaid"}"#,
            "7",
            "null",
        ] {
            let mut json = serde_json::to_value(&good).unwrap();
            json["tag"] = serde_json::from_str(bad).unwrap();
            let read: TrustedPeer = serde_json::from_value(json).unwrap();
            assert_eq!(read, good, "{bad}");
        }
        let mut tagged = good;
        tagged.tag = Some(tag("AB", TagColor::Cyan));
        let json = serde_json::to_string(&tagged).unwrap();
        assert_eq!(serde_json::from_str::<TrustedPeer>(&json).unwrap(), tagged);
    }
}
