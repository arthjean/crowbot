//! The target of a command request, reduced to one simple command or marked
//! opaque (decision D3 of `tasks/prd-crow-bot-harness.md`).
//!
//! A rule matches structure, never text: the parser decodes what a shell
//! would decode in a word (quotes, ANSI-C quoting, escapes, line
//! continuations) and gives up on everything a shell would compute or
//! combine (pipes, lists, redirections, substitutions, expansions, globs,
//! subshells, here-documents, `eval`). Giving up is the safe answer: an
//! opaque command is offered as no rule, and a refuse rule's program named
//! in it makes the request wait.

/// A command as the daemon can match it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    Simple(Simple),
    /// The text holds more than one simple command, or something a shell
    /// computes before it runs one, or it was cut.
    Opaque,
}

/// One program and its arguments, as the shell passes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Simple {
    pub program: String,
    pub args: Vec<String>,
}

/// The rules of the shell a command is read with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// A POSIX shell, with the decoding Bash adds (`$'...'`).
    Posix,
    /// PowerShell and `cmd.exe`, where a backslash is a plain character.
    Windows,
}

/// Words a POSIX shell reads as syntax at the start of a command.
const KEYWORDS: [&str; 20] = [
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "function", "select", "coproc", "[[", "]]", "{", "}", "eval",
];

/// The command a request runs, as the daemon can match it. A target that
/// was cut is opaque, whatever it holds.
pub fn parse(text: &str, cut: bool) -> Parsed {
    if cut {
        return Parsed::Opaque;
    }
    parse_native(text)
}

/// The command read with the shells of this system. On Windows an agent
/// may run it in Git Bash or in PowerShell, so it is simple only when both
/// read the same words.
pub fn parse_native(text: &str) -> Parsed {
    if cfg!(windows) {
        let posix = parse_with(text, Dialect::Posix);
        if posix == parse_with(text, Dialect::Windows) {
            posix
        } else {
            Parsed::Opaque
        }
    } else {
        parse_with(text, Dialect::Posix)
    }
}

pub fn parse_with(text: &str, dialect: Dialect) -> Parsed {
    let words = match dialect {
        Dialect::Posix => posix_words(text),
        Dialect::Windows => windows_words(text),
    };
    words
        .and_then(simple)
        .map_or(Parsed::Opaque, Parsed::Simple)
}

/// The program and its arguments, from the words a shell read: `None` for
/// no program, a word a shell reads as syntax, or a NUL, which ends a word
/// in a shell.
pub fn simple(mut words: Vec<String>) -> Option<Simple> {
    if words.is_empty() {
        return None;
    }
    let program = words.remove(0);
    // zsh expands a leading `=` into the program's path (`=rm`).
    if program.is_empty()
        || program.starts_with('=')
        || program.contains('\0')
        || KEYWORDS.contains(&program.as_str())
        || words.iter().any(|word| word.contains('\0'))
    {
        return None;
    }
    Some(Simple {
        program,
        args: words,
    })
}

/// A word a floor reads may hold a part a shell decides only when it runs.
/// These characters, from Unicode's private use area, mark them; a command
/// that holds one as written is not read (`read_posix`).
///
/// An unquoted `*`: any run of characters but `/`.
pub const ANY: char = '\u{E000}';
/// An unquoted `?`: any one character but `/`.
pub const ONE: char = '\u{E001}';
/// An unquoted `[` that opens a bracket expression, read up to its `]`.
pub const CLASS: char = '\u{E002}';
/// A parameter (`$X`, `${X}`, `$1`): any text, any number of words.
pub const UNKNOWN: char = '\u{E003}';
/// `$$`: the shell's process id, a positive number, never empty. (`$!` is
/// empty before a job runs in the background, so it is `UNKNOWN`.)
pub const PID: char = '\u{E004}';

/// Whether a word holds a part only the shell decides.
pub fn is_marked(word: &str) -> bool {
    word.contains([ANY, ONE, CLASS, UNKNOWN])
}

/// Whether a word is a pattern the shell matches against the disk.
pub fn is_pattern(word: &str) -> bool {
    word.contains([ANY, ONE, CLASS])
}

