//! The mutation lane's plan and shard steps, cut out of `mutants.yml` and run as the runner runs
//! them (`bash -e`) against stand-in `cargo` and `git`. The stand-in `cargo mutants` keeps
//! cargo-mutants 27.1.0's `--shard k/n` rules: every n-th mutant from the k-th under
//! `--sharding round-robin`, contiguous chunks under the default, a usage error for a shard that
//! is not `k/n` with k below n, and an empty list that prints nothing (larry#944).

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::process::Command;

use super::temp_dir::TempDir;

/// Failures propagate instead of panicking.
pub(crate) type Check<T = ()> = Result<T, Box<dyn std::error::Error>>;

/// The plan job's step that lists the sample.
const PLAN_STEP: &str = "      - name: List the mutants on the changed lines\n";

/// The shard job's step that runs the sample.
const SHARD_STEP: &str = "      - name: Run this shard\n";

/// How far a mutant's line is shifted from its place in the list.
const LINE_BASE: usize = 10;

/// A stand-in `cargo`: `mutants` only. Call `N` fails when `fail_at` says `N:code` (after
/// printing `partial`), prints garbage when `garbage_at` says `N`, and a run (no `--list`) exits
/// with `exit_code` or kills itself when `die` exists. A list prints the mutants the shard keeps.
const CARGO: &str = r#"#!/bin/sh
base=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
printf '%s\n' "$*" >> "$base/cargo_calls"
printf '%s\n' "$CARGO_INCREMENTAL" >> "$base/incremental"
call=$(wc -l < "$base/cargo_calls" | tr -d ' ')
sharded= shard= order=slice diff= list=
while [ $# -gt 0 ]; do
  case "$1" in
    --shard) sharded=1; shard=$2; shift ;;
    --sharding) order=$2; shift ;;
    --in-diff) diff=$2; shift ;;
    --list) list=1 ;;
  esac
  shift
done
if [ -n "$diff" ] && [ ! -f "$diff" ]; then echo "ERROR Failed to open diff file" >&2; exit 1; fi
if [ -f "$base/die" ] && [ -z "$list" ]; then kill -KILL $$; fi
if [ -f "$base/fail_at" ]; then
  want=$(cat "$base/fail_at"); at=${want%%:*}; code=${want#*:}
  if [ "$call" = "$at" ]; then
    if [ -f "$base/partial" ]; then cat "$base/partial"; fi
    echo "error: boom" >&2; exit "$code"
  fi
fi
if [ -f "$base/garbage_at" ] && [ "$call" = "$(cat "$base/garbage_at")" ]; then
  echo "error: not json"; exit 0
fi
k=0 n=1
if [ -n "$sharded" ]; then
  case "$shard" in [0-9]*/[0-9]*) ;; *) echo "error: shard must be k/n" >&2; exit 1 ;; esac
  k=${shard%/*}; n=${shard#*/}
  case "$k$n" in *[!0-9]*) echo "error: shard must be k/n" >&2; exit 1 ;; esac
  if [ "$k" -ge "$n" ]; then echo "error: shard k must be less than n" >&2; exit 1; fi
  case "$order" in round-robin|slice) ;; *) exit 9 ;; esac
fi
file="$base/names"
if [ -n "$list" ]; then file="$base/all"; fi
total=$(wc -l < "$file" | tr -d ' ')
size=$(( (total + n - 1) / n ))
if [ "$size" -lt 1 ]; then size=1; fi
pick() {
  awk -v k="$k" -v n="$n" -v order="$order" -v size="$size" '{
    if (order == "round-robin") keep = ((NR - 1) % n == k); else keep = (int((NR - 1) / size) == k)
    if (keep) print }' "$file"
}
if [ -n "$list" ]; then
  if [ "$total" -eq 0 ]; then exit 0; fi
  pick | awk 'BEGIN { printf "[" } { printf "%s%s", sep, $0; sep = "," } END { print "]" }'
  exit 0
fi
pick > "$base/ran"
if [ -f "$base/exit_code" ]; then exit "$(cat "$base/exit_code")"; fi
exit 0
"#;

