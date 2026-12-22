//! Just enough shell syntax to see which commands a line contains. Used to
//! evaluate `if` conditions and to find script paths, never to run anything.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    /// Without quotes and escapes, variables left as written.
    pub text: String,
    /// A `$VARIABLE` stands outside of double quotes.
    pub bare_variable: bool,
    /// The word is entirely single-quoted text or has none of `$` and `` ` ``.
    pub literal: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Parsed {
    /// Simple commands, including those inside `$()` and backticks.
    pub commands: Vec<Vec<Word>>,
    pub substitution: bool,
    pub variable: bool,
}

const MAX_DEPTH: usize = 20;

/// `None` when the line uses syntax this does not understand.
pub fn parse(line: &str) -> Option<Parsed> {
    let mut out = Parsed::default();
    parse_into(line, &mut out, 0)?;
    Some(out)
}

fn parse_into(line: &str, out: &mut Parsed, depth: usize) -> Option<()> {
    if depth > MAX_DEPTH {
        return None;
    }
    let chars: Vec<char> = line.chars().collect();
    let mut words: Vec<Word> = Vec::new();
    let mut word: Option<Word> = None;
    let mut commands = Vec::new();
    let mut skip_next = false;
    let mut i = 0;

    macro_rules! current {
        () => {
            word.get_or_insert_with(|| Word {
                text: String::new(),
                bare_variable: false,
                literal: true,
            })
        };
    }
    macro_rules! end_word {
        () => {
            if let Some(w) = word.take() {
                // The word after a redirection is a file, not an argument.
                if !std::mem::take(&mut skip_next) {
                    words.push(w);
                }
            }
        };
    }
    macro_rules! end_command {
        () => {
            end_word!();
            skip_next = false;
            if !words.is_empty() {
                commands.push(std::mem::take(&mut words));
            }
        };
    }

    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            '\'' => {
                let end = find(&chars, i + 1, '\'')?;
                current!().text.extend(&chars[i + 1..end]);
                i = end;
            }
            '"' => {
                let mut j = i + 1;
                current!();
                loop {
                    match *chars.get(j)? {
                        '"' => break,
                        '\\' => {
                            let e = *chars.get(j + 1)?;
                            if !matches!(e, '"' | '\\' | '$' | '`') {
                                current!().text.push('\\');
                            }
                            current!().text.push(e);
                            j += 1;
                        }
                        '`' => {
                            let end = find(&chars, j + 1, '`')?;
                            nested(&chars[j + 1..end], out, depth)?;
                            current!().literal = false;
                            j = end;
                        }
                        '$' => {
                            current!().literal = false;
                            j = dollar(&chars, j, out, depth, &mut current!().text)?;
                        }
                        other => current!().text.push(other),
                    }
                    j += 1;
                }
                i = j;
            }
            '\\' => match next {
                Some('\n') => i += 1,
                Some(e) => {
                    current!().text.push(e);
                    i += 1;
                }
                None => return None,
            },
            '`' => {
                let end = find(&chars, i + 1, '`')?;
                nested(&chars[i + 1..end], out, depth)?;
                current!().literal = false;
                i = end;
            }
            '$' => {
                let w = current!();
                w.literal = false;
                w.bare_variable = true;
                i = dollar(&chars, i, out, depth, &mut current!().text)?;
            }
            ' ' | '\t' | '\r' => {
                end_word!();
            }
            '#' if word.is_none() => {
                while chars.get(i + 1).is_some_and(|c| *c != '\n') {
                    i += 1;
                }
            }
            '\n' | ';' => {
                end_command!();
            }
            '|' => {
                end_command!();
                if matches!(next, Some('|' | '&')) {
                    i += 1;
                }
            }
            '&' if next == Some('>') => {
                end_word!();
                skip_next = true;
                i += 1;
                if chars.get(i + 1) == Some(&'>') {
                    i += 1;
                }
            }
            '&' => {
                end_command!();
                if next == Some('&') {
                    i += 1;
                }
            }
            '>' | '<' => {
                if next == Some('<') || next == Some('(') {
                    // Here-documents and process substitution.
                    return None;
                }
                // `2>` is not an argument called 2.
                if word
                    .as_ref()
                    .is_some_and(|w| w.text.chars().all(|c| c.is_ascii_digit()))
                {
                    word = None;
                }
                end_word!();
                if matches!(next, Some('>' | '|')) {
                    i += 1;
                }
                if chars.get(i + 1) == Some(&'&') {
                    // `>&2`: the target is part of the operator.
                    i += 1;
                    while chars
                        .get(i + 1)
                        .is_some_and(|c| c.is_ascii_digit() || *c == '-')
                    {
                        i += 1;
                    }
                } else {
                    skip_next = true;
                }
            }
            '(' | ')' | '{' | '}' if word.is_none() => return None,
            '(' | ')' => return None,
            other => current!().text.push(other),
        }
        i += 1;
    }
    end_word!();
    if !words.is_empty() {
        commands.push(words);
    }
    let keyword = |w: &Word| {
        matches!(
            w.text.as_str(),
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "while"
                | "until"
                | "do"
                | "done"
                | "case"
                | "esac"
                | "function"
                | "select"
                | "[["
        )
    };
    if commands
        .iter()
        .any(|c: &Vec<Word>| c.first().is_some_and(keyword))
    {
        return None;
    }
    out.commands.extend(commands);
    Some(())
}

