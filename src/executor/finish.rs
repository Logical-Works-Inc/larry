//! A session's verification gate (larry#559, part 1 of larry#271, ADR 0268): the typed
//! `finish` step ends a session only on proof the work was checked, decided in code and
//! not in the prompt.
//!
//! A `finish` names its one-line summary, the exact check command and the artifact paths
//! the task asks for. It is accepted only when the last command the session ran is that
//! exact check, the check exited 0 (not timed out, not interrupted), no edit or patch
//! landed after it, and every named artifact is a regular file in the tree. The first
//! accepted `finish` answers with a checklist; only the identical `finish` again, with no
//! command, edit or patch between, ends the session. No text the model writes lifts the
//! gate: there is no override token. A refusal says exactly which condition failed, so
//! the model retries from it. `done` still ends at once and is sealed unverified.
//!
//! Source: the agentic-harness-engineering ablation (prompt alone -2.3 pp, an enforcing
//! tool +3.3 pp; larry#271). Nothing here reads a clock or a random source.

use lgwks_std::json::{Value, json};

/// Most artifact paths one `finish` names.
pub(crate) const MAX_ARTIFACTS: usize = 32;

/// A `finish` the model asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finish {
    /// The one line for the person.
    pub(crate) summary: String,
    /// The exact command whose passing run proves the work.
    pub(crate) check: String,
    /// The repo-relative paths that must be regular files when the session ends.
    pub(crate) artifacts: Vec<String>,
}

/// The last command the session ran.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ran {
    /// Its step.
    step: usize,
    /// Its exact text.
    command: String,
    /// How it ended, as the model was shown it, or `None` when it exited 0.
    failed: Option<String>,
}

/// What the gate says to one `finish`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The finish is refused; the reason, which names what to do.
    Refused(String),
    /// The checks hold; the checklist the model confirms by calling the same finish again.
    Checklist(String),
    /// The same finish again: the session ends verified.
    Accepted {
        /// The check that proved the work.
        check: String,
        /// The step it ran as.
        step: usize,
    },
}

impl Verdict {
    /// The status the model is shown with the verdict's text.
    pub(crate) const fn status(&self) -> &'static str {
        match *self {
            Self::Refused(_) => "refused",
            Self::Checklist(_) => "checklist",
            Self::Accepted { .. } => "finished",
        }
    }
}

/// What the gate has seen of a session.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    /// The last command that ran.
    last_command: Option<Ran>,
    /// The step and first path of the last edit or patch that landed.
    last_change: Option<(usize, String)>,
    /// The finish whose checklist was shown, and the model reply that asked it, while
    /// nothing has voided it.
    pending: Option<(Finish, usize)>,
    /// The model replies heard so far.
    replies: usize,
}

impl Gate {
    /// A new model reply was heard. A checklist is confirmed only from a later reply
    /// than the one that asked it, so the model has read it (and the check's output)
    /// before the session ends: one reply cannot run the check and finish twice.
    pub(crate) fn replied(&mut self) {
        self.replies = self.replies.saturating_add(1);
    }

    /// A command ran as `step`; `failed` names how it ended when it did not exit 0. It
    /// voids a checklist already shown: the check must be the last command.
    pub(crate) fn command(&mut self, step: usize, command: &str, failed: Option<String>) {
        self.pending = None;
        self.last_command = Some(Ran {
            step,
            command: command.to_owned(),
            failed,
        });
    }

    /// An edit or patch landed as `step`, changing `path` first. It voids a checklist
    /// already shown and every check that ran before it.
    pub(crate) fn changed(&mut self, step: usize, path: &str) {
        self.pending = None;
        self.last_change = Some((step, path.to_owned()));
    }

    /// Judges `finish` as `step`; `present` says whether an artifact path is a regular
    /// file in the tree now.
    pub(crate) fn judge(&mut self, finish: &Finish, present: &dyn Fn(&str) -> bool) -> Verdict {
        let replies = self.replies;
        let repeated = self
            .pending
            .take()
            .is_some_and(|(shown, asked)| shown == *finish && asked < replies);
        let verdict = self.checked(finish, present);
        match (verdict, self.last_command.as_ref()) {
            // The checks are judged again on the repeat, so nothing the checklist saw can
            // have gone in between.
            (Verdict::Checklist(_), Some(ran)) if repeated => Verdict::Accepted {
                check: ran.command.clone(),
                step: ran.step,
            },
            (Verdict::Checklist(text), _) => {
                self.pending = Some((finish.clone(), replies));
                Verdict::Checklist(text)
            }
            (other, _) => other,
        }
    }

