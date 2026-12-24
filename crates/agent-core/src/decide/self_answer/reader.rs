//! Recognises a shell command line that only reads the questions file.
//!
//! The check is deliberately narrow: a line counts as a read only when every command that names the file, and every
//! command its output is piped into, is a known reader whose options and scripts cannot write. Anything the parser does
//! not understand counts as a write, because a false refusal only asks the human again, whereas a missed write lets
//! an agent's own answers through.

/// Text that makes a whole line count as a write: a redirection, a command or process substitution, or a newline,
/// after which a heredoc body, a continued line or the end of a comment could start commands the parser does not follow.
const OPAQUE: [&str; 5] = [">", "$(", "<(", "`", "\n"];

/// The only commands a line that reads may run, each called by its bare name: programs that cannot change the state
/// of the shell that runs the line, and builtins that set nothing (`cd` sets only the working directory of the line,
/// which no later bare name looks up). Any other command counts as a write, because the
/// builtins and keywords of a shell (`printf -v`, `read`, `for`, `export`, a function, `zsh`'s `print -v` and more)
/// can change what a later reader on the line runs, and no list of them covers every shell.
const COMMANDS: [&str; 24] = [
    ":", "[", "cat", "cd", "cut", "date", "diff", "echo", "false", "git", "grep", "head", "ls", "nl", "pwd", "rg",
    "sed", "sort", "tail", "test", "tr", "true", "uniq", "wc",
];

/// A shell word with its quotes and escapes removed.
#[derive(Debug, Default)]
struct Word {
    /// The text of the word as the command receives it, when no expansion takes place.
    text: String,
    /// Whether the word holds `$` or `{` outside single quotes: an expansion whose result the parser cannot see.
    expands: bool,
}

/// One simple command: its words, the command name first.
type Stage = Vec<Word>;

/// Commands joined by `|`, in order: the output of each goes into the next.
type Pipeline = Vec<Stage>;

/// Which quote the splitter is inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Quote {
    /// Outside quotes.
    None,
    /// Inside `'...'`: every character is literal.
    Single,
    /// Inside `"..."`: `$` still expands and `\` escapes `$`, `` ` ``, `"`, `\` and a newline.
    Double,
}

/// A command line as the splitter sees it.
#[derive(Debug)]
enum Line {
    /// The line has an unquoted `(` or `)`, as a subshell or a function definition has: it counts as a write.
    Opaque,
    /// The pipelines of the line, in order.
    Pipelines(Vec<Pipeline>),
}

/// Splits a command line into pipelines, stages and words.
#[derive(Debug, Default)]
struct Splitter {
    /// The finished pipelines.
    pipelines: Vec<Pipeline>,
    /// The stages of the pipeline being read.
    pipeline: Pipeline,
    /// The words of the stage being read.
    stage: Stage,
    /// The word being read; `None` between words.
    word: Option<Word>,
}

impl Splitter {
    /// Adds `ch` to the current word, which starts here if there is none.
    fn push(&mut self, ch: char) {
        self.word.get_or_insert_with(Word::default).text.push(ch);
    }

    /// Adds an expanding `ch` (`$` or `{`) to the current word and marks it.
    fn push_expansion(&mut self, ch: char) {
        let word = self.word.get_or_insert_with(Word::default);
        word.text.push(ch);
        word.expands = true;
    }

    /// Starts a word at an opening quote, so that `''` is an empty word.
    fn open_word(&mut self) {
        self.word.get_or_insert_with(Word::default);
    }

    /// Ends the current word, if any.
    fn end_word(&mut self) {
        if let Some(word) = self.word.take() {
            self.stage.push(word);
        }
    }

    /// Ends the current stage at a `|`.
    fn end_stage(&mut self) {
        self.end_word();
        self.pipeline.push(std::mem::take(&mut self.stage));
    }

    /// Ends the current pipeline at `;`, `&`, `&&`, `||` or a newline.
    fn end_pipeline(&mut self) {
        self.end_stage();
        self.pipelines.push(std::mem::take(&mut self.pipeline));
    }

    /// Splits `line`. An unclosed quote ends with the line: the shell would refuse to run such a line at all.
    fn split(mut self, line: &str) -> Line {
        let mut quote = Quote::None;
        let mut chars = line.chars().peekable();
        while let Some(ch) = chars.next() {
            match quote {
                Quote::Single if ch == '\'' => quote = Quote::None,
                Quote::Single => self.push(ch),
                Quote::Double => match ch {
                    '"' => quote = Quote::None,
                    '$' => self.push_expansion(ch),
                    '\\' => match chars.next_if(|next| matches!(next, '$' | '`' | '"' | '\\' | '\n')) {
                        Some(next) => self.push(next),
                        None => self.push(ch),
                    },
                    _ => self.push(ch),
                },
                Quote::None => match ch {
                    '\'' => {
                        quote = Quote::Single;
                        self.open_word();
                    }
                    '"' => {
                        quote = Quote::Double;
                        self.open_word();
                    }
                    '\\' => {
                        if let Some(next) = chars.next() {
                            self.push(next);
                        }
                    }
                    '$' | '{' => self.push_expansion(ch),
                    '(' | ')' => return Line::Opaque,
                    ';' | '\n' => self.end_pipeline(),
                    '&' => {
                        chars.next_if_eq(&'&');
                        self.end_pipeline();
                    }
                    '|' if chars.next_if_eq(&'|').is_some() => self.end_pipeline(),
                    '|' => {
                        chars.next_if_eq(&'&');
                        self.end_stage();
                    }
                    _ if ch.is_whitespace() => self.end_word(),
                    _ => self.push(ch),
                },
            }
        }
        self.end_pipeline();
        Line::Pipelines(self.pipelines)
    }
}

