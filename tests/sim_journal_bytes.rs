//! A journal file killed, rotted and planted against at every byte (larry#75, larry#487, larry#792).
//!
//! Source: the write-ahead-log recovery rule (replay the log, take back a torn tail at the first
//! invalid frame, refuse committed bytes that break the chain), `flock(2)` (a lock belongs to the
//! file and not to the name that reached it), CWE-59 (a link planted beside the file is never
//! followed to a victim) and CWE-400 (a name that cannot be read is refused and never waited on).
//! Requirement proved: whatever byte a kill stops the file at, the next open holds a prefix of
//! what was acknowledged and the restored runtime reaches an effect's owner at most once; a bit
//! that rots in committed bytes never yields a different history, and never silently shortens one
//! that was acknowledged; a planted `.next` reaches no victim; one file has one writer under
//! every name; a FIFO or a directory at the file's name is refused and never waited on.

use crate::sim_kit;
use crate::support;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;

use lgwks_larry::contracts::authority::Scope;
use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::contracts::event::EventKind;
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::{Journal, JournalEntry};
use lgwks_larry::runtime::owner::fixture::ScriptedOwner;
use lgwks_larry::runtime::restore;
use lgwks_runtime::kernel::journal::JournalError;
use lgwks_std::seeded::Seeded;

use sim_kit::{JOURNAL_KEY, Offer, Sim, fresh_journal, read_work, work};
use support::temp_dir::TempDir;
use support::{TestRuntime, clock, command_id, operation, run, settings, succeeded};

/// The runs the written file holds, one command and one tick each.
const RUNS: u8 = 3;

/// An owner that answers each of the runs' operations with success, once.
fn owner() -> ScriptedOwner {
    ScriptedOwner::scripted((1..=RUNS).map(|n| succeeded(operation(n))))
}

/// The `FileRead` runtime over the durable file at `path` and the owner `over`.
fn durable(over: ScriptedOwner, path: &Path) -> Sim<TestRuntime> {
    let settings = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
    let journal = Journal::open(path, settings.journal_capacity, &JOURNAL_KEY)?;
    Ok(restore(settings, over, clock()?, journal)?)
}

/// A file at `path` holding [`RUNS`] runs that each asked an owner for one effect that may not
/// be repeated, then closed by a drop with no more ceremony than a kill gives.
fn written(path: &Path) -> Sim<()> {
    let mut runtime = durable(owner(), path)?;
    for n in 1..=RUNS {
        runtime.offer(n, &read_work(n, 1, ReconciliationStrategy::RequiresHuman))?;
        runtime.tick()?;
    }
    Ok(())
}

/// A scratch directory whose one journal name is rewritten for each trial and emptied between.
struct Probe {
    /// The directory, removed with the probe.
    dir: TempDir,
}

impl Probe {
    /// An empty probe.
    fn new() -> Sim<Self> {
        Ok(Self {
            dir: TempDir::new()?,
        })
    }

    /// The one name each trial's file takes.
    fn path(&self) -> PathBuf {
        self.dir.join("probe.journal")
    }

    /// Everything a trial left beside its file removed.
    fn clear(&self) -> Sim<()> {
        for entry in fs::read_dir(self.dir.path())? {
            let path = entry?.path();
            if fs::remove_file(&path).is_err() {
                fs::remove_dir_all(&path)?;
            }
        }
        Ok(())
    }

    /// The file made of `bytes` and opened under the host's key.
    fn open(&self, bytes: &[u8]) -> Sim<Result<Journal, RuntimeError>> {
        self.clear()?;
        fs::write(self.path(), bytes)?;
        Ok(Journal::open(&self.path(), 4096, &JOURNAL_KEY))
    }
}

/// The whole file of [`written`] and the history it holds.
fn original() -> Sim<(TempDir, Vec<u8>, Vec<JournalEntry>)> {
    let (guard, path) = fresh_journal("bytes", 0)?;
    written(&path)?;
    let whole = fs::read(&path)?;
    let history = Journal::open(&path, 4096, &JOURNAL_KEY)?.entries().to_vec();
    Ok((guard, whole, history))
}

