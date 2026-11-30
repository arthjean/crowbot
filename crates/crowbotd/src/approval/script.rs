//! The commands of a POSIX script, for the floors (US-005 of
//! `tasks/prd-crow-bot-hermes-parity.md`, decision PD2).
//!
//! An agent often sends a script rather than one command: Codex wraps each
//! one in `zsh -lc "<script>"`, and the scripts it sends chain commands
//! with `;` or `|`. The floors read each command of the list; a rule never
//! does (`command.rs`). The split follows the quotes, the escapes, and the
//! groups and substitutions a shell nests, and gives up on what it cannot
//! bound: a here-document, or anything left open.

/// The commands of a script, split where a shell runs one after another
/// (`;`, `&`, `&&`, `||`, `|`, `|&`, a new line), with comments left out
/// and each one trimmed. `None` when the daemon cannot tell where they
/// start.
pub fn split(text: &str) -> Option<Vec<String>> {
    let chars: Vec<char> = text.chars().collect();
    let mut parts = Vec::new();
    let mut part = String::new();
    let mut index = 0;
    // The next character starts a word: only there does `#` open a comment
    // (`a\ #` and `$(x)#` go on with the word).
    let mut boundary = true;
    while let Some(&character) = chars.get(index) {
        let next = chars.get(index + 1).copied();
        let was_boundary = std::mem::replace(&mut boundary, false);
        match character {
            ';' | '\n' => {
                cut(&mut parts, &mut part);
                index += 1;
                boundary = true;
            }
            '&' if next == Some('&') => {
                cut(&mut parts, &mut part);
                index += 2;
                boundary = true;
            }
            // `&>`, `>&`, and `<&` are redirections, not a list.
            '&' if next == Some('>') || part.ends_with(['>', '<']) => {
                part.push('&');
                index += 1;
            }
            '&' => {
                cut(&mut parts, &mut part);
                index += 1;
                boundary = true;
            }
            // `>|` writes over a file.
            '|' if part.ends_with('>') => {
                part.push('|');
                index += 1;
            }
            '|' => {
                cut(&mut parts, &mut part);
                index += if matches!(next, Some('|' | '&')) {
                    2
                } else {
                    1
                };
                boundary = true;
            }
            '#' if was_boundary => {
                while chars.get(index).is_some_and(|character| *character != '\n') {
                    index += 1;
                }
                boundary = true;
            }
            '<' if next == Some('<') => {
                // A here-string is a word; a here-document's text follows
                // the line, where no split can bound it.
                if chars.get(index + 2) != Some(&'<') {
                    return None;
                }
                part.push_str("<<<");
                index += 3;
            }
            _ => {
                let end = skip(&chars, index)?;
                part.extend(&chars[index..end]);
                index = end;
                boundary = matches!(character, ' ' | '\t');
            }
        }
    }
    cut(&mut parts, &mut part);
    Some(parts)
}

fn cut(parts: &mut Vec<String>, part: &mut String) {
    let trimmed = part.trim();
    if !trimmed.is_empty() {
        parts.push(trimmed.to_owned());
    }
    part.clear();
}

/// Whether the character at `index` starts a word.
fn word_start(chars: &[char], index: usize) -> bool {
    index == 0
        || chars.get(index - 1).is_some_and(|previous| {
            matches!(previous, ' ' | '\t' | '\n' | ';' | '&' | '|' | '(' | ')')
        })
}

/// The end of the token that starts at `index`: a quote, an escape, a
/// group, or a substitution, read to its close; any other character alone.
fn skip(chars: &[char], index: usize) -> Option<usize> {
    let next = chars.get(index + 1).copied();
    match chars.get(index)? {
        '\\' => Some((index + 2).min(chars.len())),
        '\'' => single(chars, index + 1),
        '"' => double(chars, index + 1),
        '`' => backtick(chars, index + 1),
        '$' => match next {
            Some('(') => group(chars, index + 2, Close::Paren),
            Some('{') => group(chars, index + 2, Close::Parameter),
            Some('\'') => ansi_c(chars, index + 2),
            _ => Some(index + 1),
        },
        // A subshell, a process substitution, or a function's parentheses.
        '(' => group(chars, index + 1, Close::Paren),
        ')' => None,
        '{' if word_start(chars, index)
            && next.is_some_and(|next| matches!(next, ' ' | '\t' | '\n')) =>
        {
            group(chars, index + 1, Close::Brace)
        }
        _ => Some(index + 1),
    }
}

