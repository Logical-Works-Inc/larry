//! The model step of a task that carries a brief (larry#123): for each file the
//! brief names, one completion through the model client asks for that file's
//! complete new content, and the reply is written into the workspace before any
//! acceptance command runs. The model never runs a command (model commands stay
//! denied until Nova, logicalworks-crates#846); it only writes the files named,
//! and never through a symlink the clone carries.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use lgwks_macros::Error;
use lgwks_runtime::kernel::clock::Clock;
use lgwks_std::json::{Map, Value, json};

use crate::governance::read::{ReadFault, open_regular, read_open};
use crate::model::{
    Completion, Kind, Message, ModelClient, ModelConfig, ModelError, Request, Role, Route,
    Selection, structured_content,
};

use super::redact::Redactor;
use super::route_select::task_select;
use super::{ExecError, Ledger, Settings, Task, TaskError, Watch, backoff, digest_hex};

/// Longest goal, in bytes.
const MAX_GOAL_BYTES: usize = 8192;
/// Most files one brief may name: one completion each.
const MAX_FILES: usize = 64;
/// Longest file path, in bytes.
pub(crate) const MAX_PATH_BYTES: usize = 1024;
/// Largest current content of one file sent to the model, in bytes.
const MAX_SOURCE_BYTES: u64 = 262_144;
/// Most bytes of brief context one prompt carries; past it each prompt carries only its own file (larry#230).
const MAX_CONTEXT_BYTES: usize = 524_288;
/// The standing instruction of every completion.
const SYSTEM: &str = "You are Larry's executor. The brief's files follow as they were before any change, then the goal. Reply with the complete new content of the one file the last line names and nothing else: no explanation and no surrounding code fence. Your reply replaces that file.";
/// The standing instruction of a completion over a structured route: the file
/// rides inside one JSON object, because the kind answers in its own envelope
/// and bare text would be ambiguous there (larry#205).
const SYSTEM_STRUCTURED: &str = "You are Larry's executor. The brief's files follow as they were before any change, then the goal. Reply with exactly one JSON object and nothing else: {\"content\": \"<the complete new content of the one file the last line names>\"}. Your reply replaces that file.";

/// What the model is asked to do: the goal and the files it may write, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Brief {
    /// The goal, as the planner wrote it.
    goal: String,
    /// Repo-relative paths, distinct, each made of normal components only.
    files: Vec<String>,
}

impl Brief {
    /// The goal, as the planner wrote it.
    pub(crate) fn goal(&self) -> &str {
        &self.goal
    }

    /// The repo-relative paths the model may write, in order.
    pub(crate) fn files(&self) -> &[String] {
        &self.files
    }

    /// Reads `goal` and `files` from a task document: both or neither.
    pub(crate) fn parse(object: &Map) -> Result<Option<Brief>, TaskError> {
        let (goal, files) = match (object.get("goal"), object.get("files")) {
            (None, None) => return Ok(None),
            (Some(goal), Some(files)) => (goal, files),
            _ => return Err(TaskError::IncompleteBrief),
        };
        let goal = goal.as_str().ok_or(TaskError::WrongType { key: "goal" })?;
        if goal.trim().is_empty() || goal.len() > MAX_GOAL_BYTES || goal.contains('\0') {
            return Err(TaskError::BadGoal);
        }
        let items = files
            .as_array()
            .ok_or(TaskError::WrongType { key: "files" })?;
        if items.is_empty() || items.len() > MAX_FILES {
            return Err(TaskError::FileCount { count: items.len() });
        }
        let mut checked: Vec<String> = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let path = item.as_str().ok_or(TaskError::WrongType { key: "files" })?;
            if !is_writable_path(path) || checked.iter().any(|seen| seen == path) {
                return Err(TaskError::BadFile { index });
            }
            checked.push(path.to_owned());
        }
        Ok(Some(Brief {
            goal: goal.to_owned(),
            files: checked,
        }))
    }
}

/// A path the model may write: non-empty, bounded, NUL-free, relative, made of
/// normal components only (no `.`, `..`, root or prefix), none of them `.git` in any
/// case (larry#335: a case-insensitive file system would otherwise reach `.git`).
pub(crate) fn is_writable_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_PATH_BYTES
        && !path.contains('\0')
        && Path::new(path).components().all(|part| match part {
            Component::Normal(name) => !name.eq_ignore_ascii_case(".git"),
            Component::CurDir
            | Component::ParentDir
            | Component::RootDir
            | Component::Prefix(_) => false,
        })
}