/// How many entries the file cut to each length holds, for every length from none to whole.
/// Every cut must open, and open as a prefix of `history` whose repair kept only bytes the file
/// had.
fn scan(whole: &[u8], history: &[JournalEntry], probe: &Probe) -> Sim<Vec<usize>> {
    let mut held = Vec::with_capacity(whole.len().saturating_add(1));
    for cut in 0..=whole.len() {
        let bytes = whole.get(..cut).ok_or("a cut inside the file")?;
        let journal = probe.open(bytes)?.map_err(|refusal| {
            format!("a kill at byte {cut} left a file that is refused: {refusal:?}")
        })?;
        let count = journal.len();
        assert_eq!(
            Some(journal.entries()),
            history.get(..count),
            "cut {cut}: the entries are a prefix of what was acknowledged"
        );
        drop(journal);
        let after = fs::read(probe.path())?;
        assert!(
            whole.starts_with(&after) && after.len() <= cut,
            "cut {cut}: the repair only takes bytes away and leaves the committed ones as written"
        );
        assert!(
            held.last().is_none_or(|&before| before <= count),
            "cut {cut}: a longer file never holds fewer entries"
        );
        held.push(count);
    }
    Ok(held)
}

/// The file made of `bytes` restored under a fresh owner and ticked, after its fence has reached
/// the authority source or before: the operations the owner was reached for, and how many entries
/// the file held when it opened. `contact` is how many ticks ran before the fence reached the
/// source; `None` never reaches it.
fn restarted(
    probe: &Probe,
    bytes: &[u8],
    contact: Option<usize>,
) -> Sim<(Vec<lgwks_larry::contracts::ids::OperationId>, usize)> {
    let journal = probe
        .open(bytes)?
        .map_err(|refusal| format!("{} bytes: {refusal:?}", bytes.len()))?;
    let count = journal.len();
    let settings = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
    let source = settings.security_epoch;
    let mut runtime: TestRuntime = restore(settings, owner(), clock()?, journal)?;
    if let Some(early) = contact {
        for _ in 0..early {
            runtime.tick()?;
        }
        runtime.fence_mut().authenticate(source)?;
    }
    runtime.tick()?;
    Ok((runtime.owner().dispatched().to_vec(), count))
}

/// Whether `entry` is the command numbered `n`.
fn is_command(entry: &JournalEntry, n: u8) -> bool {
    match *entry {
        JournalEntry::Command(ref command) => command.id() == command_id(n),
        JournalEntry::Event(_) | _ => false,
    }
}

/// Whether `entry` records the intent of run `n`'s effect.
fn is_intent(entry: &JournalEntry, n: u8) -> bool {
    match *entry {
        JournalEntry::Event(ref event) => {
            event.kind() == EventKind::EffectIntentRecorded && event.run() == run(n)
        }
        JournalEntry::Command(_) | _ => false,
    }
}

/// One entry in a line, for a failure to name what the file held.
fn describe(entry: &JournalEntry) -> String {
    match *entry {
        JournalEntry::Command(ref command) => format!("command {:?}", command.id()),
        JournalEntry::Event(ref event) => format!("{:?} of {:?}", event.kind(), event.run()),
        _ => String::from("another entry"),
    }
}

/// The shortest cut that holds `count` entries.
fn boundary(held: &[usize], count: usize) -> Option<usize> {
    held.iter().position(|&seen| seen >= count)
}