/// Consumes a parameter after a `$`: a name, `{name}`, or one of the
/// special parameters. Its mark: `PID` for `$$`, else `UNKNOWN`.
fn parameter(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<char> {
    let mut ahead = chars.clone();
    let braced = ahead.next_if_eq(&'{').is_some();
    let mut mark = UNKNOWN;
    match ahead.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {
            while ahead
                .next_if(|next| next.is_ascii_alphanumeric() || *next == '_')
                .is_some()
            {}
        }
        Some(first) if first.is_ascii_digit() || "@*#?$!-".contains(first) => {
            if braced && first.is_ascii_digit() {
                while ahead.next_if(char::is_ascii_digit).is_some() {}
            }
            if first == '$' {
                mark = PID;
            }
        }
        _ => return None,
    }
    if braced && ahead.next_if_eq(&'}').is_none() {
        return None;
    }
    *chars = ahead;
    Some(mark)
}

/// How a POSIX command is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reader<'a> {
    /// For a rule: only the words a shell passes as written. A redirection,
    /// `~`, and every expansion make the command opaque.
    Rule,
    /// For a floor (US-006 of `tasks/prd-crow-bot-hermes-parity.md`): also
    /// the home folder's names (`~`, `~/x`, `$HOME`, `${HOME}`), read as
    /// `home`, and redirections, whose targets are kept. With no `home`, a
    /// name of it is opaque. A glob and a plain parameter are kept as the
    /// marks `ANY`, `ONE`, `CLASS`, and `UNKNOWN`.
    Floor { home: Option<&'a str> },
}

/// A command as a floor reads it: its words, and the files its
/// redirections write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Words {
    pub words: Vec<String>,
    pub writes: Vec<String>,
}

/// What the next word is, after a redirection operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pending {
    /// A file read (`<`, `<<<`): nothing a floor checks.
    Read,
    /// A file written (`>`, `>>`, `>|`, `<>`, `&>`, `&>>`).
    Write,
    /// `>&`: a descriptor, `-`, or else a file written.
    Duplicate,
    /// `<&`: a descriptor or `-`.
    InputDuplicate,
}

/// One word being read, and whether a shell would assign or expand it.
#[derive(Default)]
struct Word {
    text: String,
    /// A character was read since the word started, quoted or not.
    started: bool,
    /// The word so far is a name made of plain characters, so an `=` makes
    /// it an assignment.
    plain_name: bool,
    /// The word so far is plain digits: a descriptor before a redirection.
    digits: bool,
    /// The last character was a plain `=` or `:`, after which Bash expands
    /// a `~`.
    tilde_next: bool,
}

impl Word {
    fn push(&mut self, character: char, quoted: bool) {
        if !self.started {
            self.plain_name = !quoted && (character.is_ascii_alphabetic() || character == '_');
            self.digits = !quoted && character.is_ascii_digit();
        } else {
            if quoted || !(character.is_ascii_alphanumeric() || character == '_') {
                self.plain_name = false;
            }
            self.digits = self.digits && !quoted && character.is_ascii_digit();
        }
        self.tilde_next = !quoted && matches!(character, '=' | ':');
        self.started = true;
        self.text.push(character);
    }

    /// A quote opened: the word started, and it is no plain name.
    fn quote(&mut self) {
        self.started = true;
        self.plain_name = false;
        self.digits = false;
        self.tilde_next = false;
    }

    fn push_str(&mut self, text: &str) {
        for character in text.chars() {
            self.push(character, true);
        }
    }
}

/// The words of a POSIX command, or `None` when it is not one simple command.
fn posix_words(text: &str) -> Option<Vec<String>> {
    read_posix(text, Reader::Rule).map(|read| read.words)
}

/// Whether `$HOME` or `${HOME}` follows a `$`, as one name: consumes it.
fn home_name(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    let mut ahead = chars.clone();
    let braced = ahead.next_if_eq(&'{').is_some();
    if !"HOME"
        .chars()
        .all(|letter| ahead.next_if_eq(&letter).is_some())
    {
        return false;
    }
    if braced {
        if ahead.next_if_eq(&'}').is_none() {
            return false;
        }
    } else if ahead
        .peek()
        .is_some_and(|next| next.is_ascii_alphanumeric() || *next == '_')
    {
        return false;
    }
    *chars = ahead;
    true
}

