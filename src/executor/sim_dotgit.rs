//! Names that open `.git` without being spelled `.git` (larry#1071, ADR 0271).
//!
//! The oracle is git itself: `git fsck` calls `is_hfs_dotgit` and `is_ntfs_dotgit` on every
//! name of a tree whatever the platform and the config, and says `hasDotgit`. The guards are
//! then driven with names of each family and with their nearest harmless neighbours, on real
//! folders. Source: CVE-2014-9390, CVE-2019-1352, CVE-2019-1353, CWE-22, CWE-178.

use std::collections::BTreeMap;
#[cfg(unix)]
use std::ffi::OsStr;
#[cfg(unix)]
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use lgwks_std::json::json;
use lgwks_std::seeded::Seeded;

use super::reaches_git;
use crate::executor::Ledger;
use crate::executor::author::{Brief, is_writable_path};
use crate::executor::edit::{Edit, EditError, apply_edit, digest_of, read_file};
use crate::executor::patch::{Patch, Undo, apply_patch};
use crate::executor::search::{Glob, Grep, glob, grep};
use crate::executor::search_walk::{Unwalkable, walk};
use crate::executor::sim_tree::{Scratch, files_beneath, path_env, scratch, tree_digest};
use crate::executor::task::TaskError;
use crate::executor::workspace::{ApplyFault, Diff, Workspace};
use crate::faults::Fault;
use crate::faults::tests::collected;
use crate::sim_error::SimError;

/// What every simulation here returns.
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Seeds each guard's simulation runs.
const SEEDS: u64 = 12;

/// Families [`disguise`] draws from: HFS+ ignored code points, the 8.3 name, trailing spaces
/// and dots, a stream suffix, and a backslash.
pub(crate) const FAMILIES: u64 = 5;

/// The code points HFS+ ignores.
const IGNORED: [char; 16] = [
    '\u{200c}', '\u{200d}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}',
    '\u{202e}', '\u{206a}', '\u{206b}', '\u{206c}', '\u{206d}', '\u{206e}', '\u{206f}', '\u{feff}',
];

/// Names one step away from one that opens `.git`, each an ordinary file to git.
pub(crate) const HARMLESS: [&str; 19] = [
    ".gitignore",
    ".gitattributes",
    ".github",
    ".gitkeep",
    ".git-x",
    ".git~1",
    ".git x",
    "x.git",
    "git",
    " .git",
    "..git",
    "git~10",
    "git~2",
    "git~2x",
    "git~1x",
    ".g\u{200b}it",
    "git\u{200c}~1",
    "a:.git",
    "a\\.github",
];

/// One entry of `table`.
fn pick<T: Copy>(rng: &mut Seeded, table: &[T]) -> Result<T, SimError> {
    let at = rng.index(table.len())?;
    table
        .get(at)
        .copied()
        .ok_or(SimError::Missing("table entry"))
}

/// `name` with each letter in a drawn case.
fn cased(rng: &mut Seeded, name: &str) -> Result<String, SimError> {
    let mut out = String::new();
    for letter in name.chars() {
        out.push(if rng.below(2)? == 0 {
            letter.to_ascii_uppercase()
        } else {
            letter
        });
    }
    Ok(out)
}

/// Between `least` and four spaces and dots.
fn trailing(rng: &mut Seeded, least: u64) -> Result<String, SimError> {
    let mut out = String::new();
    for _ in 0..rng
        .below(5_u64.saturating_sub(least))?
        .saturating_add(least)
    {
        out.push(pick(rng, &[' ', '.'])?);
    }
    Ok(out)
}