/// Why the model step could not write one file.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum AuthorFault {
    /// A component of the path is a symlink in the clone.
    #[error("a component of the path is a symlink")]
    Symlink,
    /// The path names something other than a regular file.
    #[error("the path is not a regular file")]
    NotAFile,
    /// The current content exceeds the bound sent to the model.
    #[error("the file is {len} bytes, over the {}-byte bound", MAX_SOURCE_BYTES)]
    TooLarge {
        /// The file's length in bytes.
        len: u64,
    },
    /// The current content is not UTF-8 text.
    #[error("the file is not UTF-8 text: {0}")]
    NotText(#[source] std::str::Utf8Error),
    /// The file or a parent directory could not be read or written.
    #[error("{0}")]
    Io(#[source] io::Error),
    /// The model gateway refused or failed.
    #[error("{0}")]
    Model(#[source] ModelError),
    /// The model's reply holds nothing but whitespace once its fence is removed, so it is
    /// never written as the file (larry#396).
    #[error("the model's reply is empty, so the file is not written")]
    EmptyReply,
}

/// The typed refusal for `path`.
fn refused(path: &str, fault: AuthorFault) -> ExecError {
    ExecError::Author {
        path: path.to_owned(),
        fault,
    }
}

/// One file of the brief as it was before the model wrote anything.
struct Source<'brief> {
    /// The repo-relative path the brief names.
    path: &'brief str,
    /// The file inside the workspace, checked against symlinks.
    target: PathBuf,
    /// The text it held, `None` when it did not exist yet.
    before: Option<String>,
}

/// A brief read and ready for its model calls: every file as it was, checked for
/// secrets, and the context its prompts share. Each call is made on its own, so
/// the gate admits each as one effect (larry#769).
pub(super) struct Authoring<'task> {
    /// The route, its choice and the client every call goes through.
    step: ModelStep<'task>,
    /// The files as they were before any write, in the brief's order.
    sources: Vec<Source<'task>>,
    /// The system turn of every call.
    system: String,
    /// The context every prompt begins with, when it fits.
    shared: Option<String>,
}

/// One completion of a brief, encoded once: the bytes its effect binds to are the
/// bytes sent.
pub(super) struct Call {
    /// The file's place in the brief.
    at: usize,
    /// The encoded request.
    request: Request,
}

impl Call {
    /// The file's place in the brief.
    pub(super) const fn at(&self) -> usize {
        self.at
    }

    /// The bytes that will leave this host.
    pub(super) fn body(&self) -> &[u8] {
        self.request.body()
    }
}

/// Reads every file the brief names inside `tree` and builds what its calls share.
///
/// Every file is read before any is written, so all the brief's prompts show the
/// files as they were, and each prompt of the brief begins with the same bytes
/// (larry#230): the route's template when it names one, then the kind's
/// instruction, then the tenant's partition, then the shared context. A provider's
/// prefix cache reads the context once and every later file's prompt hits it.
/// `partition` names the tenant, so no two tenants share a prefix. The snapshot
/// holds at most 64 files of 256 KiB; past
/// [`MAX_CONTEXT_BYTES`] of context, or when any request carrying it would pass
/// the route's request bound, each prompt carries only its own file.
///
/// A file is rewritten from the model's reply, so a masked one would be written
/// back masked: a goal or a file holding a secret refuses the whole brief before
/// the first request (larry#589).
fn read_brief<'task>(
    step: ModelStep<'task>,
    tree: &Path,
    partition: &str,
    redactor: &Redactor,
) -> Result<Authoring<'task>, ExecError> {
    let brief = step.brief;
    let mut sources: Vec<Source<'task>> = Vec::with_capacity(brief.files.len());
    for path in &brief.files {
        let target = checked_target(tree, path)?;
        let before = current_content(tree, path)?;
        sources.push(Source {
            path: path.as_str(),
            target,
            before,
        });
    }
    let views: Vec<(&str, Option<&str>)> = sources
        .iter()
        .map(|source| (source.path, source.before.as_deref()))
        .collect();
    let parts = std::iter::once(("the goal", brief.goal.as_str()))
        .chain(views.iter().filter_map(|view| Some((view.0, view.1?))));
    for (part, text) in parts {
        if redactor.holds_secret(text) {
            return Err(ExecError::BriefSecret {
                part: part.to_owned(),
            });
        }
    }
    let system = system_line(&step.route, partition);
    let paths: Vec<&str> = sources.iter().map(|source| source.path).collect();
    let shared = fitting_context(
        shared_context(&brief.goal, &views),
        &system,
        &paths,
        |messages| step.client.fits(messages),
    );
    Ok(Authoring {
        step,
        sources,
        system,
        shared,
    })
}