/// The words of one POSIX command, as `reader` reads it, or `None` when it
/// is not one simple command.
pub fn read_posix(text: &str, reader: Reader<'_>) -> Option<Words> {
    let floor = matches!(reader, Reader::Floor { .. });
    let home = match reader {
        Reader::Floor { home } => home,
        Reader::Rule => None,
    };
    if floor && (is_marked(text) || text.contains(PID)) {
        return None;
    }
    let mut read = Words::default();
    let mut pending: Option<Pending> = None;
    let mut word = Word::default();
    let mut chars = text.chars().peekable();
    let finish = |word: Word, read: &mut Words, pending: &mut Option<Pending>| match pending.take()
    {
        None => read.words.push(word.text),
        Some(Pending::Write) => read.writes.push(word.text),
        Some(Pending::Duplicate) => {
            if !(word.text == "-" || word.digits) {
                read.writes.push(word.text);
            }
        }
        Some(Pending::Read | Pending::InputDuplicate) => {}
    };
    while let Some(character) = chars.next() {
        match character {
            ' ' | '\t' => {
                if word.started {
                    finish(std::mem::take(&mut word), &mut read, &mut pending);
                }
            }
            '\n' | '\r' => {
                // A list of commands, unless nothing follows.
                if chars.clone().any(|rest| !rest.is_whitespace()) {
                    return None;
                }
                if word.started {
                    finish(std::mem::take(&mut word), &mut read, &mut pending);
                }
            }
            '\\' => match chars.next() {
                // A line continuation joins the two lines.
                Some('\n') => {}
                Some(escaped) => word.push(escaped, true),
                None => return None,
            },
            '\'' => {
                word.quote();
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(quoted) => word.push(quoted, true),
                        None => return None,
                    }
                }
            }
            '"' => {
                word.quote();
                loop {
                    match chars.next() {
                        Some('"') => break,
                        // Expansions happen inside double quotes too: only
                        // the home folder's is read, by a floor.
                        Some('$') if floor && home_name(&mut chars) => {
                            word.push_str(home?);
                        }
                        Some('$') if floor && let Some(mark) = parameter(&mut chars) => {
                            word.push(mark, true);
                        }
                        Some('$' | '`') | None => return None,
                        Some('\\') => match chars.next() {
                            Some('\n') => {}
                            Some(escaped @ ('$' | '`' | '"' | '\\')) => word.push(escaped, true),
                            Some(other) => {
                                word.push('\\', true);
                                word.push(other, true);
                            }
                            None => return None,
                        },
                        Some(quoted) => word.push(quoted, true),
                    }
                }
            }
            '$' => {
                // Only ANSI-C quoting gives a fixed text, and, for a floor,
                // the home folder's name; every other `$` expands something.
                if chars.next_if_eq(&'\'').is_some() {
                    word.quote();
                    let before = word.text.len();
                    ansi_c(&mut chars, &mut word)?;
                    // `$'\ue000'` spells a mark: the word is not read.
                    if floor
                        && (is_marked(&word.text[before..]) || word.text[before..].contains(PID))
                    {
                        return None;
                    }
                } else if floor && home_name(&mut chars) {
                    word.push_str(home?);
                } else if floor && let Some(mark) = parameter(&mut chars) {
                    word.push(mark, false);
                } else {
                    return None;
                }
            }
            '>' | '<' if floor => {
                // A descriptor written just before the operator is its own.
                if word.started {
                    if word.digits && pending.is_none() {
                        word = Word::default();
                    } else {
                        finish(std::mem::take(&mut word), &mut read, &mut pending);
                    }
                }
                if pending.is_some() {
                    return None;
                }
                pending = Some(if character == '>' {
                    if chars.next_if(|next| matches!(next, '>' | '|')).is_some() {
                        Pending::Write
                    } else if chars.next_if_eq(&'&').is_some() {
                        Pending::Duplicate
                    } else {
                        Pending::Write
                    }
                } else if chars.next_if_eq(&'<').is_some() {
                    // A here-document's text is not on this line; a
                    // here-string is read.
                    chars.next_if_eq(&'<')?;
                    Pending::Read
                } else if chars.next_if_eq(&'>').is_some() {
                    Pending::Write
                } else if chars.next_if_eq(&'&').is_some() {
                    Pending::InputDuplicate
                } else {
                    Pending::Read
                });
            }
            '&' if floor && chars.peek() == Some(&'>') => {
                chars.next();
                chars.next_if_eq(&'>');
                if word.started {
                    finish(std::mem::take(&mut word), &mut read, &mut pending);
                }
                if pending.is_some() {
                    return None;
                }
                pending = Some(Pending::Write);
            }
            '*' if floor => word.push(ANY, false),
            '?' if floor => word.push(ONE, false),
            '[' if floor => word.push(CLASS, false),
            // `{}` expands to nothing else: `find -exec` reads it.
            '{' if floor && chars.peek() == Some(&'}') => {
                chars.next();
                word.push('{', false);
                word.push('}', false);
            }
            '|' | '&' | ';' | '<' | '>' | '(' | ')' | '`' | '*' | '?' | '[' | '{' | '}' | '!' => {
                return None;
            }
            '~' if floor && (!word.started || word.tilde_next) => {
                // `~` alone or before a `/` names the home folder; `~user`
                // names another.
                let home = home?;
                if chars
                    .peek()
                    .is_some_and(|next| !matches!(next, '/' | ' ' | '\t' | '\n' | '\r' | '<' | '>'))
                {
                    return None;
                }
                word.push_str(home);
            }
            '~' | '#' if !word.started => return None,
            '=' if word.plain_name && read.words.is_empty() && pending.is_none() => return None,
            other => word.push(other, false),
        }
    }
    if word.started {
        finish(word, &mut read, &mut pending);
    }
    if pending.is_some() {
        return None;
    }
    Some(read)
}

