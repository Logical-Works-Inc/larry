//! Every way a journal open ends lets the file go, while other threads start commands
//! (larry#1057): the lock is the store's now, so these hold Larry's promise through it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use lgwks_larry::contracts::effect::ReconciliationStrategy;
use lgwks_larry::runtime::error::RuntimeError;
use lgwks_larry::runtime::journal::{Journal, JournalKey};
use lgwks_std::seeded::Seeded;

use crate::sim_journal_fork::{beside_spawns, durable, is_locked};
use crate::sim_kit::{JOURNAL_KEY, Offer, Sim, fresh_journal, read_work};
use crate::support::temp_dir::TempDir;

/// A closed journal with seeded acknowledged work, and how many records it holds.
fn written(name: &str, seed: u64) -> Sim<(TempDir, PathBuf, usize)> {
    let mut draw = Seeded::from_seed(seed);
    let (guard, path) = fresh_journal(name, seed)?;
    let mut runtime = durable(&path)?;
    for run in 1..=u8::try_from(draw.below(3)?)?.saturating_add(2) {
        runtime.offer(run, &read_work(run, 1, ReconciliationStrategy::Queryable))?;
        runtime.tick()?;
    }
    let held = runtime.journal().len();
    Ok((guard, path, held))
}

/// The file the next retirement would write beside `path`.
fn next_of(path: &Path) -> PathBuf {
    let mut next = path.as_os_str().to_os_string();
    next.push(".next");
    PathBuf::from(next)
}

/// Story: a host starts with yesterday's key, then too small a table, then over a bit the disk
/// flipped, each while its hooks are forking. Each is refused for its own reason, costs the file
/// nothing, and the corrected start a microsecond later is never told "another writer".
#[test]
fn sim_a_refused_open_never_leaves_the_journal_locked_behind_it() -> Sim<()> {
    beside_spawns(|| {
        for seed in 0_u64..4 {
            let mut draw = Seeded::from_seed(seed);
            let (_guard, path, held) = written("close-refused", seed)?;
            let good = std::fs::read(&path)?;
            for round in 0..60 {
                let case = format!("seed {seed} round {round}");
                match draw.below(3)? {
                    0 => {
                        let refused = Journal::open(&path, 4096, &JournalKey::new([6; 32]));
                        assert!(
                            matches!(refused, Err(RuntimeError::JournalUnauthenticated { .. })),
                            "{case}: {refused:?}"
                        );
                    }
                    1 => {
                        let refused = Journal::open(&path, 1, &JOURNAL_KEY);
                        assert!(
                            matches!(refused, Err(RuntimeError::JournalFull { .. })),
                            "{case}: {refused:?}"
                        );
                    }
                    _ => {
                        let mut bad = good.clone();
                        let at = usize::try_from(draw.below(u64::try_from(good.len() >> 1)?)?)?;
                        if let Some(byte) = bad.get_mut(at) {
                            *byte ^= 0x40;
                        }
                        std::fs::write(&path, &bad)?;
                        let refused = Journal::open(&path, 4096, &JOURNAL_KEY);
                        assert!(
                            refused.is_err() && !is_locked(&refused),
                            "{case} byte {at}: {refused:?}"
                        );
                        assert_eq!(std::fs::read(&path)?, bad, "{case}: a refusal wrote");
                        // Repaired in place: the same file, so a lock left on it would show.
                        std::fs::write(&path, &good)?;
                    }
                }
                let opened = Journal::open(&path, 4096, &JOURNAL_KEY)
                    .map_err(|refusal| format!("{case}: the corrected open: {refusal}"))?;
                assert_eq!(opened.len(), held, "{case}");
                drop(opened);
                assert_eq!(std::fs::read(&path)?, good, "{case}: the file changed");
            }
        }
        Ok(())
    })
}

/// Story: a second agent reaches the live journal by a symlink or a hard link and, refused,
/// must not sweep away the writer's half-made rewrite. Once the writer closes, any name opens at
/// once, and that open clears the leftover.
#[test]
fn sim_every_name_of_a_held_journal_is_refused_and_opens_once_it_closes() -> Sim<()> {
    beside_spawns(|| {
        for seed in 0_u64..4 {
            let (guard, path, held) = written("close-names", seed)?;
            let soft = guard.path().join("soft.journal");
            let hard = guard.path().join("hard.journal");
            std::os::unix::fs::symlink(&path, &soft)?;
            std::fs::hard_link(&path, &hard)?;
            let names = [&path, &soft, &hard];
            let mut draw = Seeded::from_seed(seed);
            for round in 0..60 {
                let case = format!("seed {seed} round {round}");
                let owner = Journal::open(&path, 4096, &JOURNAL_KEY)
                    .map_err(|refusal| format!("{case}: the owner: {refusal}"))?;
                std::fs::write(next_of(&path), b"half a rewrite")?;
                for name in names {
                    let second = Journal::open(name, 4096, &JOURNAL_KEY);
                    assert!(is_locked(&second), "{case} {name:?}: {second:?}");
                }
                assert_eq!(
                    std::fs::read(next_of(&path))?,
                    b"half a rewrite",
                    "{case}: a refused opener touched the writer's rewrite"
                );
                drop(owner);
                let through = match draw.below(2)? {
                    0 => &path,
                    _ => &hard,
                };
                let opened = Journal::open(through, 4096, &JOURNAL_KEY)
                    .map_err(|refusal| format!("{case} {through:?}: {refusal}"))?;
                assert_eq!(opened.len(), held, "{case}");
                if through == &path {
                    assert!(!next_of(&path).try_exists()?, "{case}: the leftover stayed");
                }
            }
        }
        Ok(())
    })
}

/// Story: eight copies of an agent retry the same open in a tight loop while others fork.
/// Never two hold it, the losers hear only "locked", and the last one out leaves it open to all.
#[test]
fn sim_a_stampede_of_openers_never_has_two_holders_and_leaves_no_lock() -> Sim<()> {
    let (_guard, path, held) = written("close-stampede", 7)?;
    let holders = AtomicUsize::new(0);
    let wins = beside_spawns(|| {
        thread::scope(|scope| {
            let openers: Vec<_> = (0..8)
                .map(|opener| {
                    let (path, holders) = (&path, &holders);
                    scope.spawn(move || -> Result<usize, String> {
                        let mut wins = 0_usize;
                        for attempt in 0..200 {
                            let case = format!("opener {opener} attempt {attempt}");
                            let opened = Journal::open(path, 4096, &JOURNAL_KEY);
                            if is_locked(&opened) {
                                continue;
                            }
                            let journal = opened.map_err(|refusal| format!("{case}: {refusal}"))?;
                            let others = holders.fetch_add(1, Ordering::SeqCst);
                            let seen = journal.len();
                            holders.fetch_sub(1, Ordering::SeqCst);
                            if others != 0 || seen != held {
                                return Err(format!("{case}: {others} others, {seen} records"));
                            }
                            wins = wins.saturating_add(1);
                        }
                        Ok(wins)
                    })
                })
                .collect();
            let mut wins = 0_usize;
            for opener in openers {
                wins = wins.saturating_add(
                    opener
                        .join()
                        .map_err(|cause| format!("an opener panicked: {cause:?}"))??,
                );
            }
            Ok(wins)
        })
    })?;
    assert!(wins > 0, "somebody got in");
    assert_eq!(Journal::open(&path, 4096, &JOURNAL_KEY)?.len(), held);
    Ok(())
}
