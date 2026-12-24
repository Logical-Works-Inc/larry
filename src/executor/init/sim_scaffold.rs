//! Seeded simulations of the `/init` reading rules (larry#684): the merge into an `AGENTS.md`
//! the person wrote, the language count, the commands each manifest declares and what never
//! reaches the file. Sources: `CommonMark` 4.2 and 4.5 (ATX headings, code fences), CWE-74
//! (text of a folder read as an instruction) and CWE-400 (an unbounded read).

use std::path::{Path, PathBuf};

use lgwks_macros::Error;
use lgwks_std::seeded::{DrawError, Seeded};

#[cfg(unix)]
use super::scaffold;
#[cfg(unix)]
use super::{MAX_MANIFESTS, MAX_READ_BYTES};
use super::{ScaffoldError, command_folder, has_target, headings, languages, merged, plain};
#[cfg(unix)]
use crate::executor::sim_tree::{Scratch, scratch};
use crate::sim_error::SimError;

/// Why a simulation of the reading rules could not run.
#[derive(Debug, Error)]
enum Fault {
    /// A shared helper failed.
    #[error("{0}")]
    Sim(#[from] SimError),
    /// A fixture could not be written.
    #[error("fixture: {0}")]
    Io(#[from] std::io::Error),
    /// The seeded stream refused a draw.
    #[error("draw: {0}")]
    Draw(#[from] DrawError),
    /// A bound does not fit this platform.
    #[error("bound: {0}")]
    Range(#[from] std::num::TryFromIntError),
    /// A folder the case expects to read was refused.
    #[error("{0}")]
    Refused(#[from] ScaffoldError),
}

/// Seeds each simulation runs.
const SEEDS: u64 = 512;

/// The three sections the merge is given, as `/init` writes them.
fn sections() -> [(&'static str, String); 3] {
    [
        ("Languages", String::from("## Languages\n\n- Rust\n")),
        ("Build", String::from("## Build\n\n- `b`\n")),
        ("Test", String::from("## Test\n\n- `t`\n")),
    ]
}

/// A person's `AGENTS.md` drawn line by line, with the headings it truly has.
fn drawn(rng: &mut Seeded) -> Result<(String, [bool; 3]), Fault> {
    let names = ["Languages", "Build", "Test"];
    let end = if rng.below(2)? == 0 { "\n" } else { "\r\n" };
    let mut lines: Vec<String> = Vec::new();
    let mut has = [false; 3];
    for _ in 0..rng.below(6)? {
        let which = rng.index(names.len())?;
        let name = *names.get(which).ok_or(SimError::Missing("a name"))?;
        match rng.below(5)? {
            0 => {
                let marks = "#".repeat(rng.index(3)?.saturating_add(1));
                let title = if rng.below(2)? == 0 {
                    name.to_ascii_uppercase()
                } else {
                    format!("{name} ##")
                };
                lines.push(format!("{marks} {title}"));
                *has.get_mut(which).ok_or(SimError::Missing("a flag"))? = true;
            }
            1 => {
                // A heading inside a fence is code, whichever mark the fence has.
                let fence = if rng.below(2)? == 0 { "```" } else { "~~~~" };
                lines.push(format!("{fence}sh"));
                lines.push(format!("## {name}"));
                lines.push(String::from(fence));
            }
            2 => lines.push(format!("{name} is described in prose.")),
            3 => lines.push(format!("## {name} notes")),
            _ => lines.push(String::new()),
        }
    }
    // A fence nobody closed holds every line after it.
    if rng.below(4)? == 0 {
        lines.push(String::from("````"));
        lines.push(String::from("```"));
        lines.push(String::from("## Test"));
    }
    let mut text = lines.join(end);
    if !text.is_empty() && rng.below(2)? == 0 {
        text.push_str(end);
    }
    Ok((text, has))
}

/// For 512 seeds of a person's file: every byte of it stays, in front; each section it had no
/// heading for is added once and no other; a file with all three is left alone.
#[test]
fn sim_init_merge_keeps_every_byte_and_adds_only_missing_sections() -> Result<(), Fault> {
    let mut nothing = 0_u32;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let (text, has) = drawn(&mut rng)?;
        let Some(whole) = merged(Some(&text), &sections()) else {
            assert_eq!(has, [true; 3], "seed {seed}: {text:?}");
            nothing = nothing.saturating_add(1);
            continue;
        };
        let added = whole.strip_prefix(&text);
        let added = added.ok_or(SimError::Missing("the person's bytes in front"))?;
        let crlf = text.contains("\r\n");
        for ((name, body), present) in sections().into_iter().zip(has) {
            let body = if crlf {
                body.replace('\n', "\r\n")
            } else {
                body
            };
            assert_eq!(
                added.matches(&body).count(),
                usize::from(!present),
                "seed {seed}: {name} in {added:?}"
            );
        }
        if crlf {
            assert_eq!(
                added.matches('\n').count(),
                added.matches("\r\n").count(),
                "seed {seed}: a bare newline in a CRLF file"
            );
        }
        // The added sections are headings a reader sees, not code in a fence left open.
        let (seen, left) = headings(&whole);
        assert_eq!(left, None, "seed {seed}: {whole:?}");
        assert!(
            ["languages", "build", "test"]
                .iter()
                .all(|name| seen.contains(*name)),
            "seed {seed}: {whole:?}"
        );
        assert_eq!(merged(Some(&whole), &sections()), None, "seed {seed}");
    }
    assert!(nothing > 0, "no seed drew a file with every section");
    Ok(())
}

/// The new file, an empty one and the exact joins of a short one.
#[test]
fn sim_init_merge_writes_these_exact_bytes() {
    let all = "## Languages\n\n- Rust\n\n## Build\n\n- `b`\n\n## Test\n\n- `t`\n";
    assert_eq!(
        merged(None, &sections()),
        Some(format!("# AGENTS.md\n\n{all}"))
    );
    assert_eq!(merged(Some(""), &sections()), Some(String::from(all)));
    assert_eq!(merged(Some("a"), &sections()), Some(format!("a\n\n{all}")));
    assert_eq!(
        merged(Some("a\n"), &sections()),
        Some(format!("a\n\n{all}"))
    );
    assert_eq!(
        merged(Some("~~~\n"), &sections()),
        Some(format!("~~~\n~~~\n\n{all}"))
    );
    // A shorter run of the mark does not close a longer fence, and text after it does not.
    assert_eq!(headings("````\n```\n# a\n").1, Some("````"));
    assert_eq!(headings("```\n```rs\n# a\n").1, Some("```"));
    assert_eq!(headings("```\n```  \n# a\n").1, None);
    assert!(headings("``\n# a\n").0.contains("a"));
}

/// The count orders the languages, equal counts by name; a header counts with C++ only when
/// the folder has C++.
#[test]
fn sim_init_languages_are_ordered_by_count_then_name() {
    let listed = |names: &[&str]| {
        let files: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
        languages(&files)
    };
    assert_eq!(
        listed(&["a.rs", "b.go", "c.rs", "d.py", "e.txt", "rs", "f.RS"]),
        ["Rust", "Go", "Python"]
    );
    assert_eq!(listed(&["a.h", "b.h", "c.rs"]), ["C", "Rust"]);
    assert_eq!(
        listed(&["a.c", "b.h", "x.rs", "y.rs", "z.rs"]),
        ["Rust", "C"]
    );
    assert_eq!(listed(&["a.c", "b.cc", "d.h"]), ["C++", "C"]);
    assert_eq!(
        listed(&["a.tsx", "b.ts", "c.jsx"]),
        ["TypeScript", "JavaScript"]
    );
    assert!(listed(&["README", "a.md"]).is_empty());
}

/// For 512 seeds of a name made of any characters: it is plain only when a shell and Markdown
/// read each character as itself (CWE-74).
#[test]
fn sim_init_a_command_carries_only_plain_folder_names() -> Result<(), Fault> {
    let characters = [
        'a', 'Z', '7', '_', '-', '.', ' ', '$', '(', ')', '`', ';', '&', '|', '\n', '"', '\'', '*',
        'é', '\u{202e}', '<', '>', '\\', '#',
    ];
    let safe = ['a', 'Z', '7', '_', '-', '.'];
    let mut passed = 0_u32;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let mut name = String::new();
        for _ in 0..=rng.below(3)? {
            let drawn = characters.get(rng.index(characters.len())?);
            name.push(*drawn.ok_or(SimError::Missing("a character"))?);
        }
        let want = !name.starts_with('-') && name.chars().all(|ch| safe.contains(&ch));
        assert_eq!(plain(&name), want, "seed {seed}: {name:?}");
        passed = passed.saturating_add(u32::from(want));
    }
    assert!(passed > 0, "no seed drew a plain name");
    assert_eq!(command_folder(Path::new("")), Some(String::new()));
    assert_eq!(
        command_folder(Path::new("a/b.c")),
        Some(String::from("a/b.c"))
    );
    for refused in ["a/$x", "../a", "/a", "a/-b"] {
        assert_eq!(command_folder(Path::new(refused)), None, "{refused}");
    }
    Ok(())
}

/// A rule is a target; a variable, an indented line and a longer name are not (GNU make
/// manual, "Rule Syntax" and "Setting Variables").
#[test]
fn sim_init_a_make_target_is_a_rule_and_not_a_variable() {
    for rule in ["test:\n", "test :\n", "test: build\n", "x:\ntest::\n"] {
        assert!(has_target(rule, "test"), "{rule:?}");
    }
    for other in [
        "test := 1\n",
        "test=1\n",
        "tests:\n",
        "\ttest:\n",
        "# test:\n",
    ] {
        assert!(!has_target(other, "test"), "{other:?}");
    }
}

/// A folder holding `files`, each with its text.
#[cfg(unix)]
fn folder(label: &str, files: &[(&str, &str)]) -> Result<Scratch, Fault> {
    let root = scratch(label)?;
    for &(name, text) in files {
        let path = root.join(name);
        let parent = path.parent().ok_or(SimError::Missing("a parent"))?;
        std::fs::create_dir_all(parent)?;
        std::fs::write(path, text)?;
    }
    Ok(root)
}

/// The proposal and notes for a folder whose every file is listed.
#[cfg(unix)]
fn read_all(root: &Path, names: &[&str]) -> Result<(String, Vec<String>), Fault> {
    let listed: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
    let found = scaffold(root, root, &listed, &listed)?;
    let proposal = found.proposal.ok_or(SimError::Missing("a proposal"))?;
    Ok((proposal, found.notes))
}

/// The two command sections of a proposal.
#[cfg(unix)]
fn commands(proposal: &str) -> Result<&str, Fault> {
    let (_, after) = proposal
        .split_once("## Build\n\n")
        .ok_or(SimError::Missing("a Build section"))?;
    Ok(after)
}

/// The commands of one folder per package manager and per manifest rule.
#[cfg(unix)]
#[test]
fn sim_init_each_manifest_declares_exactly_these_commands() -> Result<(), Fault> {
    let scripts = r#"{"scripts":{"build":"b","test":"t"}}"#;
    let cases: [(&[(&str, &str)], &str); 10] = [
        (
            &[("package.json", scripts)],
            "- `npm run build`\n\n## Test\n\n- `npm test`\n",
        ),
        (
            &[("package.json", scripts), ("pnpm-lock.yaml", "")],
            "- `pnpm run build`\n\n## Test\n\n- `pnpm test`\n",
        ),
        (
            &[("package.json", scripts), ("yarn.lock", "")],
            "- `yarn run build`\n\n## Test\n\n- `yarn test`\n",
        ),
        (
            &[("package.json", scripts), ("bun.lockb", "")],
            "- `bun run build`\n\n## Test\n\n- `bun test`\n",
        ),
        // A nested package takes the root's lock file when it has none of its own.
        (
            &[("web/package.json", scripts), ("bun.lock", "")],
            "- `cd web && bun run build`\n\n## Test\n\n- `cd web && bun test`\n",
        ),
        (
            &[(
                "package.json",
                r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#,
            )],
            "- none found\n\n## Test\n\n- none found\n",
        ),
        // A workspace covers its members.
        (
            &[
                ("Cargo.toml", "[workspace.package]\n"),
                ("a/Cargo.toml", "[package]\n"),
            ],
            "- `cargo build --workspace`\n\n## Test\n\n- `cargo test --workspace`\n",
        ),
        // With no workspace above them each crate is its own, and a lock file is named.
        (
            &[
                ("a/Cargo.toml", ""),
                ("a/Cargo.lock", ""),
                ("b/Cargo.toml", ""),
            ],
            "- `cd a && cargo build --locked`\n- `cd b && cargo build`\n\n## Test\n\n\
             - `cd a && cargo test --locked`\n- `cd b && cargo test`\n",
        ),
        (
            &[
                ("CMakeLists.txt", "project(a)\n"),
                ("lib/CMakeLists.txt", "enable_testing()\n"),
                ("pyproject.toml", "[project]\n"),
                ("Makefile", "build:\n"),
            ],
            "- `cmake -S . -B build && cmake --build build`\n- `make build`\n\n## Test\n\n\
             - none found\n",
        ),
        (
            &[
                ("CMakeLists.txt", "  enable_testing()\n"),
                (
                    "pyproject.toml",
                    "[build-system]\n[tool.pytest.ini_options]\n",
                ),
                ("go.mod", "module a\n"),
            ],
            "- `cmake -S . -B build && cmake --build build`\n- `go build ./...`\n\
             - `python -m build`\n\n## Test\n\n- `ctest --test-dir build`\n- `go test ./...`\n\
             - `pytest`\n",
        ),
    ];
    for (number, &(files, want)) in cases.iter().enumerate() {
        let root = folder("init-manifests", files)?;
        let names: Vec<&str> = files.iter().map(|file| file.0).collect();
        let (proposal, notes) = read_all(&root, &names)?;
        assert_eq!(commands(&proposal)?, want, "case {number}");
        assert!(notes.is_empty(), "case {number}: {notes:?}");
    }
    Ok(())
}

/// What cannot be used is named in a note and kept out of the file; the manifests past the
/// bound are counted.
#[cfg(unix)]
#[test]
fn sim_init_says_what_it_left_out() -> Result<(), Fault> {
    let hostile = [
        "$(touch pwned)/go.mod",
        "a b/Makefile",
        "-rf/go.mod",
        "`x`/go.mod",
    ];
    let mut files: Vec<(&str, &str)> = hostile.iter().map(|name| (*name, "build:\n")).collect();
    files.push(("package.json", "{"));
    let root = folder("init-left-out", &files)?;
    let names: Vec<&str> = files.iter().map(|file| file.0).collect();
    let (proposal, notes) = read_all(&root, &names)?;
    assert_eq!(
        commands(&proposal)?,
        "- none found\n\n## Test\n\n- none found\n"
    );
    assert!(!proposal.contains("pwned"), "{proposal}");
    assert_eq!(notes.len(), 2, "{notes:?}");
    let bad_json = notes.first().ok_or(SimError::Missing("the first note"))?;
    assert!(
        bad_json.starts_with("package.json is not valid JSON, so no command was read from it: "),
        "{bad_json}"
    );
    assert_eq!(
        notes.get(1).map(String::as_str),
        Some("Manifests left out, in folders whose names no command may carry: 4.")
    );

    let over = MAX_MANIFESTS.saturating_add(2);
    let many: Vec<String> = (0..over)
        .map(|index| format!("m{index:02}/go.mod"))
        .collect();
    let files: Vec<(&str, &str)> = many.iter().map(|name| (name.as_str(), "")).collect();
    let root = folder("init-many", &files)?;
    let names: Vec<&str> = many.iter().map(String::as_str).collect();
    let (proposal, notes) = read_all(&root, &names)?;
    assert_eq!(
        proposal.matches("go build ./...").count(),
        MAX_MANIFESTS,
        "{proposal}"
    );
    assert_eq!(notes, ["Manifests left out, past the first 32: 2."]);
    Ok(())
}

/// The refusal for the folder `root` listing `names`, as the person reads it.
#[cfg(unix)]
fn refusal(root: &Path, names: &[&str]) -> Result<String, Fault> {
    let listed: Vec<PathBuf> = names.iter().map(PathBuf::from).collect();
    match scaffold(root, root, &listed, &listed) {
        Err(refused) => Ok(refused.to_string()),
        Ok(read) => Err(Fault::Sim(SimError::Missing(if read.proposal.is_some() {
            "a refusal, not a proposal"
        } else {
            "a refusal, not an unchanged file"
        }))),
    }
}

/// An `AGENTS.md` or a manifest past the read bound, a directory in the file's place and bytes
/// that are not text each refuse by name; the bound itself reads.
#[cfg(unix)]
#[test]
fn sim_init_a_read_is_bounded_and_its_refusal_names_the_file() -> Result<(), Fault> {
    let bound = usize::try_from(MAX_READ_BYTES)?;
    let at = "a".repeat(bound);
    let root = folder("init-bound", &[("AGENTS.md", &at)])?;
    let (proposal, _) = read_all(&root, &[])?;
    assert!(proposal.contains("## Languages\n\n- none found\n"));

    std::fs::write(root.join("AGENTS.md"), "a".repeat(bound.saturating_add(1)))?;
    assert_eq!(
        refusal(&root, &[])?,
        "AGENTS.md is 262145 bytes; /init reads at most 262144."
    );

    let root = folder("init-manifest-bound", &[("go.mod", &at)])?;
    let (proposal, _) = read_all(&root, &["go.mod"])?;
    assert!(proposal.contains("go test ./..."), "{proposal}");

    std::fs::write(root.join("go.mod"), "a".repeat(bound.saturating_add(1)))?;
    assert_eq!(
        refusal(&root, &["go.mod"])?,
        "go.mod is 262145 bytes; /init reads at most 262144."
    );

    let root = folder("init-shape", &[("AGENTS.md/inside", "x")])?;
    assert_eq!(
        refusal(&root, &[])?,
        "AGENTS.md is not a regular file; /init reads only files."
    );

    let root = folder("init-bytes", &[])?;
    std::fs::write(root.join("AGENTS.md"), [0xff_u8, 0xfe])?;
    assert_eq!(
        refusal(&root, &[])?,
        "AGENTS.md is not UTF-8 text; /init does not rewrite it."
    );
    Ok(())
}