    /// The first judgement of `finish`: the refusal of the first condition that fails,
    /// else the checklist.
    fn checked(&self, finish: &Finish, present: &dyn Fn(&str) -> bool) -> Verdict {
        let refuse = |why: String| Verdict::Refused(format!("finish refused: {why}"));
        if let Some(why) = vacuous(&finish.check) {
            return refuse(format!(
                "the check {:?} {why}; name the command that proves the work: its tests, its build or the task's own check",
                finish.check
            ));
        }
        let Some(ref ran) = self.last_command else {
            return refuse(format!(
                "no command has run; run `{}` and call finish again",
                finish.check
            ));
        };
        if ran.command != finish.check {
            return refuse(format!(
                "the last command, at step {}, was {:?}, not the check {:?} byte for byte; run the check last",
                ran.step, ran.command, finish.check
            ));
        }
        if let Some(ref how) = ran.failed {
            return refuse(format!(
                "the check `{}` at step {} {how}; make it pass",
                ran.command, ran.step
            ));
        }
        if let Some((step, ref path)) = self.last_change
            && step > ran.step
        {
            return refuse(format!(
                "{path} changed at step {step}, after the check at step {}; run the check again",
                ran.step
            ));
        }
        let missing: Vec<&str> = finish
            .artifacts
            .iter()
            .map(String::as_str)
            .filter(|path| !present(path))
            .collect();
        if !missing.is_empty() {
            return refuse(format!(
                "no regular file in the folder at {}",
                missing.join(", ")
            ));
        }
        let artifacts = if finish.artifacts.is_empty() {
            String::new()
        } else {
            format!("; present: {}", finish.artifacts.join(", "))
        };
        let after = if self.last_change.is_some() {
            " after your last change"
        } else {
            ""
        };
        Verdict::Checklist(format!(
            "the check `{}` passed at step {}{after}{artifacts}. Before the \
             session ends, confirm: every file and output the task asks for is where it asks; \
             no server or process the task needs was stopped; nothing temporary you made is \
             left behind. Confirm with read, grep or glob: any command, edit or patch means \
             running the check again last. Then call finish again with the same arguments to end.",
            ran.command, ran.step
        ))
    }

    /// The sealed report's `verification`: verified, with the check and its step, when the
    /// session ended by an accepted finish, else unverified.
    pub(crate) fn report(accepted: Option<(&str, usize)>) -> Value {
        match accepted {
            Some((check, step)) => json!({"verified": true, "check": check, "step": step}),
            None => json!({"verified": false}),
        }
    }
}

/// Filters whose exit is their own, not the command's they read: a check that ends in
/// one passes whatever the command before it did.
const PASS_THROUGH: [&str; 9] = [
    "tail", "head", "tee", "cat", "less", "more", "sort", "uniq", "wc",
];

/// One lexical piece of a `sh -c` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    /// A word with its quotes and backslashes removed, so `\true` and `"true"` read `true`.
    Word(String),
    /// `;` or an unquoted newline.
    Sep,
    /// `&&`.
    And,
    /// `||`.
    Or,
    /// `|` or `|&`.
    Pipe,
    /// A lone `&`, which sends the command before it to the background.
    Bg,
    /// `(` or the reserved word `{`.
    Open,
    /// `)` or the reserved word `}`.
    Close,
    /// A redirection operator.
    Redir,
}

/// How a list element joins the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Join {
    /// `;`, a newline or `&`: it runs whatever the one before did.
    Seq,
    /// `&&`.
    And,
    /// `||`.
    Or,
}

/// The word being read and the tokens read so far.
#[derive(Default)]
struct Lexer {
    /// The finished tokens.
    out: Vec<Tok>,
    /// The open word.
    word: String,
    /// Whether a word is open, even an empty one (`""`).
    started: bool,
    /// Whether part of the open word was quoted or escaped, so it is never `{` or `}`.
    quoted: bool,
}

impl Lexer {
    /// Ends the open word.
    fn flush(&mut self) {
        if !self.started {
            return;
        }
        let word = std::mem::take(&mut self.word);
        let tok = if self.quoted {
            Tok::Word(word)
        } else if word == "{" {
            Tok::Open
        } else if word == "}" {
            Tok::Close
        } else {
            Tok::Word(word)
        };
        self.out.push(tok);
        self.started = false;
        self.quoted = false;
    }

    /// Ends the open word and adds `tok`; a newline after `&&`, `||` or `|` only continues.
    fn op(&mut self, tok: Tok) {
        self.flush();
        let continues = matches!(self.out.last(), Some(Tok::And | Tok::Or | Tok::Pipe));
        if tok != Tok::Sep || !continues {
            self.out.push(tok);
        }
    }

    /// Adds `character` to the open word.
    fn push(&mut self, character: char) {
        self.started = true;
        self.word.push(character);
    }
}