/// Whether `line` only reads the file that `names` recognises in a text.
///
/// True when the line has none of [`OPAQUE`] once its harmless redirections are removed
/// ([`without_harmless_redirections`]), no subshell or function ([`Line::Opaque`]), no `tee` and no word that
/// expands (an expansion such as `${PATH:=...}` can assign in the arguments of any command), every command on it is
/// one of [`COMMANDS`], no `test` or `[` on it has `-v` ([`tests_a_variable`]), and in every pipeline the first command naming the file and every command after it is a reader
/// ([`reads`]).
pub(super) fn reads_only(line: &str, names: impl Fn(&str) -> bool) -> bool {
    let line = without_harmless_redirections(line);
    if OPAQUE.iter().any(|text| line.contains(text)) {
        return false;
    }
    let Line::Pipelines(pipelines) = Splitter::default().split(&line) else {
        return false;
    };
    let mut words = pipelines.iter().flatten().flatten();
    if words.any(|word| word.expands || command_name(&word.text) == "tee") {
        return false;
    }
    let mut commands = pipelines.iter().flatten().filter_map(|stage| stage.first());
    if commands.any(|command| !COMMANDS.contains(&command.text.as_str())) {
        return false;
    }
    if pipelines.iter().flatten().any(|stage| tests_a_variable(stage)) {
        return false;
    }
    pipelines.iter().all(|pipeline| {
        let first = pipeline
            .iter()
            .position(|stage| stage.iter().any(|word| names(&word.text)));
        first.is_none_or(|first| pipeline.iter().skip(first).all(|stage| reads(stage)))
    })
}

/// Returns `line` without its unquoted words that only duplicate stdout or stderr or send a descriptor to `/dev/null`
/// (see [`is_harmless_redirection`]), so that [`OPAQUE`] does not count them as writes. A word counts only when it
/// stands alone as a whole word: a space or a tab (or the line's start) before it, a space, a tab, a `;`, a `|` or the
/// line's end after it (`2>/dev/null;` runs as `2>/dev/null ;`, #926), and no quote, backslash or other operator touching
/// it. Anything else is copied as it is, so a `>` that is quoted, escaped, glued to another word, right after an operator,
/// before `&`, or followed by another `>` still refuses the line. The whitespace around a dropped word stays in
/// the line, so the words on its two sides stay apart.
fn without_harmless_redirections(line: &str) -> String {
    let mut kept = String::with_capacity(line.len());
    let mut quote = Quote::None;
    // Whether the character before the current one is an unquoted, unescaped blank (or the line's start): only
    // then can a word that follows stand alone.
    let mut after_space = true;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        let space_before = std::mem::replace(&mut after_space, false);
        match quote {
            Quote::Single => {
                kept.push(ch);
                if ch == '\'' {
                    quote = Quote::None;
                }
            }
            Quote::Double => {
                kept.push(ch);
                match ch {
                    '"' => quote = Quote::None,
                    '\\' => {
                        if let Some(next) = chars.next() {
                            kept.push(next);
                        }
                    }
                    _ => {}
                }
            }
            Quote::None => match ch {
                '\'' => {
                    quote = Quote::Single;
                    kept.push(ch);
                }
                '"' => {
                    quote = Quote::Double;
                    kept.push(ch);
                }
                '\\' => {
                    kept.push(ch);
                    if let Some(next) = chars.next() {
                        kept.push(next);
                    }
                }
                _ if is_word_char(ch) => {
                    let mut word = String::from(ch);
                    while let Some(next) = chars.next_if(|next| is_word_char(*next)) {
                        word.push(next);
                    }
                    let alone_after = chars
                        .peek()
                        .is_none_or(|next| is_blank(*next) || matches!(next, ';' | '|'));
                    if !(space_before && alone_after && is_harmless_redirection(&word)) {
                        kept.push_str(&word);
                    }
                }
                _ => {
                    after_space = is_blank(ch);
                    kept.push(ch);
                }
            },
        }
    }
    kept
}

/// Whether `ch` can be part of a word that [`without_harmless_redirections`] takes as one unit: anything but a blank,
/// a newline, quotes, a backslash and the operators `;`, `|`, `(` and `)`.
fn is_word_char(ch: char) -> bool {
    !is_blank(ch) && ch != '\n' && !matches!(ch, '\'' | '"' | '\\' | ';' | '|' | '(' | ')')
}