/// A name of `family` that opens `.git` on some file system and is not spelled `.git`.
pub(crate) fn disguise(rng: &mut Seeded, family: u64) -> Result<String, SimError> {
    let git = cased(rng, ".git")?;
    let short = cased(rng, "git~1")?;
    Ok(match family {
        0 => {
            let sure = rng.index(5)?;
            let mut name = String::new();
            for (at, letter) in git.chars().map(Some).chain([None]).enumerate() {
                let marks = rng.below(2)?.saturating_add(u64::from(at == sure));
                for _ in 0..marks {
                    name.push(pick(rng, &IGNORED)?);
                }
                name.extend(letter);
            }
            name
        }
        1 => format!("{short}{}", trailing(rng, 0)?),
        2 => format!("{git}{}", trailing(rng, 1)?),
        3 => format!(
            "{}{}:{}",
            pick(rng, &[git.as_str(), short.as_str()])?,
            trailing(rng, 0)?,
            pick(rng, &["", ":$INDEX_ALLOCATION", "x"])?
        ),
        _ => {
            let inner = rng.below(4)?;
            let name = disguise(rng, inner)?;
            format!(
                "{}{}{}",
                pick(rng, &["", "a\\", "a\\b\\"])?,
                pick(rng, &[git.as_str(), name.as_str()])?,
                pick(rng, &["\\", "\\hooks"])?
            )
        }
    })
}

/// The path of a file beneath the folder `name`, at the root or one folder down.
fn beneath(rng: &mut Seeded, name: &str) -> Result<String, SimError> {
    Ok(format!("{}{name}/hooks", pick(rng, &["", "sub/"])?))
}

/// Writes `text` at `path` beneath `root`, with its folders.
fn put(root: &Path, path: &str, text: &str) -> Result<(), SimError> {
    let at = root.join(path);
    if let Some(parent) = at.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(at, text)?;
    Ok(())
}

/// `git` with `arguments` in `dir`, reading no config but the folder's.
fn git(dir: &Path, arguments: &[&str]) -> Result<Command, SimError> {
    let mut command = Command::new("git");
    command
        .args(arguments)
        .current_dir(dir)
        .env_clear()
        .env("PATH", path_env()?)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1");
    Ok(command)
}

/// Runs [`git`] and refuses its failure.
fn done(dir: &Path, arguments: &[&str]) -> TestResult {
    let status = git(dir, arguments)?.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("git {arguments:?}: {status}").into())
    }
}

/// Whether git says each of `names` opens `.git`: each is the one entry of a tree of its own,
/// and `git fsck` names the trees that hold such an entry.
#[cfg(unix)]
fn judged_by_git(names: &[Vec<u8>]) -> Result<Vec<bool>, Box<dyn std::error::Error>> {
    let root = scratch("dotgit-oracle")?;
    done(&root, &["init", "--quiet"])?;
    std::fs::write(root.join("one"), "x")?;
    let blob = git(&root, &["hash-object", "-w", "one"])?.output()?;
    let blob = String::from_utf8(blob.stdout)?.trim().to_owned();
    let mut trees = Vec::new();
    for name in names {
        trees.extend_from_slice(format!("100644 blob {blob}\t").as_bytes());
        trees.extend_from_slice(name);
        trees.extend_from_slice(b"\0\0");
    }
    let mut child = git(&root, &["mktree", "-z", "--batch"])?
        .stdin(Stdio::piped())
        .stdout(std::fs::File::create(root.join("ids"))?)
        .spawn()?;
    child
        .stdin
        .take()
        .ok_or("mktree reads a pipe")?
        .write_all(&trees)?;
    assert!(child.wait()?.success(), "git made every tree");
    let ids = std::fs::read_to_string(root.join("ids"))?;
    let ids: Vec<&str> = ids.lines().collect();
    assert_eq!(ids.len(), names.len(), "one tree a name");
    let said = git(&root, &["fsck", "--no-dangling"])?.output()?;
    let said = String::from_utf8(said.stderr)?;
    let refused: std::collections::BTreeSet<&str> = said
        .lines()
        .filter(|line| line.contains("hasDotgit"))
        .filter_map(|line| line.split("in tree ").nth(1)?.split(':').next())
        .collect();
    Ok(ids.iter().map(|id| refused.contains(id)).collect())
}

