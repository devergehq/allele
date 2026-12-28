//! Which files a shell command writes (DEV-2048).
//!
//! Agents change most files with `sed -i`, redirects and small Python
//! programs. This reads the usual ways, by name. It is a guess from the text
//! of the command: what it cannot name it leaves out.

use std::collections::{BTreeSet, HashMap};

/// The files `command` writes, without those kept only for a while.
pub fn files(command: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let (shell, programs) = without_heredocs(command);
    let mut variables = HashMap::new();
    for words in commands(&shell) {
        written_by(&words, &mut variables, &mut found);
    }
    for program in programs {
        written_by_python(&program, &variables, &mut found);
    }
    found.retain(|file| is_kept(file));
    found
}

/// Whether a file is the work, and not a note on the way.
fn is_kept(file: &str) -> bool {
    let passing = ["/tmp/", "/scratchpad", "/dev/", "/var/folders/"];
    let name = file.rsplit('/').next().unwrap_or_default();
    let is_name = name.chars().any(char::is_alphanumeric)
        && !file.contains(['$', '*', '{', '(', '<', '\n', ' ', '\'', '"', '=']);
    is_name && !passing.iter().any(|p| file.contains(p)) && !file.ends_with(".log")
}

/// The command without the bodies of its heredocs, and those bodies that are
/// Python programs.
fn without_heredocs(command: &str) -> (String, Vec<String>) {
    let (mut shell, mut programs) = (String::new(), Vec::new());
    let mut lines = command.lines();
    while let Some(line) = lines.next() {
        shell.push_str(line);
        shell.push('\n');
        let Some(at) = line.find("<<").filter(|at| !line[*at..].starts_with("<<<")) else {
            continue;
        };
        let after = line[at + 2..].trim_start_matches('-').trim_start();
        let after = after.trim_start_matches(['\'', '"', '\\']);
        let end = after.find(|c: char| !(c.is_alphanumeric() || c == '_'));
        let mark = &after[..end.unwrap_or(after.len())];
        if mark.is_empty() || mark.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let body: Vec<&str> = lines.by_ref().take_while(|l| l.trim() != mark).collect();
        if line[..at].contains("python") {
            programs.push(body.join("\n"));
        }
    }
    (shell, programs)
}

/// One word of a command. `>` and `>>` that are not in quotes are a word too.
#[derive(Debug, PartialEq)]
enum Word {
    Text(String),
    Into,
}

/// The simple commands in `shell`, each as its words.
fn commands(shell: &str) -> Vec<Vec<Word>> {
    let mut all = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = shell.chars().peekable();
    let end = |word: &mut Option<String>, all: &mut Vec<Vec<Word>>| {
        if let (Some(word), Some(now)) = (word.take(), all.last_mut()) {
            now.push(Word::Text(word));
        }
    };
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some('"'), '\\') | (None, '\\') => match chars.next() {
                Some('\n') | None => {}
                Some(next) => word.get_or_insert_default().push(next),
            },
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, '#') if word.is_none() => while chars.next_if(|c| *c != '\n').is_some() {},
            (None, '>') => {
                // The number in `2>` is not a word.
                let is_errors = word.as_deref() == Some("2");
                if word.as_deref().is_some_and(|w| w.parse::<u8>().is_ok()) {
                    word = None;
                }
                end(&mut word, &mut all);
                let _ = chars.next_if_eq(&'>');
                let to_stream = chars.next_if_eq(&'&').is_some();
                if let (false, false, Some(now)) = (is_errors, to_stream, all.last_mut()) {
                    now.push(Word::Into);
                }
            }
            (None, ';' | '|' | '&' | '\n' | '(' | ')') => {
                end(&mut word, &mut all);
                all.push(Vec::new());
            }
            (None, c) if c.is_whitespace() => end(&mut word, &mut all),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    end(&mut word, &mut all);
    all.retain(|words| !words.is_empty());
    all
}

/// `text` with the variables the command itself set.
fn filled(text: &str, variables: &HashMap<String, String>) -> String {
    let mut filled = text.to_string();
    // Longest first: `$SC` is not `$S` and a C.
    let mut names: Vec<_> = variables.keys().collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    for name in names {
        let value = &variables[name];
        filled = filled.replace(&format!("${{{name}}}"), value);
        filled = filled.replace(&format!("${name}"), value);
    }
    filled
}

fn written_by(
    words: &[Word],
    variables: &mut HashMap<String, String>,
    found: &mut BTreeSet<String>,
) {
    let mut plain: Vec<String> = Vec::new();
    let mut into = false;
    for word in words {
        match word {
            Word::Into => into = true,
            Word::Text(text) => {
                let text = filled(text, variables);
                if std::mem::take(&mut into) {
                    found.insert(text);
                } else {
                    plain.push(text);
                }
            }
        }
    }
    // `S=/some/where` before a command, or alone, or exported.
    let mut rest = plain.as_slice();
    while let Some((first, more)) = rest.split_first() {
        let is_name =
            |name: &str| !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_');
        match first.split_once('=') {
            Some((name, value)) if is_name(name) => {
                variables.insert(name.to_string(), value.to_string());
            }
            _ if matches!(first.as_str(), "export" | "do" | "then" | "else" | "sudo") => {}
            _ => break,
        }
        rest = more;
    }
    let Some((program, given)) = rest.split_first() else {
        return;
    };
    let options = |starts: &str| given.iter().any(|w| w.starts_with(starts));
    let mut names = given
        .iter()
        .filter(|w| !w.starts_with('-') && !w.is_empty());
    match program.as_str() {
        "tee" => found.extend(names.cloned()),
        "sed" if options("-i") || options("-Ei") || options("-ni") => {
            // With `-e` every script has its own option.
            let scripts = given.iter().filter(|w| *w == "-e").count();
            found.extend(names.skip(scripts.max(1)).cloned());
        }
        "perl" if given.iter().any(|w| w.starts_with('-') && w.contains('i')) => {
            names.next();
            found.extend(names.cloned());
        }
        "cp" | "mv" => found.extend(names.next_back().cloned()),
        _ => {}
    }
}