/// A stand-in `git`: it logs each argument on a line and `--call--` after them, fails with the
/// code in `git_rc`, and prints `git_out`.
const GIT: &str = r#"#!/bin/sh
base=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
{ for arg in "$@"; do printf '%s\n' "$arg"; done; echo "--call--"; } >> "$base/git_calls"
if [ -f "$base/git_rc" ]; then echo "fatal: bad revision" >&2; exit "$(cat "$base/git_rc")"; fi
if [ -f "$base/git_out" ]; then cat "$base/git_out"; fi
exit 0
"#;

/// One seed, one sequence (splitmix64).
pub(crate) struct Draw(pub(crate) u64);

impl Draw {
    /// The next 64 random bits.
    fn draw64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ mixed.wrapping_shr(30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ mixed.wrapping_shr(27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ mixed.wrapping_shr(31)
    }

    /// A value below `bound`, 0 when `bound` is 0.
    pub(crate) fn below(&mut self, bound: usize) -> usize {
        let bits = self.draw64();
        let Ok(limit) = u64::try_from(bound) else {
            return 0;
        };
        let Some(rest) = bits.checked_rem(limit) else {
            return 0;
        };
        let Ok(value) = usize::try_from(rest) else {
            return 0;
        };
        value
    }
}

/// A pull request's number as GitHub gives it, of 1 to 18 digits.
pub(crate) fn pull_of(draw: &mut Draw) -> String {
    let digits = draw.below(18).saturating_add(1);
    let text: String = (0..digits).map(|_| draw.below(10).to_string()).collect();
    text
}

/// The name of mutant `index`, in the shape cargo-mutants lists it.
pub(crate) fn mutant_name(index: usize) -> String {
    let line = index.saturating_add(LINE_BASE);
    let with = if index & 1 == 0 { "true" } else { "false" };
    format!("src/m.rs:{line}:5: replace f -> bool with {with}")
}

/// The JSON cargo-mutants 27.1.0 lists for mutant `index`.
pub(crate) fn mutant_json(index: usize) -> String {
    let line = index.saturating_add(LINE_BASE);
    let with = if index & 1 == 0 { "true" } else { "false" };
    let name = mutant_name(index);
    let span = r#""start":{"line":1,"column":1},"end":{"line":99,"column":2}"#;
    format!(
        r#"{{"name":"{name}","package":"larry-demo","file":"src/m.rs","function":{{"function_name":"f","return_type":"-> bool","span":{{{span}}}}},"span":{{"start":{{"line":{line},"column":5}},"end":{{"line":{line},"column":9}}}},"replacement":"{with}","genre":"FnValue"}}"#
    )
}

/// The places of the mutants a list names, in list order.
fn indices(list: &str) -> Vec<usize> {
    list.split("\"name\":\"src/m.rs:")
        .skip(1)
        .filter_map(|rest| rest.split(':').next())
        .filter_map(|digits| digits.parse::<usize>().ok())
        .map(|line| line.saturating_sub(LINE_BASE))
        .collect()
}

/// `items`, one on each line, the last line ended too.
pub(crate) fn lines_of(items: &[String]) -> String {
    items.iter().map(|one| format!("{one}\n")).collect()
}

/// A setting the lane publishes, as its text.
fn setting(text: &str, name: &str) -> Check<String> {
    let prefix = format!("{name}: ");
    let value = text
        .lines()
        .find_map(|line| line.trim_start().strip_prefix(prefix.as_str()))
        .ok_or(format!("mutants.yml publishes no {name}"))?;
    Ok(value.trim().to_owned())
}

/// A setting the lane publishes, as a number.
pub(crate) fn number(text: &str, name: &str) -> Check<usize> {
    Ok(setting(text, name)?.parse()?)
}

/// The `run: |` block of the step opened by `header`, left-aligned, ending in a line with `last`.
fn script_of(text: &str, header: &str, last: &str) -> Check<String> {
    let (_, step) = text
        .split_once(header)
        .ok_or(format!("mutants.yml has no step {header:?}"))?;
    let (_, block) = step
        .split_once("        run: |\n")
        .ok_or("the step has no run block")?;
    let lines: Vec<&str> = block
        .lines()
        .map_while(|line| line.strip_prefix("          "))
        .collect();
    if lines.last().is_none_or(|line| !line.contains(last)) {
        return Err(format!("the run block of {header:?} does not end in {last:?}").into());
    }
    Ok(lines.join("\n"))
}

/// The block of the job `name`: its lines up to the next job.
pub(crate) fn job<'text>(text: &'text str, name: &str) -> Check<&'text str> {
    let header = format!("\n  {name}:\n");
    let (_, rest) = text
        .split_once(header.as_str())
        .ok_or(format!("mutants.yml has no job {name}"))?;
    let mut length = 0_usize;
    for line in rest.split_inclusive('\n') {
        let body = line.trim();
        let ends = !body.is_empty()
            && !body.starts_with('#')
            && (!line.starts_with(' ') || (line.starts_with("  ") && !line.starts_with("   ")));
        if ends {
            break;
        }
        length = length.saturating_add(line.len());
    }
    Ok(rest
        .get(..length)
        .ok_or("a job block ends inside a character")?)
}