/// Holds [`reaches_git`] to git over `names`: the same answer for a name with no backslash, and
/// for one with, the answer git gives any of its parts. Answers how many open `.git`.
#[cfg(unix)]
fn held_to_git(names: &[Vec<u8>]) -> Result<usize, Box<dyn std::error::Error>> {
    use std::os::unix::ffi::OsStrExt as _;
    let parts = |name: &[u8]| -> Vec<Vec<u8>> {
        name.split(|&byte| byte == b'\\')
            .filter(|part| !part.is_empty())
            .map(<[u8]>::to_vec)
            .collect()
    };
    let asked: Vec<Vec<u8>> = names
        .iter()
        .flat_map(|name| parts(name).into_iter().chain([name.clone()]))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let verdicts = judged_by_git(&asked)?;
    let git: BTreeMap<Vec<u8>, bool> = asked.into_iter().zip(verdicts).collect();
    let says = |name: &[u8]| git.get(name).copied().unwrap_or_default();
    let mut open = 0_usize;
    for name in names {
        let ours = reaches_git(OsStr::from_bytes(name));
        let shown = name.escape_ascii();
        assert!(ours || !says(name), "{shown}: git refuses it");
        assert_eq!(
            ours,
            parts(name).iter().any(|part| says(part)),
            "{shown}: any part git refuses, and nothing else"
        );
        open = open.saturating_add(usize::from(ours));
    }
    Ok(open)
}

/// Names strung from the pieces the rules are made of, whole and broken, are judged as git
/// judges them, bytes that are no UTF-8 included.
#[cfg(unix)]
#[test]
fn sim_a_name_is_judged_as_git_judges_it() -> TestResult {
    const PIECES: [&[u8]; 24] = [
        b".git",
        b".GiT",
        b"git~1",
        b"GIT~1",
        b".",
        b"g",
        b"i",
        b"t",
        b"T",
        b"~",
        b"1",
        b"2",
        b" ",
        b":",
        b"\\",
        b"x",
        b"\xe2\x80\x8c",
        b"\xe2\x81\xaf",
        b"\xef\xbb\xbf",
        b"\xe2\x80\x8b",
        b"\xef\xbf\xbf",
        b"\xff",
        b"\xe2\x80",
        b"\xc0\xae",
    ];
    let mut rng = Seeded::from_seed(0x1071);
    let mut names = Vec::new();
    for at in 0..2000_usize {
        // Half start as one that opens it, so both answers are common.
        let mut name = Vec::new();
        if at.is_multiple_of(2) {
            name.extend_from_slice(pick(&mut rng, &[".git", "git~1"])?.as_bytes());
        }
        for _ in 0..rng.below(4)?.saturating_add(1) {
            name.extend_from_slice(pick(&mut rng, &PIECES)?);
        }
        names.push(name);
    }
    for family in 0..FAMILIES {
        for _ in 0..100 {
            let name = disguise(&mut rng, family)?;
            assert!(reaches_git(&name), "{name:?} opens .git");
            names.push(name.into_bytes());
        }
    }
    let count = names.len();
    let open = held_to_git(&names)?;
    assert!(
        open > 700 && open.saturating_add(700) < count,
        "both answers are common: {open} of {count}"
    );
    Ok(())
}

