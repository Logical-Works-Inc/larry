//! Which tests the source holds for a system, read from its `mod` lines, its `include!`s and its
//! `cfg`s (larry#1068, ADR 0273). `tests/windows_gates.rs` compares the systems with it.
//!
//! Source: the Rust Reference, "Conditional compilation", "The path attribute" and "Modules"; the
//! standard library's `include!`. Requirement: the reader is right about every binary that holds
//! tests, so each mounts this file, and the one test at its end runs in each. A spelling this
//! reader cannot follow is refused, never guessed.

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What a reader returns.
type Check<T = ()> = Result<T, Box<dyn Error>>;

/// The binaries of the package that hold tests: the name in the list, the crate and the root.
pub(crate) const ROOTS: [(&str, &str, &str); 4] = [
    ("lib", "lgwks_larry", "src/lib.rs"),
    ("larry", "larry", "src/bin/larry.rs"),
    ("it", "it", "tests/it.rs"),
    (
        "repository_gates",
        "repository_gates",
        "tests/repository_gates.rs",
    ),
];

/// The deepest module a walk enters, so a `#[path]` cycle ends.
const MAX_DEPTH: usize = 32;

/// A system the source is read for.
#[derive(Clone, Copy)]
struct System {
    /// Its `target_os`.
    os: &'static str,
    /// Whether the one optional test feature is on.
    rerank: bool,
}

/// What one target's source holds for one system.
#[derive(Default)]
pub(crate) struct Built {
    /// The path of every test.
    pub(crate) tests: BTreeSet<String>,
    /// Every module and test a `cfg` takes away, the outermost alone.
    pub(crate) off: BTreeSet<String>,
    /// Every file read.
    pub(crate) files: BTreeSet<PathBuf>,
}

/// The attributes seen since the last item.
#[derive(Default)]
struct Pending {
    /// The predicates of its `cfg`s.
    cfgs: Vec<String>,
    /// Its `#[path]`.
    path: Option<String>,
    /// Whether it is a `#[test]`.
    test: bool,
}

/// The parts of `text` between the commas no bracket holds.
fn parts(text: &str) -> Vec<&str> {
    let mut depth = 0_usize;
    text.split(|character: char| {
        match character {
            '(' => depth = depth.saturating_add(1),
            ')' => depth = depth.saturating_sub(1),
            _ => {}
        }
        character == ',' && depth == 0
    })
    .map(str::trim)
    .filter(|part| !part.is_empty())
    .collect()
}

/// Whether the `cfg` predicate `text` holds on `system` in a test build. One this reader does not
/// know is refused, never guessed.
fn holds(text: &str, system: System) -> Check<bool> {
    let text = text.trim();
    let inside = |name: &str| {
        text.strip_prefix(name)?
            .strip_prefix('(')?
            .strip_suffix(')')
    };
    if let Some(inner) = inside("not") {
        return Ok(!holds(inner, system)?);
    }
    if let Some(inner) = inside("all") {
        return parts(inner)
            .iter()
            .try_fold(true, |all, part| Ok(all & holds(part, system)?));
    }
    if let Some(inner) = inside("any") {
        return parts(inner)
            .iter()
            .try_fold(false, |any, part| Ok(any | holds(part, system)?));
    }
    let value = |key: &str| {
        let rest = text.strip_prefix(key)?.trim_start().strip_prefix('=')?;
        rest.trim().strip_prefix('"')?.strip_suffix('"')
    };
    if let Some(os) = value("target_os") {
        return Ok(os == system.os);
    }
    if let Some(feature) = value("feature") {
        return Ok(feature != "rerank" || system.rerank);
    }
    match text {
        "test" => Ok(true),
        "windows" => Ok(system.os == "windows"),
        "unix" => Ok(system.os != "windows"),
        _ => Err(format!("no rule reads the predicate `{text}`").into()),
    }
}

/// The name an item line declares with `keyword`, whatever its visibility and qualifiers.
fn declared<'line>(line: &'line str, keyword: &str) -> Option<&'line str> {
    let mut words = line.split_whitespace();
    let known = |word: &&str| {
        word.starts_with("pub")
            || word.starts_with("in ")
            || word.ends_with(')')
            || *word == "async"
    };
    let found = words.by_ref().find(|word| !known(word))?;
    if found != keyword {
        return None;
    }
    words
        .next()?
        .split(|character: char| !(character.is_alphanumeric() || character == '_'))
        .next()
        .filter(|name| !name.is_empty())
}

/// The file a `mod name;` names: its `#[path]`, else `name.rs` or `name/mod.rs` below `base`.
fn module_file(own: &Path, base: &Path, name: &str, path: Option<&str>) -> PathBuf {
    if let Some(path) = path {
        return own.join(path);
    }
    let flat = base.join(format!("{name}.rs"));
    match flat.is_file() {
        true => flat,
        false => base.join(name).join("mod.rs"),
    }
}