/// What closes a group.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Close {
    /// `)`, of a subshell or of `$(...)`.
    Paren,
    /// A `}` that starts a word, of a brace group.
    Brace,
    /// Any `}`, of `${...}`.
    Parameter,
}

/// The end of a group whose content starts at `index`, nested groups and
/// quotes read whole.
fn group(chars: &[char], mut index: usize, close: Close) -> Option<usize> {
    loop {
        let character = *chars.get(index)?;
        let closes = match close {
            Close::Paren => character == ')',
            Close::Brace => character == '}' && word_start(chars, index),
            Close::Parameter => character == '}',
        };
        if closes {
            return Some(index + 1);
        }
        if character == '<' && chars.get(index + 1) == Some(&'<') {
            if chars.get(index + 2) != Some(&'<') {
                return None;
            }
            index += 3;
            continue;
        }
        index = skip(chars, index)?;
    }
}

fn single(chars: &[char], index: usize) -> Option<usize> {
    let close = chars[index.min(chars.len())..]
        .iter()
        .position(|character| *character == '\'')?;
    Some(index + close + 1)
}

fn ansi_c(chars: &[char], mut index: usize) -> Option<usize> {
    loop {
        match chars.get(index)? {
            '\\' => index += 2,
            '\'' => return Some(index + 1),
            _ => index += 1,
        }
    }
}

fn double(chars: &[char], mut index: usize) -> Option<usize> {
    loop {
        match chars.get(index)? {
            '\\' => index += 2,
            '"' => return Some(index + 1),
            '`' => index = backtick(chars, index + 1)?,
            '$' if chars.get(index + 1) == Some(&'(') => {
                index = group(chars, index + 2, Close::Paren)?;
            }
            '$' if chars.get(index + 1) == Some(&'{') => {
                index = group(chars, index + 2, Close::Parameter)?;
            }
            _ => index += 1,
        }
    }
}

fn backtick(chars: &[char], mut index: usize) -> Option<usize> {
    loop {
        match chars.get(index)? {
            '\\' => index += 2,
            '`' => return Some(index + 1),
            _ => index += 1,
        }
    }
}