impl Authoring<'_> {
    /// One call per file, in the brief's order, each encoded only when it is taken, so no two
    /// requests are held at once.
    pub(super) fn calls(&self) -> impl Iterator<Item = Call> + '_ {
        self.sources.iter().enumerate().map(|(at, source)| {
            let turn = user_turn(
                self.shared.as_deref(),
                &self.step.brief.goal,
                source.path,
                source.before.as_deref(),
            );
            let messages = [
                Message::new(Role::System, self.system.as_str()),
                Message::new(Role::User, turn),
            ];
            Call {
                at,
                request: self.step.client.encode(&messages),
            }
        })
    }

    /// Sends `call`, writes the reply as its file and returns the file's record for the sealed
    /// report, naming the route and how it was chosen.
    ///
    /// # Errors
    ///
    /// [`ExecError::Cancelled`] when the run's owner cancels, else the file's typed
    /// [`AuthorFault`]; a place the brief has no file for is [`AuthorFault::NotAFile`].
    pub(super) fn write(&self, call: &Call, watch: Watch<'_>) -> Result<Value, ExecError> {
        let source = self
            .sources
            .get(call.at)
            .ok_or_else(|| refused("", AuthorFault::NotAFile))?;
        let path = source.path;
        let completion: Completion = self
            .step
            .client
            .send_unless(&call.request, Some(watch.cancelled))
            .map_err(|cause| {
                if matches!(cause, ModelError::Cancelled) {
                    ExecError::Cancelled
                } else {
                    refused(path, AuthorFault::Model(cause))
                }
            })?;
        let route = &self.step.route;
        let content =
            reply_file(route.kind(), completion.content()).map_err(|fault| refused(path, fault))?;
        if let Some(parent) = source.target.parent() {
            fs::create_dir_all(parent).map_err(|cause| refused(path, AuthorFault::Io(cause)))?;
        }
        fs::write(&source.target, content.as_bytes())
            .map_err(|cause| refused(path, AuthorFault::Io(cause)))?;
        let usage = completion.usage();
        Ok(json!({
            "path": path,
            "bytes": content.len(),
            "existed": source.before.is_some(),
            "prompt_tokens": usage.map(|spent| spent.prompt_tokens),
            "completion_tokens": usage.map(|spent| spent.completion_tokens),
            "cached_tokens": usage.and_then(|spent| spent.cached_tokens),
            "cache_write_tokens": usage.and_then(|spent| spent.cache_write_tokens),
            "prefix": prefix_label(self.shared.as_deref()),
            "route": route.seal(),
            "route_selection": self.step.selection.seal(),
        }))
    }
}

/// The system turn: the route's template when it names one, then the standing
/// instruction for the kind, then the tenant's partition, so two tenants'
/// prompts differ from the first byte after the instruction and a provider's
/// prefix cache never serves one tenant's context to another.
fn system_line(route: &Route, partition: &str) -> String {
    let instruction = if route.kind().structured() {
        SYSTEM_STRUCTURED
    } else {
        SYSTEM
    };
    match route.prompt() {
        Some(template) => format!("{template}\n{instruction}\nCache partition: {partition}"),
        None => format!("{instruction}\nCache partition: {partition}"),
    }
}

/// The context every prompt of one brief begins with: the brief's files as they
/// were, sorted by path bytes so the brief's own order never changes a byte, then
/// the goal. `None` when it would be longer than [`MAX_CONTEXT_BYTES`]; it is cut
/// off as soon as it is.
fn shared_context(goal: &str, files: &[(&str, Option<&str>)]) -> Option<String> {
    let mut ordered: Vec<(&str, Option<&str>)> = files.to_vec();
    ordered.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    let mut text = String::from("Files of the brief, before any change:\n");
    for (path, content) in ordered {
        text.push_str("\n=== ");
        text.push_str(path);
        match content {
            Some(body) => {
                text.push_str(" ===\n");
                text.push_str(body);
                if !body.ends_with('\n') {
                    text.push('\n');
                }
            }
            None => text.push_str(" (does not exist yet) ===\n"),
        }
        if text.len() > MAX_CONTEXT_BYTES {
            return None;
        }
    }
    text.push_str("\nGoal:\n");
    text.push_str(goal);
    text.push('\n');
    (text.len() <= MAX_CONTEXT_BYTES).then_some(text)
}