/// The lane as `mutants.yml` publishes it: its text, the two scripts and the plan job's settings.
pub(crate) struct Lane {
    /// The whole workflow.
    pub(crate) text: String,
    /// The plan step's script.
    plan: String,
    /// The shard step's script.
    shard: String,
    /// The plan job's published settings, as the runner exports them.
    settings: Vec<(String, String)>,
    /// The `env:` the shard step declares, each value as written.
    shard_env: Vec<(String, String)>,
}

/// The `KEY: value` lines of the `env:` block of the step opened by `header`.
fn step_env(text: &str, header: &str) -> Check<Vec<(String, String)>> {
    let (_, step) = text
        .split_once(header)
        .ok_or(format!("mutants.yml has no step {header:?}"))?;
    let (head, _) = step
        .split_once("        run: |\n")
        .ok_or("the step has no run block")?;
    Ok(head
        .lines()
        .filter_map(|line| line.strip_prefix("          "))
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once(": "))
        .map(|(key, value)| (key.to_owned(), value.trim_matches('"').to_owned()))
        .collect())
}

impl Lane {
    /// The lane read from the repository.
    pub(crate) fn read() -> Check<Self> {
        let text = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/mutants.yml"),
        )?;
        let mut settings = Vec::new();
        for name in [
            "MUTANTS_FLOOR",
            "MUTANTS_PER_SHARD",
            "MUTANTS_MAX_SHARDS",
            "MUTANTS_SHARD_CAPACITY",
        ] {
            settings.push((name.to_owned(), setting(&text, name)?));
        }
        Ok(Self {
            plan: script_of(&text, PLAN_STEP, "GITHUB_OUTPUT")?,
            shard: script_of(&text, SHARD_STEP, "esac")?,
            shard_env: step_env(&text, SHARD_STEP)?,
            text,
            settings,
        })
    }
}

/// What a step printed and exited with.
pub(crate) struct Ran {
    /// The exit code, none when a signal ended it.
    pub(crate) code: Option<i32>,
    /// Standard output.
    pub(crate) stdout: String,
    /// Standard error.
    pub(crate) stderr: String,
}

/// One scratch tree: `bin/` with the stand-ins, `work/` the step's directory, and the files the
/// stand-ins read and write beside them.
pub(crate) struct Tree {
    /// The guard over the tree.
    pub(crate) dir: TempDir,
}

impl Tree {
    /// A tree whose `cargo mutants` lists `count` mutants and whose `GITHUB_OUTPUT` holds
    /// `outputs`.
    pub(crate) fn new(count: usize, outputs: &str) -> Check<Self> {
        let dir = TempDir::new()?;
        fs::create_dir(dir.join("bin"))?;
        fs::create_dir(dir.join("work"))?;
        for (name, body) in [("cargo", CARGO), ("git", GIT)] {
            let path = dir.join("bin").join(name);
            fs::write(&path, body)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        }
        let json: Vec<String> = (0..count).map(mutant_json).collect();
        let names: Vec<String> = (0..count).map(mutant_name).collect();
        fs::write(dir.join("all"), lines_of(&json))?;
        fs::write(dir.join("names"), lines_of(&names))?;
        fs::write(dir.join("outputs"), outputs)?;
        Ok(Self { dir })
    }

