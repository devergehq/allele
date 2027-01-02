//! What a prompt says, without the tags around it (DEV-1783).
//!
//! Claude Code wraps a paste in `<pasted_content id="bd34">`. Those words say
//! nothing about the session, but they come first, so a name made from the
//! start of the prompt was made from them.

/// `prompt` without its tags. What stands between them stays, and so does code
/// such as `Vec<String>` and text such as `a < b`.
pub fn without_tags(prompt: &str) -> String {
    let mut text = String::with_capacity(prompt.len());
    let mut rest = prompt;
    while let Some(at) = rest.find('<') {
        let (before, tagged) = rest.split_at(at);
        text.push_str(before);
        // `<` right after a word opens a type's parameters, not a tag.
        let after_word = before.ends_with(|c: char| c.is_alphanumeric() || c == '_' || c == ':');
        match tag_len(tagged) {
            Some(len) if !after_word || tagged.starts_with("</") => {
                text.push(' ');
                rest = &tagged[len..];
            }
            _ => {
                text.push('<');
                rest = &tagged[1..];
            }
        }
    }
    text.push_str(rest);
    text.trim().to_string()
}

/// How many bytes the tag at the start of `text` takes, if there is one: a
/// lower-case name, then nothing or attributes, on one line.
fn tag_len(text: &str) -> Option<usize> {
    let end = text.find('>')?;
    let inner = text[1..end].trim_start_matches('/').trim_end_matches('/');
    let name_len = inner
        .find(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || "_-".contains(c)))
        .unwrap_or(inner.len());
    let (name, attributes) = inner.split_at(name_len);
    let is_name = name.starts_with(|c: char| c.is_ascii_lowercase());
    let is_attributes = attributes.trim().is_empty()
        || (attributes.starts_with(' ')
            && attributes.contains("=\"")
            && !attributes.contains('\n'));
    (is_name && is_attributes).then_some(end + 1)
}

#[cfg(test)]
mod tests {
    use super::without_tags;

    #[test]
    fn a_paste_loses_its_tags_and_keeps_its_words() {
        for (prompt, text) in [
            (
                "\n\n<pasted_content id=\"bd34\">\nSort the orders\n</pasted_content id=\"bd34\">",
                "Sort the orders",
            ),
            (
                "<pasted_content id=\"c3\" path=\"/x/y.txt\">\nSort the orders",
                "Sort the orders",
            ),
            ("<task>Sort the orders</task>", "Sort the orders"),
            ("<pasted_content id=\"bd34\">", ""),
        ] {
            assert_eq!(without_tags(prompt), text, "{prompt:?}");
        }
    }

    #[test]
    fn code_and_comparisons_stay() {
        for text in [
            "return Vec<String> here",
            "return Vec<u8> here",
            "collect::<u8>() fails",
            "when a < b and c > d",
            "when a <b and c> d",
            "a lone <",
            "a <é> b",
        ] {
            assert_eq!(without_tags(text), text);
        }
    }
}