/// Decodes `$'...'` after its opening quote, as Bash does.
fn ansi_c(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, word: &mut Word) -> Option<()> {
    loop {
        match chars.next()? {
            '\'' => return Some(()),
            '\\' => {
                let escaped = chars.next()?;
                let decoded = match escaped {
                    'a' => '\u{7}',
                    'b' => '\u{8}',
                    'e' | 'E' => '\u{1b}',
                    'f' => '\u{c}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'v' => '\u{b}',
                    '\\' | '\'' | '"' | '?' => escaped,
                    'c' => {
                        let control = chars.next()?;
                        char::from(u8::try_from(u32::from(control) & 0x1f).ok()?)
                    }
                    '0'..='7' => {
                        let mut value = escaped.to_digit(8)?;
                        for _ in 0..2 {
                            match chars.peek().and_then(|digit| digit.to_digit(8)) {
                                Some(digit) => {
                                    value = value * 8 + digit;
                                    chars.next();
                                }
                                None => break,
                            }
                        }
                        char::from(u8::try_from(value & 0xff).ok()?)
                    }
                    'x' => hex(chars, 2)?,
                    'u' => hex(chars, 4)?,
                    'U' => hex(chars, 8)?,
                    other => {
                        word.push('\\', true);
                        other
                    }
                };
                word.push(decoded, true);
            }
            other => word.push(other, true),
        }
    }
}

/// Up to `digits` hexadecimal digits, as one character.
fn hex(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, digits: usize) -> Option<char> {
    let mut value = 0_u32;
    let mut read = 0;
    while read < digits {
        match chars.peek().and_then(|digit| digit.to_digit(16)) {
            Some(digit) => {
                value = value.checked_mul(16)?.checked_add(digit)?;
                chars.next();
                read += 1;
            }
            None => break,
        }
    }
    if read == 0 {
        return None;
    }
    char::from_u32(value)
}

