//! Claude Code's own question menu (`AskUserQuestion`), for the Session tab's
//! panel (DEV-1983).
//!
//! The hook says what is asked. The menu itself is only in the terminal, where
//! a digit picks the option with that number.

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::Term;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Menu {
    /// The first question.
    pub question: String,
    /// Its options, when one of them answers the whole menu.
    pub options: Vec<String>,
    /// How many questions come after the first.
    pub more: usize,
}

/// Read a menu from the input of the tool that opened it.
pub(crate) fn menu(tool: &str, input: &Value) -> Option<Menu> {
    if tool != "AskUserQuestion" {
        return None;
    }
    let questions = input["questions"].as_array()?;
    let first = questions.first()?;
    let labels = first["options"].as_array().into_iter().flatten();
    let labels: Option<Vec<String>> = labels
        .map(|option| Some(option["label"].as_str()?.trim().to_string()))
        .collect();
    let several = first["multiSelect"].as_bool().unwrap_or(false);
    let one_pick = questions.len() == 1 && !several;
    Some(Menu {
        question: first["question"].as_str()?.trim().to_string(),
        // A digit is one key, so only the first nine have one.
        options: labels
            .filter(|labels| one_pick && labels.len() < 10)
            .unwrap_or_default(),
        more: questions.len() - 1,
    })
}

/// The key that picks option `ix` of `menu`, or `None` unless exactly this
/// menu is on screen: anywhere else the key would mean something different.
pub(crate) fn key<T>(term: &Term<T>, menu: &Menu, ix: usize) -> Option<u8> {
    menu.options.get(ix)?;
    let grid = term.grid();
    let rows = (0..grid.screen_lines() as i32).map(|line| {
        let row = &grid[Line(line)];
        let text: String = (0..grid.columns()).map(|c| row[Column(c)].c).collect();
        let text = text.trim();
        text.strip_prefix('❯').unwrap_or(text).trim().to_string()
    });
    // From the last time the question was drawn: older ones may be in view.
    let rows: Vec<String> = rows.collect();
    let hint = rows.iter().rposition(|r| r.contains("enter to select"))?;
    let first = rows[..hint].iter().rposition(|r| r.starts_with("1. "))?;
    let mut shown = rows[first..hint].iter();
    let all = menu.options.iter().enumerate().all(|(n, option)| {
        let line = format!("{}. {option}", n + 1);
        shown.any(|row| *row == line)
    });
    all.then(|| b'1' + ix as u8)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alacritty_terminal::event::VoidListener;
    use alacritty_terminal::term::{test::TermSize, Config};
    use alacritty_terminal::vte::ansi::Processor;
    use serde_json::json;

    fn bread(more: Value, several: bool) -> Value {
        let mut questions = vec![json!({
            "question": "Which bread should we bake?", "header": "Bread", "multiSelect": several,
            "options": [{"label": "Rye", "description": "Bake a rye loaf."}, {"label": "Wheat"}]
        })];
        questions.extend(more.as_array().cloned().unwrap_or_default());
        json!({ "questions": questions })
    }

    fn one() -> Menu {
        menu("AskUserQuestion", &bread(json!([]), false)).unwrap()
    }

    /// As Claude Code 2.1 draws it.
    const SHOWN: [&str; 9] = [
        "────────────────────────────────────────",
        "  Ask · Bread",
        "",
        "  Which bread should we bake?",
        "  ❯ 1. Rye",
        "       Bake a rye loaf.",
        "    2. Wheat",
        "    3. Type something else",
        "  ↑/↓ to navigate · enter to select · esc to cancel",
    ];

    fn term(rows: &[&str]) -> Term<VoidListener> {
        let mut term = Term::new(Config::default(), &TermSize::new(60, 24), VoidListener);
        let mut parser: Processor = Processor::new();
        parser.advance(&mut term, rows.join("\r\n").as_bytes());
        term
    }

    #[test]
    fn one_question_with_one_choice_has_its_options() {
        assert_eq!(one().question, "Which bread should we bake?");
        assert_eq!(one().options, ["Rye", "Wheat"]);
    }

    #[test]
    fn other_menus_are_shown_without_options() {
        let several = menu("AskUserQuestion", &bread(json!([]), true)).unwrap();
        assert!(several.options.is_empty(), "several choices");
        let two = json!([{"question": "And on top?", "options": [{"label": "Seeds"}]}]);
        let two = menu("AskUserQuestion", &bread(two, false)).unwrap();
        assert_eq!((two.options.len(), two.more), (0, 1));
        assert_eq!(menu("ExitPlanMode", &bread(json!([]), false)), None);
        assert_eq!(menu("AskUserQuestion", &json!({})), None);
    }

    #[test]
    fn the_key_is_the_number_of_the_option() {
        assert_eq!(key(&term(&SHOWN), &one(), 0), Some(b'1'));
        assert_eq!(key(&term(&SHOWN), &one(), 1), Some(b'2'));
        assert_eq!(key(&term(&SHOWN), &one(), 2), None, "no such option");
    }

    #[test]
    fn no_key_unless_this_menu_is_on_screen() {
        assert_eq!(key(&term(&["❯ "]), &one(), 0), None, "a message box");
        let other: Vec<&str> = SHOWN
            .iter()
            .map(|row| {
                if row.contains("2.") {
                    "    2. Oat"
                } else {
                    row
                }
            })
            .collect();
        assert_eq!(key(&term(&other), &one(), 0), None, "other options");
        // The same options in the conversation above another menu.
        let mut above = vec!["1. Rye", "2. Wheat"];
        above.extend(["  ❯ 1. Yes", "    2. No", "  enter to select"]);
        assert_eq!(key(&term(&above), &one(), 0), None, "another menu");
    }
}