/// Story: a laptop's power is cut at every byte of a journal that three runs wrote, and each time
/// the host starts again and finishes its work. The file opens as a prefix of what was
/// acknowledged, its repair never rewrites a committed byte, and the owner is reached at most
/// once for an effect whose intent the file already holds: the restarted host asks, it does not
/// repeat.
#[test]
fn sim_a_kill_at_any_byte_restarts_with_a_prefix_and_never_repeats_an_effect() -> Sim<()> {
    let (_guard, whole, history) = original()?;
    let probe = Probe::new()?;
    let held = scan(&whole, &history, &probe)?;
    assert_eq!(held.first(), Some(&0), "an empty file holds nothing");
    assert_eq!(
        held.last(),
        Some(&history.len()),
        "the whole file holds every entry"
    );
    assert!(
        history.len() >= usize::from(RUNS),
        "the runs wrote their facts"
    );

    // Every boundary of an entry, the byte before it, and seeded cuts inside frames.
    let mut cuts = Vec::new();
    for count in 1..=history.len() {
        let at = boundary(&held, count).ok_or("every entry has a boundary")?;
        cuts.push(at);
        cuts.push(at.saturating_sub(1));
    }
    let mut rng = Seeded::from_seed(0x0075_b17e);
    for _ in 0..12 {
        cuts.push(rng.index(whole.len().saturating_add(1))?);
    }
    cuts.sort_unstable();
    cuts.dedup();
    for cut in cuts {
        let bytes = whole.get(..cut).ok_or("a cut inside the file")?;
        let (early, _) = restarted(&probe, bytes, None)?;
        assert_eq!(
            early,
            &[],
            "cut {cut}: a restarted host reaches no owner before it has reached its authority source"
        );
        // A tick loop that starts before the first contact strands nothing (larry#1050).
        let (late, _) = restarted(&probe, bytes, Some(2))?;
        let (reached, count) = restarted(&probe, bytes, Some(0))?;
        assert_eq!(
            late, reached,
            "cut {cut}: ticks before the contact changed what is sent"
        );
        let prefix = history.get(..count).ok_or("a prefix of the history")?;
        for n in 1..=RUNS {
            let asked = prefix.iter().any(|entry| is_command(entry, n));
            let intent = prefix.iter().any(|entry| is_intent(entry, n));
            let times = reached
                .iter()
                .filter(|&&reach| reach == operation(n))
                .count();
            let said = format!(
                "cut {cut}, run {n}: the file held {:?}",
                prefix.iter().map(describe).collect::<Vec<_>>()
            );
            // Never again once the intent is recorded, and exactly once before it, wherever
            // between the command and the intent the kill landed (E28, larry#1050).
            assert_eq!(
                times,
                usize::from(asked && !intent),
                "{said}: the effect is sent exactly once"
            );
        }
        let after = Journal::open(&probe.path(), 4096, &JOURNAL_KEY)
            .map_err(|refusal| format!("cut {cut}: the restarted file is refused: {refusal:?}"))?;
        assert_eq!(
            after.entries().get(..count),
            Some(prefix),
            "cut {cut}: the restart appended after what was acknowledged and changed none of it"
        );
    }
    Ok(())
}

/// Story: the power is cut between a command's acceptance and its intent, and cut again while the
/// restarted host is finishing that very command. Whatever entry the second cut stops at, the
/// third start sends the effect exactly once unless its intent is already recorded, and the
/// command is accepted once.
#[test]
fn sim_a_second_kill_while_a_cut_command_resumes_still_sends_it_once() -> Sim<()> {
    let (_guard, whole, history) = original()?;
    let probe = Probe::new()?;
    let held = scan(&whole, &history, &probe)?;
    let intent_at = history
        .iter()
        .position(|entry| is_intent(entry, 1))
        .ok_or("the first run's intent")?;
    let mut resumed = 0_usize;
    for first in 1..=intent_at {
        let cut = boundary(&held, first).ok_or("every entry has a boundary")?;
        let (sent, _) = restarted(&probe, whole.get(..cut).ok_or("a cut")?, Some(0))?;
        assert_eq!(sent, &[operation(1)], "entry {first}: the first restart");
        let again = fs::read(probe.path())?;
        let facts = Journal::open(&probe.path(), 4096, &JOURNAL_KEY)?
            .entries()
            .to_vec();
        let accepted = facts
            .iter()
            .filter(|&entry| {
                matches!(*entry, JournalEntry::Event(ref event)
                    if event.kind() == EventKind::CommandAccepted)
            })
            .count();
        assert_eq!(accepted, 1, "entry {first}: one command, one acceptance");
        let second_held = scan(&again, &facts, &probe)?;
        for second in first..=facts.len() {
            let at = boundary(&second_held, second).ok_or("every entry has a boundary")?;
            let prefix = facts.get(..second).ok_or("a prefix")?;
            let (sent, _) = restarted(&probe, again.get(..at).ok_or("a cut")?, Some(1))?;
            let due = usize::from(!prefix.iter().any(|entry| is_intent(entry, 1)));
            assert_eq!(sent.len(), due, "cut at {first} then {second}: {sent:?}");
            resumed = resumed.saturating_add(due);
        }
    }
    assert!(
        resumed > intent_at,
        "the second cut landed before the intent"
    );
    Ok(())
}