/// `open(p, 'w')` and `Path(p).write_text(…)`, where `p` is a name in quotes
/// or was set to one.
fn written_by_python(program: &str, shell: &HashMap<String, String>, found: &mut BTreeSet<String>) {
    let mut variables: HashMap<&str, Vec<String>> = HashMap::new();
    for part in program.split(['\n', ';']) {
        // `for p in ['a.rs', 'b.rs']:` sets it to each.
        let set = part
            .trim()
            .strip_prefix("for ")
            .and_then(|f| f.split_once(" in "));
        let set = set.or_else(|| part.split_once('='));
        if let Some((name, value)) = set {
            let is_list = value.trim_start().starts_with(['[', '(']);
            let mut values = quoted(value);
            values.truncate(if is_list { usize::MAX } else { 1 });
            if is_list || value.trim_start().starts_with(['\'', '"']) {
                variables.insert(name.trim(), values);
            }
        }
    }
    let named = |given: &str| -> Vec<String> {
        let given = given.trim();
        match given.starts_with(['\'', '"']) {
            true => quoted(given).into_iter().take(1).collect(),
            false => variables.get(given).cloned().unwrap_or_default(),
        }
    };
    for (at, _) in program.match_indices("open(") {
        let Some((given, mode)) = program[at + 5..].split_once(',') else {
            continue;
        };
        let mode = mode.trim_start().trim_start_matches("mode=");
        let writes = ["'w", "\"w", "'a", "\"a"]
            .iter()
            .any(|m| mode.starts_with(m));
        if writes && !given.contains('\n') {
            found.extend(named(given));
        }
    }
    for (at, _) in program.match_indices(").write_text(") {
        let given = program[..at].rsplit("Path(").next().unwrap_or_default();
        found.extend(named(given));
    }
    // An edit helper it defines itself: `def ed(p, …)`, `ed('a.rs', …)`.
    let writes = ["'w'", "\"w\"", "write_text("]
        .iter()
        .any(|w| program.contains(w));
    let helpers = program
        .split("def ")
        .skip(1)
        .filter_map(|rest| rest.split_once('('));
    for (helper, _) in helpers.filter(|_| writes) {
        let call = format!("{helper}(");
        for (at, _) in program.match_indices(&call) {
            let given = &program[at + call.len()..];
            let is_word = program[..at].ends_with(|c: char| c.is_alphanumeric() || c == '.');
            if !is_word && given.starts_with(['\'', '"']) {
                let is_path = |f: &String| f.contains('.') || f.contains('/');
                found.extend(named(given).into_iter().filter(is_path));
            }
        }
    }
    let filled: Vec<_> = found.iter().map(|file| filled(file, shell)).collect();
    *found = filled.into_iter().collect();
}

/// The texts between quotes.
fn quoted(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(['\'', '"']) {
        let quote = if rest[at..].starts_with('"') {
            '"'
        } else {
            '\''
        };
        let inner = &rest[at + 1..];
        let Some(end) = inner.find(quote) else { break };
        found.push(inner[..end].to_string());
        rest = &inner[end + 1..];
    }
    found
}

#[cfg(test)]
mod tests {
    use super::files;

    #[test]
    fn the_usual_ways_to_write_are_named() {
        for (command, expected) in [
            ("sed -i '' 's/a/b/' src/loaf.rs src/oven.rs", vec!["src/loaf.rs", "src/oven.rs"]),
            ("sed -i '' -e 's/a/b/' -e 's/c/d/' loaf.rs", vec!["loaf.rs"]),
            ("cat > src/loaf.rs <<'EOF'\nlet a = 1 > 0;\nsed -i '' x y\nEOF\nls", vec!["src/loaf.rs"]),
            ("echo \"- done > soon\" >> notes.md", vec!["notes.md"]),
            ("D=docs/bread; mkdir -p $D; echo x > ${D}/rye.md", vec!["docs/bread/rye.md"]),
            ("cat a | tee -a b.txt", vec!["b.txt"]),
            ("cp old.rs new.rs && mv new.rs src/new.rs", vec!["new.rs", "src/new.rs"]),
            ("python3 - <<'E'\np='src/loaf.rs'; s=open(p).read()\nopen(p,'w').write(s)\nE", vec!["src/loaf.rs"]),
            ("python3 - <<E\nfor p in ['a.rs','b.rs']:\n    s=open(p).read(); open(p, \"w\").write(s)\nE", vec!["a.rs", "b.rs"]),
            ("python3 - <<E\ndef ed(p,a): open(p,'w').write(a)\ned('a.rs', 'x')\nE", vec!["a.rs"]),
        ] {
            let found: Vec<_> = files(command).into_iter().collect();
            assert_eq!(found, expected, "{command}");
        }
    }

    #[test]
    fn what_writes_no_file_of_the_work_names_none() {
        for command in [
            "cargo test 2>&1 | tail -3",
            "ls 2>/dev/null > /dev/null",
            "sed -n '1,20p' loaf.rs",
            "rg 'a -> b' src; test 3 -gt 2",
            "S=/tmp/x; echo a > $S/out.txt",
            "cargo test > build.log",
            "echo x > $UNKNOWN/a.rs",
            "git commit -m 'bake > sell'",
            "python3 -c \"open('a.rs').read()\"",
            "cat <<< 'a > b'",
            "echo 'unfinished",
        ] {
            assert!(files(command).is_empty(), "{command}: {:?}", files(command));
        }
    }
}