/// What a record says about its prompt: `shared` when the brief's prompts begin with
/// one context, `own` when each carries only its own file.
fn prefix_label(shared: Option<&str>) -> &'static str {
    if shared.is_some() { "shared" } else { "own" }
}

/// `shared` when every request of the brief that carries it fits the route, as
/// `fits` (the client's own pre-send check) says; otherwise `None`, so the brief
/// falls back to one-file prompts instead of failing. The context is bounded in
/// raw bytes, but JSON escaping can grow a control byte sixfold, and a route may
/// name a bound below the default, so only the encoded request decides. The
/// requests differ in the path alone, so the one whose path encodes longest is
/// the largest, and it alone is encoded (larry#517).
fn fitting_context(
    shared: Option<String>,
    system: &str,
    paths: &[&str],
    fits: impl Fn(&[Message]) -> bool,
) -> Option<String> {
    shared.filter(|context| {
        let longest = paths
            .iter()
            .max_by_key(|path| json!(path).to_string().len());
        longest.is_none_or(|path| {
            fits(&[
                Message::new(Role::System, system),
                Message::new(Role::User, user_turn(Some(context), "", path, None)),
            ])
        })
    })
}

/// The user turn: the shared context and the file to write now, or, when the
/// context was too large to share, the prompt that carries only this file.
fn user_turn(shared: Option<&str>, goal: &str, path: &str, current: Option<&str>) -> String {
    match shared {
        Some(context) => format!("{context}\nWrite this file now: {path}"),
        None => prompt(goal, path, current),
    }
}

/// `tree` joined with `path`, refused when any component that already exists is a symlink:
/// a clone may carry a symlink that points outside the workspace. The workspace copy checks
/// every ancestor of each write with it too, so an untracked symlink cannot shadow a tracked
/// directory name (larry#335, CWE-59).
pub(crate) fn checked_target<P: AsRef<Path>>(tree: &Path, path: P) -> Result<PathBuf, ExecError> {
    let relative = path.as_ref();
    let mut target = tree.to_path_buf();
    for part in relative.components() {
        target.push(part);
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(refused(
                    &relative.display().to_string(),
                    AuthorFault::Symlink,
                ));
            }
            Ok(_) => {}
            Err(cause) if cause.kind() == io::ErrorKind::NotFound => {}
            Err(cause) => {
                return Err(refused(
                    &relative.display().to_string(),
                    AuthorFault::Io(cause),
                ));
            }
        }
    }
    Ok(target)
}

/// The current text of the file `path` under `tree`, `None` when it does not exist yet.
fn current_content(tree: &Path, path: &str) -> Result<Option<String>, ExecError> {
    current_content_with(|| Ok(()), tree, path)
}

/// [`current_content`] with the window between its length check and its read, for a
/// simulation. The open and the bound are the governance reader's (`crate::governance::read`):
/// through no link, a regular file, read no further than one byte past the bound, so a file
/// that grows after its length was checked is still refused (CWE-367, larry#617).
fn current_content_with(
    after_stat: impl FnOnce() -> io::Result<()>,
    tree: &Path,
    path: &str,
) -> Result<Option<String>, ExecError> {
    let read = open_regular(tree, Path::new(path), |_| Ok(()))
        .and_then(|(_, file)| read_open(&file, MAX_SOURCE_BYTES, after_stat));
    let fault = match read {
        Ok(bytes) => {
            return String::from_utf8(bytes)
                .map(Some)
                .map_err(|cause| refused(path, AuthorFault::NotText(cause.utf8_error())));
        }
        Err(ReadFault::Missing(_)) => return Ok(None),
        Err(ReadFault::Symlink) => AuthorFault::Symlink,
        Err(ReadFault::NotRegular { .. }) => AuthorFault::NotAFile,
        Err(ReadFault::TooLarge { bytes }) => AuthorFault::TooLarge { len: bytes },
        Err(ReadFault::Unreadable(cause)) => AuthorFault::Io(cause),
    };
    Err(refused(path, fault))
}