/// Story: a run that already did its one piece of work is given a second, which the run's state
/// refuses after its acceptance is recorded. Restarting the host, however often, never runs the
/// refused one.
#[test]
fn sim_a_submission_its_run_refused_is_not_run_by_a_restart() -> Sim<()> {
    let (_guard, path) = fresh_journal("refused-second", 0)?;
    {
        let mut runtime = durable(owner(), &path)?;
        runtime.offer(1, &read_work(1, 1, ReconciliationStrategy::RequiresHuman))?;
        runtime.tick()?;
        runtime.offer(2, &work(1, 1, 2, 1, ReconciliationStrategy::RequiresHuman))?;
        let tick = runtime.tick()?;
        assert_eq!(
            tick.refused().len(),
            1,
            "the run takes no second submission"
        );
    }
    for restart in 0..3 {
        let settings = settings(&[Scope::FileRead], &[Scope::FileRead], 100)?;
        let source = settings.security_epoch;
        let journal = Journal::open(&path, settings.journal_capacity, &JOURNAL_KEY)?;
        let mut runtime: TestRuntime = restore(settings, owner(), clock()?, journal)?;
        runtime.fence_mut().authenticate(source)?;
        runtime.tick()?;
        assert_eq!(runtime.owner().dispatched(), &[], "restart {restart}");
    }
    Ok(())
}

/// Story: a disk rots one bit of a committed byte, anywhere in the file, and the host starts. It
/// never opens a different history, and it never opens a shorter one while it deletes the rest
/// from the disk, unless the bit sits in the last record, which a kill could have torn as well.
#[test]
fn sim_a_rotted_bit_never_opens_another_history_or_silently_shortens_one() -> Sim<()> {
    let (_guard, whole, history) = original()?;
    let probe = Probe::new()?;
    let held = scan(&whole, &history, &probe)?;
    let last_starts = boundary(&held, history.len().saturating_sub(1)).ok_or("a last record")?;
    let mut rng = Seeded::from_seed(0x0487_0b17);
    let mut lost = Vec::new();
    let mut refused = 0_usize;
    for at in 0..whole.len() {
        let mut rotted = whole.clone();
        let bit = u8::try_from(rng.index(8)?)?;
        let byte = rotted.get_mut(at).ok_or("a byte of the file")?;
        *byte ^= 1_u8 << bit;
        match probe.open(&rotted)? {
            Err(_) => {
                refused = refused.saturating_add(1);
                assert_eq!(
                    fs::read(probe.path())?,
                    rotted,
                    "byte {at}: a refused file is left as the disk had it"
                );
            }
            Ok(journal) => {
                let count = journal.len();
                assert_eq!(
                    Some(journal.entries()),
                    history.get(..count),
                    "byte {at} bit {bit}: a rotted file opened as a history nobody acknowledged"
                );
                drop(journal);
                if count < history.len() && at < last_starts {
                    lost.push(format!(
                        "byte {at} bit {bit}: {count} of {} entries opened, file now {} of {} bytes",
                        history.len(),
                        fs::metadata(probe.path())?.len(),
                        whole.len()
                    ));
                }
            }
        }
    }
    assert!(
        lost.is_empty(),
        "an acknowledged entry was silently dropped from the disk by {} rotted bits, first: {:?}",
        lost.len(),
        lost.first()
    );
    assert!(
        refused > 0,
        "committed bytes that rot are refused somewhere"
    );
    Ok(())
}

/// Story: before the host's first run, someone who can write beside the journal plants a link
/// named like its rewrite, a dangling one, and a directory, then the host starts. No planted name
/// leads to the victim, a directory is a typed refusal, and the acknowledged history is never
/// touched.
#[test]
fn sim_a_name_planted_beside_the_journal_never_reaches_a_victim() -> Sim<()> {
    let dir = TempDir::new()?;
    let path = dir.join("run.journal");
    let next = dir.join("run.journal.next");
    let victim = dir.join("victim.txt");
    fs::write(&victim, b"precious\n")?;
    written(&path)?;
    let whole = fs::read(&path)?;
    let history = Journal::open(&path, 4096, &JOURNAL_KEY)?.entries().to_vec();

    symlink(&victim, &next)?;
    let opened = Journal::open(&path, 4096, &JOURNAL_KEY)?;
    assert_eq!(
        opened.entries(),
        history.as_slice(),
        "the history is as written"
    );
    drop(opened);
    assert_eq!(
        fs::read(&victim)?,
        b"precious\n",
        "a link to a victim leaves it whole"
    );
    assert!(
        fs::symlink_metadata(&next).is_err(),
        "the planted rewrite name is taken away, not followed"
    );

    let ghost = dir.join("ghost.txt");
    symlink(&ghost, &next)?;
    drop(Journal::open(&path, 4096, &JOURNAL_KEY)?);
    assert!(
        !ghost.exists(),
        "a dangling link is never written through to its target"
    );
    assert!(
        fs::symlink_metadata(&next).is_err(),
        "and it is taken away too"
    );

    fs::create_dir(&next)?;
    let inner = next.join("inner.txt");
    fs::write(&inner, b"not a journal\n")?;
    let refused = Journal::open(&path, 4096, &JOURNAL_KEY);
    assert!(
        matches!(
            refused,
            Err(RuntimeError::Durable(JournalError::Storage(_)))
        ),
        "a directory where the rewrite goes is a refusal of the device: {refused:?}"
    );
    assert_eq!(
        fs::read(&inner)?,
        b"not a journal\n",
        "its contents are untouched"
    );
    assert_eq!(fs::read(&path)?, whole, "and so is the acknowledged file");
    Ok(())
}

