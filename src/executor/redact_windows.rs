//! Finding a Windows directory in text (larry#962). Windows takes `C:\Users\al`, `c:/users/AL` and
//! `\\?\C:\Users\al` as one path, and JSON doubles each backslash, so a byte search would let most
//! spellings of a hidden path through. Source: Microsoft, "Naming Files, Paths, and Namespaces".
//! Nothing here asks which system it runs on, so every host tests it.

/// Longest run of separators read as one: a share's two, escaped twice. It bounds the look at
/// each place in the text.
const MAX_RUN: usize = 8;

/// One directory, split at its separators, with no verbatim prefix.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct WindowsPath {
    /// Separators it opens with: two for a share, one for a root with no drive, none for a drive.
    lead: usize,
    /// Its names, the drive or the server first.
    parts: Vec<String>,
}

impl WindowsPath {
    /// The directory `text` names, or `None` when it has no directory of its own: a drive, a
    /// share or a root.
    pub(super) fn parse(text: &str) -> Option<Self> {
        let bare = match verbatim(text) {
            Some(inner) => match after_name(inner, "UNC") {
                Some(share) if separators(share).0 > 0 => Err(share),
                _ => Ok(inner),
            },
            None => Ok(text),
        };
        let (lead, names) = match bare {
            Err(share) => (2, share),
            Ok(plain) => (separators(plain).0.min(2), plain),
        };
        let parts: Vec<String> = names
            .split(['\\', '/'])
            .filter(|name| !name.is_empty() && *name != ".")
            .map(str::to_owned)
            .collect();
        let roots = match parts.first() {
            _ if lead == 2 => 2,
            Some(first) if first.ends_with(':') => 1,
            _ => 0,
        };
        (parts.len() > roots).then_some(Self { lead, parts })
    }

    /// Bytes of its names: a directory inside another has more, however either was spelled.
    pub(super) fn length(&self) -> usize {
        self.parts
            .iter()
            .fold(self.parts.len(), |sum, part| sum.saturating_add(part.len()))
    }

    /// `text` with this directory called `name` wherever it is not merely the start of a longer
    /// name, as `rename` does for a Unix path.
    pub(super) fn renamed(&self, text: &str, name: &str) -> String {
        let mut shown = String::with_capacity(text.len());
        let mut rest = text;
        loop {
            if let Some(after) = self.after(rest).filter(|after| !super::longer(after)) {
                shown.push_str(name);
                rest = after;
                continue;
            }
            let mut characters = rest.chars();
            let Some(kept) = characters.next() else {
                return shown;
            };
            shown.push(kept);
            rest = characters.as_str();
        }
    }

    /// What follows this directory when `text` begins with it, in any spelling.
    fn after<'text>(&self, text: &'text str) -> Option<&'text str> {
        let (lead, mut rest) = match verbatim(text) {
            Some(inner) if self.lead == 2 => (1, after_name(inner, "UNC")?),
            Some(inner) => (self.lead, inner),
            None => (self.lead, text),
        };
        if lead > 0 {
            rest = after_run(rest, lead)?;
        }
        for (place, part) in self.parts.iter().enumerate() {
            if place > 0 {
                rest = after_run(rest, 1)?;
            }
            rest = after_name(rest, part)?;
        }
        Some(rest)
    }
}

/// The separators `text` begins with, at most [`MAX_RUN`], and what follows them.
fn separators(text: &str) -> (usize, &str) {
    let run = text
        .bytes()
        .take(MAX_RUN)
        .take_while(|byte| matches!(*byte, b'\\' | b'/'))
        .count();
    (run, text.split_at(run).1)
}

/// What follows the separators `text` begins with, when there are at least `fewest`.
fn after_run(text: &str, fewest: usize) -> Option<&str> {
    let (run, rest) = separators(text);
    (run >= fewest).then_some(rest)
}

/// What follows the verbatim prefix `\\?\`, escaped or not, when `text` begins with one.
fn verbatim(text: &str) -> Option<&str> {
    after_run(after_run(text, 2)?.strip_prefix('?')?, 1)
}

/// What follows `name` when `text` begins with it in any letter case.
fn after_name<'text>(text: &'text str, name: &str) -> Option<&'text str> {
    let mut rest = text.chars();
    for want in name.chars() {
        let got = rest.next()?;
        if got != want && !got.to_lowercase().eq(want.to_lowercase()) {
            return None;
        }
    }
    Some(rest.as_str())
}

/// Seeded simulations of the spellings.
#[cfg(test)]
#[path = "sim_redact_windows.rs"]
mod sim;