/// Where one file stands in the tree.
struct Place {
    /// The module path of the file, `""` for a root.
    module: String,
    /// Whether its children sit beside it, as those of a root, a `mod.rs` and a `#[path]` file do.
    beside: bool,
    /// How many files are above it.
    depth: usize,
}

/// `name` below `module`.
fn joined(module: &str, name: &str) -> String {
    match module {
        "" => name.to_owned(),
        _ => format!("{module}::{name}"),
    }
}

/// The last name of the path an attribute starts with, `test` of `tokio::test(..)`.
fn attribute_name(text: &str) -> &str {
    let known = |character: char| character.is_alphanumeric() || matches!(character, '_' | ':');
    let path = text.split(|character: char| !known(character)).next();
    path.and_then(|path| path.rsplit("::").next())
        .unwrap_or_default()
}

/// Whether the attribute `text` keeps a test from running unseen: an `ignore`, or a `cfg_attr`
/// that adds one, makes a test or decides what is built.
fn hides(text: &str) -> bool {
    let bare = text.trim_start_matches(['#', '!', '[']);
    let Some(conditional) = bare.strip_prefix("cfg_attr(") else {
        return attribute_name(bare) == "ignore";
    };
    let inner = conditional.strip_suffix(")]").unwrap_or(conditional);
    parts(inner)
        .into_iter()
        .skip(1)
        .any(|added| ["cfg", "cfg_attr", "ignore", "path", "test"].contains(&attribute_name(added)))
}

/// The file an `include!("..");` item names.
fn included(line: &str) -> Option<&str> {
    line.strip_prefix("std::")
        .unwrap_or(line)
        .strip_prefix("include!(\"")?
        .strip_suffix("\");")
}

/// One attribute's part in what the next item is.
fn attribute(text: &str, pending: &mut Pending, file: &Path) -> Check {
    let inner = |name: &str| text.strip_prefix(name)?.strip_suffix(")]");
    if let Some(cfg) = inner("#[cfg(") {
        pending.cfgs.push(cfg.to_owned());
    } else if let Some(cfg) = inner("#![cfg(") {
        // A whole file switched off from inside hides from the `mod` line that names it.
        if cfg != "test" {
            return Err(format!("{}: gate the `mod` line, not `{text}`", file.display()).into());
        }
    } else if hides(text) {
        return Err(format!("{}: `{text}` hides a test", file.display()).into());
    } else if let Some(path) = text.strip_prefix("#[path = \"") {
        pending.path = path.strip_suffix("\"]").map(str::to_owned);
    } else if text == "#[test]" {
        pending.test = true;
    }
    Ok(())
}

/// What follows on a line whose literal, open at its start, ends at `end`; `None` when it does
/// not end here. No backslash escapes in a `raw` one.
fn closed<'line>(line: &'line str, end: &str, raw: bool) -> Option<&'line str> {
    let mut rest = line;
    loop {
        let at = rest.find(end)?;
        match rest.find('\\').filter(|&escape| !raw && escape < at) {
            Some(escape) => {
                let mut after = rest.get(escape.saturating_add(1)..)?.chars();
                after.next()?;
                rest = after.as_str();
            }
            None => return rest.get(at.saturating_add(end.len())..),
        }
    }
}

/// The lines of `text` that open outside a string literal: a source quoted in a test declares
/// nothing.
fn code(text: &str) -> Vec<&str> {
    let mut kept = Vec::new();
    // The literal open at the start of a line: what ends it, and whether it is raw.
    let mut open: Option<(String, bool)> = None;
    for line in text.lines() {
        let mut rest = line;
        if let Some((end, raw)) = open.take() {
            let Some(after) = closed(rest, &end, raw) else {
                open = Some((end, raw));
                continue;
            };
            rest = after;
        } else {
            kept.push(line);
        }
        while let Some((before, after)) = rest.split_once('"') {
            if before.contains("//") {
                break;
            }
            rest = after;
            // `'"'` is a character, not the start of a literal.
            if before.ends_with('\'') || before.ends_with("'\\") {
                continue;
            }
            let bare = before.trim_end_matches('#');
            let hashes = before.get(bare.len()..).unwrap_or_default();
            let (end, raw) = (format!("\"{hashes}"), bare.ends_with('r'));
            match closed(rest, &end, raw) {
                Some(after) => rest = after,
                None => {
                    open = Some((end, raw));
                    break;
                }
            }
        }
    }
    kept
}

/// The inline modules open at one place: the indent that closes each, its path, the directory of
/// its children and whether it is on.
type Open = Vec<(usize, String, PathBuf, bool)>;