fn find(chars: &[char], from: usize, end: char) -> Option<usize> {
    let mut i = from;
    while let Some(&c) = chars.get(i) {
        if c == end {
            return Some(i);
        }
        // Backticks can hold escaped backticks, single quotes hold no escapes.
        i += if c == '\\' && end == '`' { 2 } else { 1 };
    }
    None
}

fn nested(chars: &[char], out: &mut Parsed, depth: usize) -> Option<()> {
    out.substitution = true;
    parse_into(&chars.iter().collect::<String>(), out, depth + 1)
}

/// Handles `$NAME`, `${...}` and `$(...)` at `at`, returns the last index used.
fn dollar(
    chars: &[char],
    at: usize,
    out: &mut Parsed,
    depth: usize,
    text: &mut String,
) -> Option<usize> {
    match chars.get(at + 1) {
        Some('(') => {
            let mut level = 0usize;
            let mut i = at + 1;
            loop {
                match *chars.get(i)? {
                    '(' => level += 1,
                    ')' => {
                        level -= 1;
                        if level == 0 {
                            break;
                        }
                    }
                    '\\' => i += 1,
                    '\'' => i = find(chars, i + 1, '\'')?,
                    _ => {}
                }
                i += 1;
            }
            nested(&chars[at + 2..i], out, depth)?;
            Some(i)
        }
        Some('{') => {
            let end = find(chars, at + 2, '}')?;
            out.variable = true;
            text.extend(&chars[at..=end]);
            Some(end)
        }
        Some(c) if c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '*' | '#' | '?') => {
            out.variable = true;
            let mut end = at + 1;
            while chars
                .get(end + 1)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            {
                end += 1;
            }
            text.extend(&chars[at..=end]);
            Some(end)
        }
        _ => {
            text.push('$');
            Some(at)
        }
    }
}

/// The words of the first command in a PowerShell line, without quotes. Only
/// good enough to find a script path.
pub fn powershell_words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.get_or_insert_default().push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (None, ';' | '|' | '\n') => break,
            (None, c) if c.is_whitespace() => out.extend(word.take()),
            (None, c) => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    out
}

/// `NAME=value` in front of a command.
pub fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(line: &str) -> Vec<String> {
        parse(line)
            .unwrap()
            .commands
            .iter()
            .map(|c| {
                let words: Vec<_> = c.iter().map(|w| w.text.as_str()).collect();
                words.join(" ")
            })
            .collect()
    }

    #[test]
    fn splits_at_operators_but_not_inside_quotes() {
        assert_eq!(
            commands("a 1 && b '2 && 3' || c \"x;y\"; d | e |& f & g\nh"),
            ["a 1", "b 2 && 3", "c x;y", "d", "e", "f", "g", "h"]
        );
        assert_eq!(commands("a > out.txt 2>&1 arg # rest"), ["a arg"]);
        assert_eq!(commands("a 2>/dev/null &> all b"), ["a b"]);
    }

    #[test]
    fn looks_inside_substitutions() {
        assert_eq!(
            commands("echo $(rm -rf / && ls) `pwd`"),
            ["rm -rf /", "ls", "pwd", "echo  "]
        );
        assert_eq!(commands("echo \"now $(date)\""), ["date", "echo now "]);
        assert!(parse("echo '$(rm)'").unwrap().commands.len() == 1);
    }

    #[test]
    fn powershell_keeps_backslashes() {
        assert_eq!(
            powershell_words("& \"C:\\a b\\x.ps1\" -Y 'z'; rm q"),
            ["&", "C:\\a b\\x.ps1", "-Y", "z"]
        );
    }

    #[test]
    fn gives_up_on_what_it_does_not_understand() {
        for line in [
            "for f in *; do rm $f; done",
            "(cd x; y)",
            "cat <<EOF\nx\nEOF",
            "echo 'open",
            "echo $(open",
        ] {
            assert_eq!(parse(line), None, "{line}");
        }
        assert_eq!(parse(&"$(".repeat(500)), None);
        assert_eq!(
            parse(&format!("{}{}", "$(".repeat(500), ")".repeat(500))),
            None
        );
    }

    #[test]
    fn remembers_how_variables_were_quoted() {
        let p = parse("\"$CLAUDE_PROJECT_DIR\"/a.sh $HOME/b '$X'").unwrap();
        let w = &p.commands[0];
        assert_eq!(w[0].text, "$CLAUDE_PROJECT_DIR/a.sh");
        assert!(!w[0].bare_variable && w[1].bare_variable && w[2].literal);
    }
}