/// The words of a PowerShell or `cmd.exe` command, or `None` when it is not
/// one simple command. Only quotes are decoded; every character either
/// shell computes with is opaque.
fn windows_words(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = Word::default();
    let mut chars = text.chars();
    while let Some(character) = chars.next() {
        match character {
            ' ' | '\t' => {
                if word.started {
                    words.push(std::mem::take(&mut word).text);
                }
            }
            '\n' | '\r' => {
                if chars.clone().any(|rest| !rest.is_whitespace()) {
                    return None;
                }
                if word.started {
                    words.push(std::mem::take(&mut word).text);
                }
            }
            quote @ ('\'' | '"') => {
                word.started = true;
                loop {
                    match chars.next() {
                        Some(end) if end == quote => break,
                        Some('$' | '`' | '%' | '^') | None => return None,
                        Some(quoted) => word.push(quoted, true),
                    }
                }
            }
            '|' | '&' | ';' | '<' | '>' | '(' | ')' | '`' | '^' | '%' | '$' | '@' | '{' | '}'
            | '*' | '?' | '[' | '!' => return None,
            '~' | '#' if !word.started => return None,
            '=' if word.plain_name && words.is_empty() => return None,
            other => word.push(other, false),
        }
    }
    if word.started {
        words.push(word.text);
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simple(program: &str, args: &[&str]) -> Parsed {
        Parsed::Simple(Simple {
            program: program.to_owned(),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        })
    }

    fn posix(text: &str) -> Parsed {
        parse_with(text, Dialect::Posix)
    }

    #[test]
    fn a_plain_command_is_a_program_and_its_arguments() {
        assert_eq!(
            posix("cargo test --locked"),
            simple("cargo", &["test", "--locked"])
        );
        assert_eq!(posix("  git   status  "), simple("git", &["status"]));
        assert_eq!(posix("ls\n"), simple("ls", &[]));
        assert_eq!(
            posix(r#"git commit -m "a b" -m 'c d'"#),
            simple("git", &["commit", "-m", "a b", "-m", "c d"])
        );
        assert_eq!(posix("echo ''"), simple("echo", &[""]));
        assert_eq!(
            posix("cargo test -- --nocapture a=b"),
            simple("cargo", &["test", "--", "--nocapture", "a=b"])
        );
        assert_eq!(posix(r#"printf "\n""#), simple("printf", &["\\n"]));
    }

    #[test]
    fn what_a_shell_combines_or_computes_is_opaque() {
        for text in [
            "ls | wc -l",
            "make && make install",
            "make || true",
            "cd x; ls",
            "sleep 1 &",
            "ls\nrm -rf x",
            "echo hi > out.txt",
            "sort < in.txt",
            "cat 2>&1 x",
            "ls &> log",
            "cat <<EOF\nhi\nEOF",
            "cat <<< hi",
            "echo $(whoami)",
            "echo `whoami`",
            "echo \"$(whoami)\"",
            "echo $HOME",
            "echo ${HOME}",
            "echo \"$HOME\"",
            "diff <(ls a) <(ls b)",
            "(cd x && ls)",
            "{ ls; }",
            "eval rm -rf /",
            "eval",
            "rm -rf *",
            "ls ?.txt",
            "ls [ab].txt",
            "echo {a,b}",
            "rm -rf ~",
            "cat ~/notes",
            "FOO=bar cargo test",
            "PATH=/tmp:$PATH ls",
            "if true; then ls; fi",
            "for x in a; do ls; done",
            "! ls",
            "ls # comment",
            "echo $\"hi\"",
            "echo 'open",
            "echo \"open",
            "echo $'open",
            "ls \\",
            "",
            "   ",
            "''",
        ] {
            assert_eq!(posix(text), Parsed::Opaque, "{text:?}");
        }
    }

    #[test]
    fn an_assignment_is_only_a_name_before_an_equals_sign() {
        assert_eq!(posix("a=b"), Parsed::Opaque);
        assert_eq!(posix("'a'=b"), simple("a=b", &[]));
        assert_eq!(posix("./a=b"), simple("./a=b", &[]));
        assert_eq!(posix("env A=1 ls"), simple("env", &["A=1", "ls"]));
    }

    #[test]
    fn the_program_is_the_name_a_shell_decodes() {
        assert_eq!(posix("$'r\\x6d' -rf /"), simple("rm", &["-rf", "/"]));
        assert_eq!(posix("$'\\162\\155' x"), simple("rm", &["x"]));
        assert_eq!(posix("$'\\u0072m' x"), simple("rm", &["x"]));
        assert_eq!(posix("$'rm\\t'"), simple("rm\t", &[]));
        assert_eq!(posix("r\\m -rf /"), simple("rm", &["-rf", "/"]));
        assert_eq!(posix("r\\\nm -rf /"), simple("rm", &["-rf", "/"]));
        assert_eq!(posix("rm \\\n  -rf /"), simple("rm", &["-rf", "/"]));
        assert_eq!(posix("\"r\"'m' -rf /"), simple("rm", &["-rf", "/"]));
        assert_eq!(posix("\"r\\m\""), simple("r\\m", &[]));
        assert_eq!(posix("\\~ x"), simple("~", &["x"]));
        assert_eq!(posix("echo \\*"), simple("echo", &["*"]));
        // A NUL ends a word in a shell: such a name is not the one it reads.
        assert_eq!(posix("$'rm\\0x'"), Parsed::Opaque);
    }

    #[test]
    fn a_cut_target_is_opaque() {
        let long = format!(
            "echo {}",
            "x".repeat(crowbot_protocol::APPROVAL_TARGET_BYTES)
        );
        assert_eq!(parse(&long, true), Parsed::Opaque);
        assert_eq!(parse("cargo test", true), Parsed::Opaque);
        assert_eq!(parse("cargo test", false), simple("cargo", &["test"]));
    }

    #[test]
    fn windows_reads_a_backslash_as_a_character() {
        let windows = |text| parse_with(text, Dialect::Windows);
        assert_eq!(
            windows(r"Remove-Item -Recurse C:\Windows"),
            simple("Remove-Item", &["-Recurse", r"C:\Windows"])
        );
        assert_eq!(
            windows(r#"dir "C:\Program Files""#),
            simple("dir", &[r"C:\Program Files"])
        );
        for text in [
            "dir | more",
            "a; b",
            "echo $env:USERPROFILE",
            "echo %USERPROFILE%",
            "echo `n",
            "echo ^& x",
            "Get-ChildItem *.txt",
            "& { rm x }",
            "@(1)",
        ] {
            assert_eq!(windows(text), Parsed::Opaque, "{text:?}");
        }
        // A command both shells read the same way is simple for both.
        assert_eq!(
            parse_with("cargo test", Dialect::Posix),
            windows("cargo test")
        );
        assert_ne!(parse_with(r"rm C:\x", Dialect::Posix), windows(r"rm C:\x"));
    }

    /// A generator of byte strings, so the property test needs no crate.
    struct Bytes(u64);

    impl Bytes {
        fn next(&mut self) -> u64 {
            // xorshift64*
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn string(&mut self) -> Vec<u8> {
            const SHELL: &[u8] = b" \t\n\\'\"$`|&;<>(){}[]*?!~#=-_/.:x0aUuxc7r\0";
            let length = usize::try_from(self.next() % 48).unwrap_or(0);
            (0..length)
                .map(|_| {
                    let pick = self.next();
                    if pick.is_multiple_of(3) {
                        pick.to_le_bytes()[1]
                    } else {
                        SHELL[usize::try_from(pick >> 8).unwrap_or(0) % SHELL.len()]
                    }
                })
                .collect()
        }
    }

    #[test]
    fn any_byte_string_is_parsed_without_a_panic() {
        let mut bytes = Bytes(0x9e37_79b9_7f4a_7c15);
        for _ in 0..200_000 {
            let raw = bytes.string();
            let text = String::from_utf8_lossy(&raw);
            for dialect in [Dialect::Posix, Dialect::Windows] {
                if let Parsed::Simple(simple) = parse_with(&text, dialect) {
                    assert!(!simple.program.is_empty());
                }
            }
            let _ = parse(&text, false);
        }
        // Every truncation of a command with each kind of quoting.
        let quoted = "$'r\\x6d\\u0041\\U0001F600\\cA\\101' \"a\\\"b\" 'c' d\\\ne";
        for end in 0..=quoted.len() {
            if quoted.is_char_boundary(end) {
                let _ = posix(&quoted[..end]);
            }
        }
    }
}