/// Every byte in each place of `.git` and `git~1` and after them, and every code point near an
/// ignored one within `.git`: git's answer each time, so the tables are git's and no wider.
#[cfg(unix)]
#[test]
fn sim_every_byte_and_code_point_is_judged_as_git_judges_it() -> TestResult {
    let mut names = Vec::new();
    for base in [&b".git"[..], b"git~1"] {
        for at in 0..=base.len() {
            for byte in (1..=u8::MAX).filter(|&byte| byte != b'/') {
                let (head, tail) = base.split_at(at);
                names.push([head, &[byte], tail].concat());
                names.push([head, &[byte], tail.get(1..).unwrap_or_default()].concat());
            }
        }
    }
    for point in [0x2000..0x2080, 0xFE00..0xFF10, 0xFFE0..0x1_0010] {
        for point in point.filter_map(char::from_u32) {
            for at in 0..=4 {
                let (head, tail) = ".git".split_at(at);
                names.push(format!("{head}{point}{tail}").into_bytes());
            }
        }
    }
    let ignored = IGNORED.len().saturating_mul(5);
    assert!(held_to_git(&names)? > ignored, "each ignored one at least");
    Ok(())
}

/// The names a person would look up, on both sides of the line.
#[test]
fn a_known_name_is_answered_as_git_answers_it() {
    for name in [
        ".git",
        ".GIT",
        ".g\u{200c}it",
        "\u{feff}.Git",
        ".git\u{206f}",
        "git~1",
        "GIT~1",
        "git~1 .",
        ".git ",
        ".git. .",
        ".git::$INDEX_ALLOCATION",
        "git~1:x",
        ".git\\hooks",
        "a\\.git",
        // Stricter than git, which asks the HFS+ rule at a slash alone.
        "a\\.g\u{200c}it",
    ] {
        assert!(reaches_git(name), "{name:?} opens .git");
    }
    for name in HARMLESS.iter().copied().chain([".gitmodules", ""]) {
        assert!(!reaches_git(name), "{name:?} is an ordinary name");
    }
}

/// A brief, a read, an edit and a patch refuse every family of name, add or move, with the tree
/// as it was, and still take the harmless ones.
#[test]
fn sim_a_write_through_a_disguised_name_is_refused() -> TestResult {
    let (root, state) = (scratch("dotgit-write")?, scratch("dotgit-write-state")?);
    let ledger = Ledger::open(&state)?;
    let log = Undo {
        ledger: &ledger,
        task_id: "dotgit",
    };
    let sent = |sections: String, seen: bool| Patch {
        text: format!("*** Begin Patch\n{sections}*** End Patch\n"),
        expect_digests: seen
            .then(|| (String::from("a.txt"), digest_of("alpha\n")))
            .into_iter()
            .collect(),
    };
    let brief = |path: &str| {
        let document = json!({"goal": "g", "files": [path]});
        document.as_object().map(Brief::parse)
    };
    put(&root, "a.txt", "alpha\n")?;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        for family in 0..FAMILIES {
            let name = disguise(&mut rng, family)?;
            let path = beneath(&mut rng, &name)?;
            // There to be read and edited, so only the name refuses it.
            put(&root, &path, "alpha\n")?;
            let before = tree_digest(&root, false)?;
            assert!(!is_writable_path(&path), "{path:?}");
            assert!(
                matches!(brief(&path), Some(Err(TaskError::BadFile { index: 0 }))),
                "{path:?}: a brief"
            );
            let edit = Edit {
                path: path.clone(),
                old: String::from("alpha"),
                new: String::from("beta"),
                expect_digest: digest_of("alpha\n"),
            };
            let fresh = format!("{path}-new");
            for (what, refused) in [
                ("read", read_file(&root, &path).err()),
                ("edit", apply_edit(&root, &edit).err()),
                (
                    "add",
                    apply_patch(
                        &root,
                        &sent(format!("*** Add File: {fresh}\n+x\n"), false),
                        &log,
                    )
                    .err(),
                ),
                (
                    "move",
                    apply_patch(
                        &root,
                        &sent(
                            format!("*** Update File: a.txt\n*** Move to: {fresh}\n"),
                            true,
                        ),
                        &log,
                    )
                    .err(),
                ),
            ] {
                assert!(
                    matches!(refused, Some(EditError::PathOutside { .. })),
                    "{path:?}: {what}: {refused:?}"
                );
            }
            assert_eq!(tree_digest(&root, false)?, before, "{path:?}: untouched");
        }
    }
    for name in HARMLESS {
        assert!(matches!(brief(name), Some(Ok(Some(_)))), "{name:?}");
        apply_patch(
            &root,
            &sent(format!("*** Add File: kept/{name}\n+x\n"), false),
            &log,
        )?;
        assert_eq!(read_file(&root, &format!("kept/{name}"))?.text, "x\n");
    }
    Ok(())
}