/// The user turn: the goal, the path and the current content.
fn prompt(goal: &str, path: &str, current: Option<&str>) -> String {
    match current {
        Some(text) => format!("Goal:\n{goal}\n\nFile: {path}\n\nCurrent content:\n{text}"),
        None => format!("Goal:\n{goal}\n\nFile: {path}\n\nThe file does not exist yet; write it."),
    }
}

/// The reply as file text: one surrounding code fence removed, a final newline ensured.
fn file_text(reply: &str) -> String {
    let mut text = unfenced(reply).to_owned();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// The file text a reply writes over `kind`, refused when nothing but
/// whitespace is left: an empty reply is a cut or a refusal, never a file
/// (larry#396). A structured kind's reply is the one JSON object the brief asks
/// for, so the `content` string is the file and anything else is refused,
/// never written (larry#205).
fn reply_file(kind: Kind, reply: &str) -> Result<String, AuthorFault> {
    let text = if kind.structured() {
        let content = structured_content(reply).map_err(AuthorFault::Model)?;
        file_text(&content)
    } else {
        file_text(reply)
    };
    if text.trim().is_empty() {
        return Err(AuthorFault::EmptyReply);
    }
    Ok(text)
}

/// The reply without one surrounding ```` ``` ```` fence; the reply itself when it has none.
/// A terminal session reads its replies through it too (larry#93).
pub(super) fn unfenced(reply: &str) -> &str {
    let Some(opened) = reply.trim().strip_prefix("```") else {
        return reply;
    };
    let Some((_, inner)) = opened.split_once('\n') else {
        return reply;
    };
    match inner.strip_suffix("```") {
        Some(body) => body,
        None => reply,
    }
}

/// What a task with a brief needs before anything is cloned: the route its model
/// calls go to, how it was chosen for the sealed record, and a client built
/// from it.
pub(super) struct ModelStep<'task> {
    /// The route the task resolved to; the sealed report records it.
    route: Route,
    /// How the route was chosen; the sealed report records it beside the route.
    selection: Selection,
    /// The brief the model writes files for.
    brief: &'task Brief,
    /// The client over `route`, holding the key read for this task alone.
    client: ModelClient,
}

impl<'task> ModelStep<'task> {
    /// [`read_brief`] over this step.
    pub(super) fn read(
        self,
        tree: &Path,
        partition: &str,
        redactor: &Redactor,
    ) -> Result<Authoring<'task>, ExecError> {
        read_brief(self, tree, partition, redactor)
    }
}

/// Resolves the task's route and builds its client, only when the task has a
/// brief: a task with none never reaches a model, so its route is only checked
/// when it names one, and a typo in a model setting fails nothing it does not use.
/// An unknown name is refused here, before any byte leaves the host.
pub(super) fn model_step<'task>(
    task: &'task Task,
    settings: &Settings,
    ledger: &Ledger,
    task_id: &str,
) -> Result<Option<ModelStep<'task>>, ExecError> {
    let Some(brief) = task.brief() else {
        if let Some(named) = task.route() {
            settings.route(ledger, Some(named))?;
        }
        return Ok(None);
    };
    let selection = task_select(settings, ledger, task)?;
    let route = selection.route().clone();
    // The one timeline the retry budget reads, built the way the gate builds its own (larry#436).
    let clock = crate::runtime::live_clock().map_err(ExecError::Gate)?;
    let config = settings.model_config(&route)?;
    let client = run_client(settings, &route, config, clock, task_id);
    Ok(Some(ModelStep {
        route,
        selection,
        brief,
        client,
    }))
}

/// The client one run's model calls go through, the same for a brief and a
/// terminal session (larry#672): it spends from the budget the store holds for
/// the selected tenant and the resolved route, which every door of the state
/// directory shares (larry#204).
pub(super) fn run_client(
    settings: &Settings,
    route: &Route,
    config: ModelConfig,
    clock: Clock,
    run: &str,
) -> ModelClient {
    let tenant = digest_hex(settings.tenant_text().as_bytes());
    ModelClient::with_limiter(
        config,
        clock,
        Arc::clone(&settings.limiter),
        tenant,
        route.id(),
        backoff,
    )
    // The run's own jitter stream, so runs refused at once do not return together
    // and one run id replays its waits (larry#509).
    .seeded(run)
}

#[cfg(test)]
#[path = "author_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "sim_author.rs"]
mod sim;