/// Whether the text defines a function that calls itself twice, in a pipe
/// and in the background: a fork bomb (`:(){ :|:& };:`).
pub fn is_fork_bomb(text: &str) -> bool {
    let squeezed: String = text
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    squeezed.match_indices("(){").any(|(at, _)| {
        let start = squeezed[..at]
            .rfind([';', '&', '|', '(', ')', '{', '}', '\n'])
            .map_or(0, |found| found + 1);
        let name = &squeezed[start..at];
        if name.is_empty() {
            return false;
        }
        let body = format!("{name}|{name}&");
        squeezed[at + 3..]
            .strip_prefix(body.as_str())
            .is_some_and(|after| after.starts_with('}') || after.starts_with(";}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(text: &str) -> Option<Vec<String>> {
        split(text)
    }

    fn some(parts: &[&str]) -> Option<Vec<String>> {
        Some(parts.iter().map(|part| (*part).to_owned()).collect())
    }

    #[test]
    fn a_list_splits_at_each_operator_that_runs_another_command() {
        assert_eq!(parts("ls"), some(&["ls"]));
        assert_eq!(parts("cd && r\\m -rf ."), some(&["cd", "r\\m -rf ."]));
        assert_eq!(
            parts("ls -a; rg --files --hidden | head -45"),
            some(&["ls -a", "rg --files --hidden", "head -45"])
        );
        assert_eq!(
            parts("a || b |& c & d\ne"),
            some(&["a", "b", "c", "d", "e"])
        );
        assert_eq!(parts("make 2>&1 | tail"), some(&["make 2>&1", "tail"]));
        assert_eq!(
            parts("ls &> log; ls >| log"),
            some(&["ls &> log", "ls >| log"])
        );
        assert_eq!(parts("cat <&3"), some(&["cat <&3"]));
        assert_eq!(
            parts("echo 'a; b' \"c && d\" e\\;f"),
            some(&["echo 'a; b' \"c && d\" e\\;f"])
        );
        assert_eq!(parts("cat <<< 'x; y'"), some(&["cat <<< 'x; y'"]));
        assert_eq!(parts("  ;; ; "), some(&[]));
    }

    #[test]
    fn a_group_or_a_substitution_stays_one_command() {
        assert_eq!(
            parts("(cd / && rm -rf etc); ls"),
            some(&["(cd / && rm -rf etc)", "ls"])
        );
        assert_eq!(
            parts("echo $(a; b) `c; d` \"$(e | f)\" ${x:-;}; g"),
            some(&["echo $(a; b) `c; d` \"$(e | f)\" ${x:-;}", "g"])
        );
        assert_eq!(
            parts("{ cd /; rm -rf etc; }; ls"),
            some(&["{ cd /; rm -rf etc; }", "ls"])
        );
        assert_eq!(parts("echo {a,b}; ls"), some(&["echo {a,b}", "ls"]));
        assert_eq!(parts("echo $'a\\'; b'; c"), some(&["echo $'a\\'; b'", "c"]));
    }

    #[test]
    fn a_comment_is_left_out() {
        assert_eq!(
            parts("# clean\nrm -rf out # old build\nls"),
            some(&["rm -rf out", "ls"])
        );
        assert_eq!(parts("echo a#b"), some(&["echo a#b"]));
        // A `#` inside a word, after an escaped space or a substitution,
        // opens no comment.
        assert_eq!(
            parts("echo a\\ #; rm -rf ~"),
            some(&["echo a\\ #", "rm -rf ~"])
        );
        assert_eq!(
            parts("echo $(true)#; rm -rf ~"),
            some(&["echo $(true)#", "rm -rf ~"])
        );
    }

    #[test]
    fn what_cannot_be_bounded_is_not_split() {
        for text in [
            "cat <<EOF\nrm -rf /\nEOF",
            "cat <<-EOF\nx\nEOF",
            "(cd /",
            "ls)",
            "echo 'open",
            "echo \"open",
            "echo $(open",
            "echo `open",
            "{ ls; ",
            "case x in a) rm -rf /;; esac",
        ] {
            assert_eq!(split(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_fork_bomb_is_found_whatever_its_name_and_spacing() {
        assert!(is_fork_bomb(":(){ :|:& };:"));
        assert!(is_fork_bomb(":() { : | : & } ; :"));
        assert!(is_fork_bomb("bomb(){ bomb|bomb& };bomb"));
        assert!(is_fork_bomb("ls; f(){ f|f&; }; f"));
        assert!(!is_fork_bomb("f(){ ls; }; f"));
        assert!(!is_fork_bomb("f(){ f|g& }"));
        assert!(!is_fork_bomb("ls | wc -l &"));
    }

    #[test]
    fn any_text_is_split_without_a_panic() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        const SHELL: &[char] = &[
            ' ', '\n', '\\', '\'', '"', '$', '`', '|', '&', ';', '<', '>', '(', ')', '{', '}', '#',
            'x', '-',
        ];
        for _ in 0..50_000 {
            let mut text = String::new();
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let length = usize::try_from(state % 24).unwrap_or(0);
            for _ in 0..length {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                text.push(SHELL[usize::try_from(state % SHELL.len() as u64).unwrap_or(0)]);
            }
            let _ = split(&text);
            let _ = is_fork_bomb(&text);
        }
    }
}