/// A folder holding one disguised folder and one disguised file, with every harmless name
/// beside them; answers the disguised entries and the harmless files, each sorted.
fn mixed(root: &Path, seed: u64) -> Result<(Vec<String>, Vec<String>), SimError> {
    let mut rng = Seeded::from_seed(seed);
    let family = seed.checked_rem(FAMILIES).unwrap_or_default();
    let folder = disguise(&mut rng, family)?;
    let file = format!("sub/{}", disguise(&mut rng, family)?);
    put(root, &format!("{folder}/hooks/needle"), "alpha hidden\n")?;
    put(root, &format!("{folder}/needle"), "alpha hidden\n")?;
    put(root, &file, "alpha hidden\n")?;
    let mut kept = vec![String::from("a.txt")];
    put(root, "a.txt", "# alpha\n")?;
    for name in HARMLESS {
        let path = if name == ".github" {
            String::from(".github/workflows")
        } else {
            name.to_owned()
        };
        put(root, &path, "# alpha\n")?;
        kept.push(path);
    }
    let mut hidden = vec![folder, file];
    hidden.sort();
    kept.sort();
    Ok((hidden, kept))
}

/// A search enters no disguised folder, reads no disguised file, says how many it passed over,
/// refuses to start in one, and finds every harmless name.
#[test]
fn sim_a_search_enters_no_disguised_name_and_counts_it() -> TestResult {
    for seed in 0..SEEDS {
        let root = scratch("dotgit-search")?;
        let (hidden, kept) = mixed(&root, seed)?;
        let walked = walk(&root, "", &|| false).map_err(|why| format!("{why:?}"))?;
        assert_eq!(walked.files, kept, "seed {seed}");
        assert_eq!(walked.disguised, 2, "seed {seed}");
        let globbed = Glob {
            pattern: String::from("**"),
            path: String::new(),
        };
        let asked = Grep {
            pattern: String::from("alpha"),
            path: String::new(),
            include: None,
            ignore_case: false,
        };
        let keep = |text: &str| text.to_owned();
        for text in [
            glob(&root, &globbed, &|| false)
                .map_err(|why| why.to_string())?
                .text,
            grep(&root, &asked, &keep, &|| false)
                .map_err(|why| why.to_string())?
                .text,
        ] {
            assert!(!text.contains("needle"), "seed {seed}: {text}");
            assert!(!text.contains("hidden"), "seed {seed}: {text}");
            assert!(
                text.contains("skipped: 2 entries whose names can open .git"),
                "seed {seed}: {text}"
            );
        }
        for start in hidden {
            assert!(
                matches!(
                    walk(&root, &start, &|| false),
                    Err(Unwalkable::Outside(ref at)) if *at == start
                ),
                "seed {seed}: {start:?}"
            );
        }
    }
    Ok(())
}