/// Reads `file`, rustfmt's one item to a line, and every file it declares or includes.
fn walk(file: &Path, place: &Place, system: System, built: &mut Built) -> Check {
    if place.depth > MAX_DEPTH {
        return Err(format!("{} nests past {MAX_DEPTH} files", file.display()).into());
    }
    let text = fs::read_to_string(file).map_err(|error| format!("{}: {error}", file.display()))?;
    built.files.insert(file.to_owned());
    let mut open = Open::new();
    let mut pending = Pending::default();
    let mut lines = code(&text).into_iter();
    while let Some(line) = lines.next() {
        let indent = line.len().saturating_sub(line.trim_start().len());
        let mut line = line.trim().to_owned();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        if line.starts_with("#[") || line.starts_with("#![") {
            while !line.ends_with(']') {
                line.push_str(lines.next().ok_or("an attribute that never ends")?.trim());
            }
            attribute(&line, &mut pending, file)?;
            continue;
        }
        if line == "}" && open.last().is_some_and(|&(at, ..)| at == indent) {
            open.pop();
        }
        let here = std::mem::take(&mut pending);
        if let Some((next, place)) = item(
            &line,
            indent,
            &here,
            (file, place),
            system,
            &mut open,
            built,
        )? {
            walk(&next, &place, system, built)?;
        }
    }
    Ok(())
}

/// Takes one item line of the file at `at` in: a test, an inline module, or the file it returns.
fn item(
    line: &str,
    indent: usize,
    here: &Pending,
    at: (&Path, &Place),
    system: System,
    open: &mut Open,
    built: &mut Built,
) -> Check<Option<(PathBuf, Place)>> {
    let (file, place) = at;
    let own = file.parent().ok_or("a source with no directory")?;
    let (module, base, on) = match open.last() {
        Some(&(_, ref module, ref base, on)) => (module.clone(), base.clone(), on),
        None => {
            let children = match place.beside {
                true => own.to_owned(),
                false => own.join(file.file_stem().ok_or("a source with no stem")?),
            };
            (place.module.clone(), children, true)
        }
    };
    let mut kept = true;
    for cfg in &here.cfgs {
        kept &= holds(cfg, system)?;
    }
    let depth = place.depth.saturating_add(1);
    if let Some(name) = included(line) {
        // Its items are this module's own, and the files of its modules sit beside it.
        let place = Place {
            module,
            beside: true,
            depth,
        };
        return Ok((on && kept).then(|| (own.join(name), place)));
    }
    let test = declared(line, "fn").filter(|_| here.test);
    let Some(name) = declared(line, "mod").or(test) else {
        return Ok(None);
    };
    let path = joined(&module, name);
    if on && !kept {
        built.off.insert(path.clone());
    }
    let on = on && kept;
    if test.is_some() {
        if on {
            built.tests.insert(path);
        }
    } else if line.ends_with('{') {
        open.push((indent, path, base.join(name), on));
    } else if on && line.ends_with(';') {
        let from = if open.is_empty() { own } else { &base };
        let next = module_file(from, &base, name, here.path.as_deref());
        let place = Place {
            module: path,
            beside: here.path.is_some() || next.ends_with("mod.rs"),
            depth,
        };
        return Ok(Some((next, place)));
    }
    Ok(None)
}

/// What the target rooted at `root` holds on `os`.
pub(crate) fn built(root: &Path, os: &'static str, rerank: bool) -> Check<Built> {
    let mut built = Built::default();
    let place = Place {
        module: String::new(),
        beside: true,
        depth: 0,
    };
    walk(root, &place, System { os, rerank }, &mut built)?;
    Ok(built)
}

/// The tests this very binary lists, as libtest prints them, with `extra` flags after `--list`.
pub(crate) fn listing(extra: &[&str]) -> Check<Vec<String>> {
    let output = Command::new(std::env::current_exe()?)
        .args(["--list", "--format", "terse"])
        .args(extra)
        .output()?;
    if !output.status.success() {
        return Err(format!(
            "the test binary refused --list: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }
    let text = String::from_utf8(output.stdout)?;
    Ok(text
        .lines()
        .filter_map(|line| line.strip_suffix(": test"))
        .map(str::to_owned)
        .collect())
}

/// The reader is right about the binary that runs this: the tests the source holds for this
/// system are the tests the binary lists, so a spelling the reader cannot see fails here.
#[test]
fn the_source_read_for_this_system_is_the_binary_that_runs() -> Check {
    let name = env!("CARGO_CRATE_NAME");
    let (.., root) = ROOTS
        .into_iter()
        .find(|&(_, known, _)| known == name)
        .ok_or_else(|| format!("ROOTS names no root of the crate {name}"))?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(root);
    let read = built(&root, std::env::consts::OS, cfg!(feature = "rerank"))?.tests;
    let listed: BTreeSet<String> = listing(&[])?.into_iter().collect();
    let differ: Vec<&String> = read.symmetric_difference(&listed).collect();
    assert!(
        differ.is_empty(),
        "the source and the binary name different tests: {differ:#?}"
    );
    Ok(())
}