/// The tokens of `text` as `sh -c` reads them: one pass, quote and escape aware. A `#` that
/// starts a word comments out the rest of the line; a `$( … )` or a backtick span stays one word.
fn lex(text: &str) -> Vec<Tok> {
    let mut lexer = Lexer::default();
    let mut quote: Option<char> = None;
    let mut sub: usize = 0;
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if let Some(open) = quote {
            let raw = sub > 0 || open == '`';
            if character == open {
                quote = None;
                if raw {
                    lexer.push(character);
                }
            } else if character == '\\' && open == '"' {
                if raw {
                    lexer.push(character);
                }
                if let Some(next) = chars.next() {
                    lexer.push(next);
                }
            } else {
                lexer.push(character);
            }
            continue;
        }
        if sub > 0 {
            lexer.push(character);
            match character {
                '(' => sub = sub.saturating_add(1),
                ')' => sub = sub.saturating_sub(1),
                '\'' | '"' | '`' => quote = Some(character),
                _ => {}
            }
            continue;
        }
        match character {
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some(next) => {
                    lexer.quoted = true;
                    lexer.push(next);
                }
            },
            '\'' | '"' | '`' => {
                lexer.quoted = true;
                lexer.started = true;
                quote = Some(character);
                if character == '`' {
                    lexer.push(character);
                }
            }
            '$' if chars.peek() == Some(&'(') => {
                lexer.push(character);
                lexer.push('(');
                chars.next();
                sub = 1;
            }
            '#' if !lexer.started => while chars.next_if(|&next| next != '\n').is_some() {},
            ' ' | '\t' | '\r' => lexer.flush(),
            '\n' | ';' => lexer.op(Tok::Sep),
            '|' => match chars.peek().copied() {
                Some('|') => {
                    chars.next();
                    lexer.op(Tok::Or);
                }
                Some('&') => {
                    chars.next();
                    lexer.op(Tok::Pipe);
                }
                _ => lexer.op(Tok::Pipe),
            },
            '&' => match chars.peek().copied() {
                Some('&') => {
                    chars.next();
                    lexer.op(Tok::And);
                }
                Some('>') => lexer.op(Tok::Redir),
                _ if !lexer.started && lexer.out.last() == Some(&Tok::Redir) => {}
                _ => lexer.op(Tok::Bg),
            },
            '<' | '>' => lexer.op(Tok::Redir),
            '(' => lexer.op(Tok::Open),
            ')' => lexer.op(Tok::Close),
            _ => lexer.push(character),
        }
    }
    lexer.flush();
    lexer.out
}

/// The tokens of `tokens` from index `from` on; none when `from` is past the end.
fn after(tokens: &[Tok], from: usize) -> &[Tok] {
    tokens.split_at(from.min(tokens.len())).1
}

/// `tokens` without the separators that end them.
fn trimmed(tokens: &[Tok]) -> &[Tok] {
    let end = match tokens.iter().rposition(|tok| *tok != Tok::Sep) {
        Some(at) => at.saturating_add(1),
        None => 0,
    };
    tokens.split_at(end.min(tokens.len())).0
}

/// The tokens of `tokens` outside every group, with their positions. A group's closing token
/// is inside it.
fn top_level(tokens: &[Tok]) -> impl Iterator<Item = (usize, &Tok)> {
    let mut depth: usize = 0;
    tokens.iter().enumerate().filter(move |&(_, tok)| {
        let outside = depth == 0;
        if *tok == Tok::Open {
            depth = depth.saturating_add(1);
        } else if *tok == Tok::Close {
            depth = depth.saturating_sub(1);
        }
        outside
    })
}

/// The last top-level token of `tokens` that `wanted` accepts, with its position.
fn last_top(tokens: &[Tok], wanted: impl Fn(&Tok) -> bool) -> Option<(usize, &Tok)> {
    let mut last = None;
    for (at, tok) in top_level(tokens) {
        if wanted(tok) {
            last = Some((at, tok));
        }
    }
    last
}

/// The last list element of `tokens` and how it joins the one before it, at the top level.
fn last_element(tokens: &[Tok]) -> (Option<Join>, &[Tok]) {
    let cut = last_top(tokens, |tok| {
        matches!(tok, Tok::Sep | Tok::Bg | Tok::And | Tok::Or)
    });
    match cut {
        Some((at, tok)) => {
            let join = if *tok == Tok::And {
                Join::And
            } else if *tok == Tok::Or {
                Join::Or
            } else {
                Join::Seq
            };
            (Some(join), after(tokens, at.saturating_add(1)))
        }
        None => (None, tokens),
    }
}

/// The last stage of the pipeline `element`, after its last top-level `|`.
fn last_stage(element: &[Tok]) -> Option<&[Tok]> {
    let (pipe, _) = last_top(element, |tok| *tok == Tok::Pipe)?;
    Some(after(element, pipe.saturating_add(1)))
}