/// Whether `word` is one of the redirections that cannot write: an optional descriptor of one digit, then `>&1`,
/// `>&2` (stdout and stderr duplicated into each other) or `>/dev/null`. `&>`, `>&3`, `>>` and `>|` are not in the list.
fn is_harmless_redirection(word: &str) -> bool {
    let body = word.strip_prefix(|ch: char| ch.is_ascii_digit()).unwrap_or(word);
    matches!(body, ">&1" | ">&2" | ">/dev/null")
}

/// Whether `stage` is a `test` or `[` with `-v`: bash evaluates the subscript of `-v NAME[sub]` as arithmetic, and
/// that arithmetic can assign (`test -v a[PATH=1]` sets `PATH`).
fn tests_a_variable(stage: &[Word]) -> bool {
    let Some((command, args)) = stage.split_first() else {
        return false;
    };
    matches!(command.text.as_str(), "test" | "[") && args.iter().any(|arg| arg.text == "-v")
}

/// The executable name of `word`, without its directory.
fn command_name(word: &str) -> &str {
    word.rsplit_once('/').map_or(word, |(_, name)| name)
}

/// Whether `stage` is a command that cannot write: `grep`, `cat`, `head`, `tail`, `wc`, `rg` without `--pre`, or a printing
/// `sed -n` ([`sed_prints_only`]). [`reads_only`] has already refused a line with an expansion.
fn reads(stage: &[Word]) -> bool {
    let Some((command, args)) = stage.split_first() else {
        return true;
    };
    // A path such as `./grep` may name any program: only a bare name runs the reader found on the unchanged `PATH`.
    match command.text.as_str() {
        // `cat` has no option that writes: its only output is the text of its operands on stdout.
        "cat" | "grep" | "head" | "tail" | "wc" => true,
        // `--pre` runs a command of the caller's choice on every file searched.
        "rg" => !args
            .iter()
            .any(|arg| arg.text == "--pre" || arg.text.starts_with("--pre=")),
        "sed" => sed_prints_only(args),
        _ => false,
    }
}

/// Whether the arguments of `sed` make it print without writing: `-n`, only harmless options, and only scripts that
/// [`script_prints_only`] accepts. `-i`, `-f`, any unknown option and a missing script count as writes.
fn sed_prints_only(args: &[Word]) -> bool {
    let mut quiet = false;
    let mut scripts = Vec::new();
    let mut operands = Vec::new();
    let mut args = args.iter().map(|word| word.text.as_str());
    while let Some(arg) = args.next() {
        if arg == "--" {
            operands.extend(args.by_ref());
        } else if let Some(long) = arg.strip_prefix("--") {
            match long.split_once('=') {
                Some(("expression", script)) => scripts.push(script),
                Some(_) => return false,
                None => match long {
                    "quiet" | "silent" => quiet = true,
                    "regexp-extended" | "separate" | "unbuffered" | "null-data" | "posix" | "debug" | "sandbox" => {}
                    "expression" => match args.next() {
                        Some(script) => scripts.push(script),
                        None => return false,
                    },
                    _ => return false,
                },
            }
        } else if let Some(flags) = arg.strip_prefix('-').filter(|flags| !flags.is_empty()) {
            let mut flags = flags.chars();
            while let Some(flag) = flags.next() {
                match flag {
                    'n' => quiet = true,
                    'E' | 'r' | 's' | 'u' | 'z' => {}
                    'e' => {
                        let attached = flags.as_str();
                        let script = if attached.is_empty() {
                            args.next()
                        } else {
                            Some(attached)
                        };
                        let Some(script) = script else {
                            return false;
                        };
                        scripts.push(script);
                        break;
                    }
                    _ => return false,
                }
            }
        } else {
            operands.push(arg);
        }
    }
    if scripts.is_empty() {
        match operands.first() {
            Some(script) => scripts.push(script),
            None => return false,
        }
    }
    quiet && scripts.iter().all(|script| script_prints_only(script))
}

/// Whether a `sed` script only selects lines by number or pattern and prints them: line numbers, `$`, `,`, `~`, `+`,
/// `/regex/` addresses with `I` and `M`, `!`, blocks, and the commands `p`, `=` and `q`. Every other command, among them
/// `w`, `s`, `e` and `r`, makes the script a possible write.
fn script_prints_only(script: &str) -> bool {
    let mut chars = script.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '/' => loop {
                match chars.next() {
                    Some('/') => break,
                    Some('\\') if chars.next().is_some() => {}
                    Some('\\') | None => return false,
                    Some(_) => {}
                }
            },
            ',' | '$' | '~' | '+' | '!' | '{' | '}' | ';' | 'p' | '=' | 'q' | 'I' | 'M' => {}
            _ if ch.is_ascii_digit() || ch.is_whitespace() => {}
            _ => return false,
        }
    }
    true
}

/// Whether `ch` is a blank that separates shell words: a space or a tab. Bash takes no other whitespace as a
/// separator, so a Unicode space or a carriage return next to a redirection leaves the redirection glued to its word.
fn is_blank(ch: char) -> bool {
    matches!(ch, ' ' | '\t')
}