    /// Writes `text` to `name` beside the stand-ins.
    pub(crate) fn put(&self, name: &str, text: &str) -> Check {
        Ok(fs::write(self.dir.join(name), text)?)
    }

    /// Writes `text` to `name` in the step's directory.
    pub(crate) fn put_work(&self, name: &str, text: &str) -> Check {
        Ok(fs::write(self.dir.join("work").join(name), text)?)
    }

    /// The text of `name` under the tree.
    pub(crate) fn get(&self, name: &str) -> Check<String> {
        Ok(fs::read_to_string(self.dir.join(name))?)
    }

    /// Runs `script` under `bash -e` in the step's directory with only `envs` and a `PATH` that
    /// finds the stand-ins first.
    fn run(&self, script: &str, envs: &[(&str, &str)]) -> Check<Ran> {
        let file = self.dir.join("step.sh");
        fs::write(&file, script)?;
        let path = format!(
            "{}:{}",
            self.dir.join("bin").display(),
            std::env::var("PATH")?
        );
        let mut command = Command::new("bash");
        command
            .arg("-e")
            .arg(&file)
            .current_dir(self.dir.join("work"))
            .env_clear()
            .env("PATH", path)
            .env("HOME", self.dir.path())
            .env("LC_ALL", "C")
            .env("CARGO_INCREMENTAL", "0")
            .env("GITHUB_OUTPUT", self.dir.join("outputs"));
        for &(key, value) in envs {
            command.env(key, value);
        }
        let output = command.output()?;
        Ok(Ran {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// The plan step for a pull request into `base` numbered `pull` (no `PR` at all when none).
    pub(crate) fn plan(&self, lane: &Lane, pull: Option<&str>, base: &str) -> Check<Ran> {
        self.plan_with(lane, pull, base, &[])
    }

    /// [`Tree::plan`] with `extra` set last, so it replaces what the runner would set.
    pub(crate) fn plan_with(
        &self,
        lane: &Lane,
        pull: Option<&str>,
        base: &str,
        extra: &[(&str, &str)],
    ) -> Check<Ran> {
        let mut envs: Vec<(&str, &str)> = lane
            .settings
            .iter()
            .map(|pair| (pair.0.as_str(), pair.1.as_str()))
            .collect();
        envs.push(("BASE_REF", base));
        if let Some(number) = pull {
            envs.push(("PR", number));
        }
        envs.extend_from_slice(extra);
        self.run(&lane.plan, &envs)
    }

    /// The shard step as the runner runs it: the `env:` the workflow gives the step, each
    /// `needs.plan.outputs.X` read from the outputs this tree's plan step wrote.
    pub(crate) fn shard(&self, lane: &Lane) -> Check<Ran> {
        self.shard_with(lane, None, true)
    }

    /// The shard step with `SAMPLE` set to `sample` (`keep` is whether the workflow's own value
    /// stands when `sample` is none; with `keep` false the variable is not set at all).
    pub(crate) fn shard_with(&self, lane: &Lane, sample: Option<&str>, keep: bool) -> Check<Ran> {
        let outputs = self.outputs()?;
        let mut envs: Vec<(String, String)> = Vec::new();
        for pair in &lane.shard_env {
            if pair.0 == "SAMPLE" && (sample.is_some() || !keep) {
                continue;
            }
            let value = match pair.1.strip_prefix("${{ needs.plan.outputs.") {
                Some(rest) => {
                    let key = rest
                        .strip_suffix(" }}")
                        .ok_or("the shard step reads an output it cannot name")?;
                    let prefix = format!("{key}=");
                    outputs
                        .iter()
                        .rev()
                        .find_map(|line| line.strip_prefix(prefix.as_str()))
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            format!("the plan never wrote {key}, which the shard reads")
                        })?
                }
                None => pair.1.clone(),
            };
            envs.push((pair.0.clone(), value));
        }
        if let Some(value) = sample {
            envs.retain(|pair| pair.0 != "SAMPLE");
            envs.push(("SAMPLE".to_owned(), value.to_owned()));
        } else if !keep {
            envs.retain(|pair| pair.0 != "SAMPLE");
        }
        let borrowed: Vec<(&str, &str)> = envs
            .iter()
            .map(|pair| (pair.0.as_str(), pair.1.as_str()))
            .collect();
        self.run(&lane.shard, &borrowed)
    }

    /// The last line `cargo` was called with.
    pub(crate) fn last_call(&self) -> Check<String> {
        Ok(self
            .get("cargo_calls")?
            .lines()
            .last()
            .ok_or("cargo was never called")?
            .to_owned())
    }

    /// The lines `GITHUB_OUTPUT` holds.
    pub(crate) fn outputs(&self) -> Check<Vec<String>> {
        Ok(self.get("outputs")?.lines().map(str::to_owned).collect())
    }

    /// The places of the mutants the plan wrote to `list.json`.
    pub(crate) fn listed(&self) -> Check<Vec<usize>> {
        Ok(indices(&self.get("work/list.json")?))
    }

    /// The value the plan wrote for output `key`.
    pub(crate) fn output(&self, key: &str) -> Check<String> {
        let prefix = format!("{key}=");
        self.outputs()?
            .iter()
            .find_map(|line| line.strip_prefix(prefix.as_str()).map(str::to_owned))
            .ok_or_else(|| format!("the plan wrote no {key}").into())
    }
}

/// A tree that lists `count` mutants and the plan step of pull request `pull` into `main`, which must pass.
pub(crate) fn planned(lane: &Lane, count: usize, pull: &str) -> Check<(Tree, Ran)> {
    let tree = Tree::new(count, "")?;
    let ran = tree.plan(lane, Some(pull), "main")?;
    if ran.code != Some(0) {
        return Err(format!("{count} mutants in {pull}: {} {}", ran.stdout, ran.stderr).into());
    }
    Ok((tree, ran))
}

/// Asserts `kept` is one evenly spread class of at most 6 of `count` mutants: every `of`-th from
/// the first, which is before the `of`-th.
pub(crate) fn assert_spread(kept: &[usize], count: usize, context: &str) {
    let of = count.div_ceil(6).max(1);
    assert!(
        !kept.is_empty() && kept.len() <= 6 && kept.len() >= count.min(3),
        "{context}: {count} mutants keep {kept:?}"
    );
    assert!(
        kept.windows(2)
            .all(|pair| matches!(*pair, [one, next] if next == one.saturating_add(of)))
            && kept.first().is_some_and(|&first| first < of)
            && kept
                .last()
                .is_some_and(|&last| last.saturating_add(of) >= count),
        "{context}: {count} mutants are not spread by {of}: {kept:?}"
    );
}

/// One matrix leg of the shard job.
pub(crate) struct Leg {
    /// The leg's keys and values.
    pairs: Vec<(String, String)>,
}

impl Leg {
    /// `template` with each `${{ matrix.key }}` replaced by this leg's value.
    pub(crate) fn expand(&self, template: &str) -> String {
        let mut out = template.to_owned();
        for pair in &self.pairs {
            out = out.replace(&format!("${{{{ matrix.{} }}}}", pair.0), &pair.1);
        }
        out
    }
}

/// The matrix legs a job block lists, one `- {key: value, ...}` a line.
pub(crate) fn legs_of(block: &str) -> Vec<Leg> {
    block
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("- {"))
        .filter_map(|rest| rest.strip_suffix('}'))
        .map(|body| Leg {
            pairs: body
                .split(", ")
                .filter_map(|pair| pair.split_once(": "))
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .collect(),
        })
        .collect()
}

/// The text after `prefix` on the first line of `block` that starts with it, prefix kept.
pub(crate) fn template(block: &str, prefix: &str) -> Check<String> {
    block
        .lines()
        .find_map(|line| {
            line.trim_start()
                .strip_prefix(format!("name: {prefix}").as_str())
        })
        .map(|rest| format!("{prefix}{rest}"))
        .ok_or_else(|| format!("the shard job has no name {prefix}").into())
}

/// The names a workflow's `needs.plan.outputs.` references end in.
pub(crate) fn referenced(text: &str) -> Vec<&str> {
    text.split("needs.plan.outputs.")
        .skip(1)
        .filter_map(|rest| {
            rest.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                .next()
        })
        .collect()
}