/// A folder, a repository or not, still opens with a disguised name in it: the copy holds every
/// harmless file and none of that name, the host is told which was left out, and the listing
/// `/init` reads leaves it out too.
#[test]
fn sim_a_copy_leaves_a_disguised_name_out_and_says_so() -> TestResult {
    for seed in 0..SEEDS {
        for repository in [false, true] {
            let (root, state) = (scratch("dotgit-copy")?, scratch("dotgit-copy-state")?);
            let (hidden, kept) = mixed(&root, seed)?;
            if repository {
                done(&root, &["init", "--quiet"])?;
            }
            let tag = format!("seed {seed}, repository {repository}");
            let (mut workspace, copied) = Workspace::snapshot(&state, &root, "copy", &path_env()?)?;
            let mut held = files_beneath(workspace.path())?;
            held.sort();
            assert_eq!(held, kept, "{tag}");
            assert_eq!(copied.files, kept.len(), "{tag}");
            let seen = workspace.seen(&root)?;
            assert_eq!(seen.len(), kept.len(), "{tag}: {seen:?}");
            let (channel, told) = collected(Some(&state));
            workspace.report_to(&channel);
            let told = told.faults()?;
            assert!(
                matches!(
                    told.as_slice(),
                    [Fault::Withheld { entry, entries: 2 }]
                        if hidden.iter().any(|name| Path::new(name) == entry)
                ),
                "{tag}: {told:?} of {hidden:?}"
            );
        }
    }
    Ok(())
}

/// A folder with only harmless names is copied whole and nothing is said.
#[test]
fn a_copy_with_nothing_left_out_says_nothing() -> TestResult {
    let (root, state) = (scratch("dotgit-quiet")?, scratch("dotgit-quiet-state")?);
    for name in HARMLESS {
        put(&root, name, "# alpha\n")?;
    }
    let (mut workspace, copied) = Workspace::snapshot(&state, &root, "quiet", &path_env()?)?;
    assert_eq!(copied.files, HARMLESS.len());
    let (channel, told) = collected(Some(&state));
    workspace.report_to(&channel);
    assert_eq!(told.faults()?, []);
    Ok(())
}

/// The diff that adds `path`, sealed as a session's is.
fn adding(path: &str) -> Result<Diff, SimError> {
    let quoted = path.replace('\\', "\\\\");
    let text = format!(
        "diff --git \"a/{quoted}\" \"b/{quoted}\"\nnew file mode 100644\n--- /dev/null\n+++ \"b/{quoted}\"\n@@ -0,0 +1 @@\n+x\n"
    );
    Ok(Diff {
        truncated: false,
        bytes: u64::try_from(text.len())?,
        digest: digest_of(&text),
        text,
    })
}

/// A change that names a disguised path, as a command in the copy can make one, never reaches
/// the person's folder: git refuses it on every platform, whatever the folder's config says.
#[test]
fn sim_a_change_to_a_disguised_name_is_never_applied() -> TestResult {
    let (root, state): (Scratch, Scratch) =
        (scratch("dotgit-apply")?, scratch("dotgit-apply-state")?);
    done(&root, &["init", "--quiet"])?;
    for setting in ["core.protectHFS", "core.protectNTFS"] {
        done(&root, &["config", setting, "false"])?;
    }
    let (workspace, _) = Workspace::snapshot(&state, &root, "apply", &path_env()?)?;
    let before = tree_digest(&root, false)?;
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        // Git asks its HFS+ rule at a slash alone, so a backslash is left to the names it knows.
        for family in 0..FAMILIES.saturating_sub(1) {
            let name = disguise(&mut rng, family)?;
            let path = beneath(&mut rng, &name)?;
            for path in [path, format!("a\\{}\\x", cased(&mut rng, ".git")?)] {
                match workspace.apply(&root, &adding(&path)?) {
                    Err(ApplyFault::Git { detail }) => {
                        assert!(detail.contains("invalid path"), "{path:?}: {detail}");
                    }
                    other => return Err(format!("{path:?}: {other:?}").into()),
                }
                assert_eq!(tree_digest(&root, false)?, before, "{path:?}");
            }
        }
    }
    for name in HARMLESS {
        workspace
            .apply(&root, &adding(&format!("kept/{name}"))?)
            .map_err(|why| format!("{name:?}: {why}"))?;
        assert_eq!(
            std::fs::read_to_string(root.join("kept").join(name))?,
            "x\n"
        );
    }
    Ok(())
}