/// The text of `tok` when it is a word.
fn word(tok: &Tok) -> Option<&str> {
    if let Tok::Word(ref text) = *tok {
        Some(text.as_str())
    } else {
        None
    }
}

/// The program the first word of `tokens` runs, without a directory.
fn program(tokens: &[Tok]) -> Option<&str> {
    tokens
        .iter()
        .find_map(word)
        .and_then(|first| first.rsplit('/').next())
}

/// The inside of `element` when one group wraps all of it: `(true)`, `{ true; }`.
fn group(element: &[Tok]) -> Option<&[Tok]> {
    let (first, rest) = element.split_first()?;
    let (last, inner) = rest.split_last()?;
    let single = *first == Tok::Open && *last == Tok::Close && top_level(element).nth(1).is_none();
    single.then_some(inner)
}

/// Deepest nest of groups read; deeper is refused, so a `((((…` of any length costs a bounded walk.
const MAX_GROUPS: usize = 16;

/// Whether `element` passes whatever came before it: a no-op, a print or `exit 0`, alone or
/// as the last command of a group.
fn passes_anyway(element: &[Tok]) -> bool {
    let mut element = element;
    for _ in 0..MAX_GROUPS {
        let Some(inner) = group(element) else {
            let words: Vec<&str> = element.iter().filter_map(word).collect();
            return match *words.as_slice() {
                [] => false,
                ["exit"] | ["exit", "0"] => true,
                _ => matches!(program(element), Some("true" | ":" | "echo" | "printf")),
            };
        };
        let (join, last) = last_element(trimmed(inner));
        if join == Some(Join::And) {
            return false;
        }
        element = last;
    }
    true
}

/// Whether `word` is a cluster of short options ending in `o`: `-o`, `-euo`.
fn is_o_option(word: &str) -> bool {
    word.strip_prefix('-').is_some_and(|rest| {
        rest.ends_with('o') && rest.bytes().all(|byte| byte.is_ascii_alphabetic())
    })
}

/// Whether a `set` among `tokens` turns on `pipefail`: `set -o pipefail`, `set -euo pipefail`.
fn sets_pipefail(tokens: &[Tok]) -> bool {
    tokens.iter().enumerate().any(|(at, tok)| {
        let starts = at
            .checked_sub(1)
            .and_then(|before| tokens.get(before))
            .is_none_or(|before| !matches!(before, Tok::Word(_) | Tok::Redir));
        if !starts || !matches!(tok, Tok::Word(word) if word == "set") {
            return false;
        }
        let args: Vec<&str> = after(tokens, at.saturating_add(1))
            .iter()
            .map_while(word)
            .collect();
        args.windows(2)
            .any(|pair| matches!(*pair, [flag, "pipefail"] if is_o_option(flag)))
    })
}

/// Why `check` cannot fail whatever the work did, or `None`. Read from the text alone,
/// as `sh -c` would run it: a no-op or a bare `echo`; a last list element after `||`, `;`
/// or a newline that passes anyway (`|| true`, `; echo done`, `|| (true)`, `|| exit 0`); a
/// pipeline whose last stage is a pass-through filter (`| tail`), unless `set -o pipefail`
/// ran before it; or a trailing `&` that sends the command to the background. Quotes,
/// escapes and comments are read as the shell reads them. It names the plain ways, not every
/// way (ADR 0268).
fn vacuous(check: &str) -> Option<&'static str> {
    let tokens = lex(check);
    let tokens = trimmed(&tokens);
    if tokens.last() == Some(&Tok::Bg) {
        return Some("sends its command to the background");
    }
    let (join, element) = last_element(tokens);
    match join {
        Some(Join::Seq | Join::Or) if passes_anyway(element) => {
            return Some("ends by passing whatever came before");
        }
        None if passes_anyway(element)
            && !element
                .iter()
                .any(|tok| matches!(tok, Tok::Pipe | Tok::Redir)) =>
        {
            return Some(if matches!(program(element), Some("echo" | "printf")) {
                "only prints"
            } else {
                "does nothing"
            });
        }
        _ => {}
    }
    let filtered = last_stage(element)
        .and_then(program)
        .is_some_and(|stage| PASS_THROUGH.contains(&stage));
    let before = tokens
        .split_at(tokens.len().saturating_sub(element.len()))
        .0;
    if filtered && !sets_pipefail(before) {
        return Some(
            "exits as its last filter does, not as the command it reads; drop the filter or set -o pipefail",
        );
    }
    None
}

/// Seeded simulations of the gate against an independent rule (larry#559).
#[cfg(test)]
#[path = "sim_finish.rs"]
mod sim;