/// Story: the file is reached by three names, its own, a symbolic link a deploy tool made and a
/// hard link a backup tool made. Whichever name came first holds it, every other name is locked
/// out with the same refusal, and the holder keeps appending to the one file.
#[test]
fn sim_one_file_has_one_writer_under_every_name() -> Sim<()> {
    let dir = TempDir::new()?;
    let path = dir.join("run.journal");
    let soft = dir.join("soft.journal");
    let hard = dir.join("hard.journal");
    written(&path)?;
    symlink(&path, &soft)?;
    fs::hard_link(&path, &hard)?;
    let rounds = [
        (&path, [&soft, &hard]),
        (&soft, [&path, &hard]),
        (&hard, [&path, &soft]),
    ];
    for (round, (holder, others)) in (1_u8..).zip(rounds) {
        let mut first = durable(ScriptedOwner::new(), holder)?;
        for other in others {
            let second = Journal::open(other, 4096, &JOURNAL_KEY);
            assert!(
                matches!(
                    second,
                    Err(RuntimeError::Durable(JournalError::Locked { .. }))
                ),
                "{} is locked out while {} holds the file: {second:?}",
                other.display(),
                holder.display()
            );
        }
        let appended = RUNS.saturating_add(round);
        first.offer(
            appended,
            &read_work(appended, 1, ReconciliationStrategy::Queryable),
        )?;
        first.tick()?;
        drop(first);
        assert!(
            Journal::open(&path, 4096, &JOURNAL_KEY)?
                .entries()
                .iter()
                .any(|entry| matches!(entry, JournalEntry::Command(command)
                    if command.id() == command_id(appended))),
            "{}: the holder's append reached the file every name leads to",
            holder.display()
        );
    }
    Ok(())
}

/// Story: the state directory is reached before the first run by someone who makes the journal's
/// name a FIFO nobody writes, or a directory. The host's start is refused and returns, and no
/// reader is waited on.
#[test]
fn sim_a_fifo_or_a_directory_at_the_journal_name_is_refused_and_never_waited_on() -> Sim<()> {
    let dir = TempDir::new()?;
    let fifo = dir.join("fifo.journal");
    assert!(
        Command::new("mkfifo").arg(&fifo).status()?.success(),
        "a FIFO is made"
    );
    let directory = dir.join("dir.journal");
    fs::create_dir(&directory)?;
    for (name, path) in [("a FIFO", fifo), ("a directory", directory)] {
        let (sender, receiver) = mpsc::sync_channel(1);
        // A thread that never returns is the failure; the bound only turns it into a report.
        let waiting = std::thread::Builder::new()
            .name(String::from("journal-open"))
            .spawn(move || {
                let opened = Journal::open(&path, 4096, &JOURNAL_KEY).map(|journal| journal.len());
                sender.send(format!("{opened:?}")).is_err()
            })?;
        let answer = receiver
            .recv_timeout(Duration::from_secs(20))
            .map_err(|late| {
                format!("opening {name} as the journal waited and never returned: {late}")
            })?;
        assert!(
            waiting.join().is_ok(),
            "{name}: the opener returned and was joined"
        );
        assert!(
            answer.starts_with("Err("),
            "{name} at the journal's name is refused: {answer}"
        );
    }
    Ok(())
}
