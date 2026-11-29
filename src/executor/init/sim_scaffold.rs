//! Seeded simulations of the `/init` reading rules (larry#684): the merge into an `AGENTS.md`
//! the person wrote and the language count. Sources: `CommonMark` 4.2 and 4.5 (ATX headings,
//! code fences) and CWE-400 (an unbounded read).

use std::path::{Path, PathBuf};

use lgwks_macros::Error;
use lgwks_std::seeded::{DrawError, Seeded};

use super::{MAX_READ_BYTES, ScaffoldError, headings, languages, merged, scaffold};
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

/// Three sections as the merge is given them.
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

/// A folder holding `files`, each with its text.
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

/// The refusal for the folder `root`, as the person reads it.
fn refusal(root: &Path) -> Result<String, Fault> {
    match scaffold(root, root, &[], &[]) {
        Err(refused) => Ok(refused.to_string()),
        Ok(proposal) => Err(Fault::Sim(SimError::Missing(if proposal.is_some() {
            "a refusal, not a proposal"
        } else {
            "a refusal, not an unchanged file"
        }))),
    }
}

/// An `AGENTS.md` past the read bound, a directory in its place and bytes that are not text
/// each refuse by name; the bound itself reads.
#[test]
fn sim_init_a_read_is_bounded_and_its_refusal_names_the_file() -> Result<(), Fault> {
    let bound = usize::try_from(MAX_READ_BYTES)?;
    let at = "a".repeat(bound);
    let root = folder("init-bound", &[("AGENTS.md", &at)])?;
    let proposal = scaffold(&root, &root, &[], &[])?;
    let proposal = proposal.ok_or(SimError::Missing("a proposal"))?;
    assert!(proposal.ends_with("## Languages\n\n- none found\n"));

    std::fs::write(root.join("AGENTS.md"), "a".repeat(bound.saturating_add(1)))?;
    assert_eq!(
        refusal(&root)?,
        "AGENTS.md is 262145 bytes; /init reads at most 262144."
    );

    let root = folder("init-shape", &[("AGENTS.md/inside", "x")])?;
    assert_eq!(
        refusal(&root)?,
        "AGENTS.md is not a regular file; /init reads only files."
    );

    let root = folder("init-bytes", &[])?;
    std::fs::write(root.join("AGENTS.md"), [0xff_u8, 0xfe])?;
    assert_eq!(
        refusal(&root)?,
        "AGENTS.md is not UTF-8 text; /init does not rewrite it."
    );
    Ok(())
}
