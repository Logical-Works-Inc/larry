//! What a turn asks (larry#771): the person's consent to each step, the model's next
//! completion, and the person's yes to apply the session's change.

use std::path::Path;

use lgwks_std::json::json;

use super::super::digest_hex;
use super::super::session::Approval;
use super::{
    Answer, Conversation, Diff, ExecError, Fence, Island, Loop, Offered, Outcome, Reach, Spec,
    Stop, system,
};
use crate::model::{Completion, ModelError};

impl<'a, F: Fence<'a>> Loop<'a, '_, F> {
    /// Puts `summary` to the person as step `step`. `None` means run it;
    /// otherwise the outcome of not running it: a decline the model is told of
    /// with `status`, a refusal when nobody could answer, or a cancellation that
    /// arrived while the person decided.
    pub(super) fn consent(&mut self, step: usize, summary: &str, status: &str) -> Option<Outcome> {
        let approval = self.hands.observer.borrow_mut().approve(step, summary);
        match approval {
            Approval::Run => self
                .hands
                .cancelled()
                .then_some((None, Some(Stop::Cancelled))),
            Approval::Decline => {
                self.tally.declined = self.tally.declined.saturating_add(1);
                let answer = Answer::Observed {
                    step,
                    command: summary.to_owned(),
                    status: status.to_owned(),
                    output: Some(String::new()),
                };
                Some((Some(answer), None))
            }
            Approval::Halt(line) => Some((None, Some(self.refuse(line)))),
        }
    }

    /// One completion over `conversation`, compacted first when it needs it and
    /// again each time the gateway answers that the request is past the model's
    /// window; the stop, said to the person, when there is none. Each send is its
    /// own effect, bound to the bytes it sends.
    pub(super) fn ask(
        &mut self,
        conversation: &mut Conversation,
    ) -> Result<Result<Completion, Stop>, ExecError> {
        loop {
            if self.hands.cancelled() {
                return Ok(Err(Stop::Cancelled));
            }
            let request = match conversation.prepare(self.hands.bench.client) {
                Ok(request) => request,
                Err(overflow) => return Ok(Err(self.refuse(format!("model: {overflow}")))),
            };
            let size = request.bytes();
            let at = self.calls;
            self.calls = self.calls.saturating_add(1);
            let bytes = self.bound(&json!({"call": at, "request": digest_hex(request.body())}))?;
            let spec = Spec::asked(self.hands.bench.task_id, at, bytes);
            let hands = self.hands.clone();
            let cause = match self.fence.reach(spec, move || hands.send(&request)) {
                Ok(Reach::Ran(completion)) => return Ok(Ok(completion)),
                Ok(Reach::Refused(line)) => return Ok(Err(self.withdrawn(line))),
                Err(ExecError::Call(cause)) => cause,
                Err(other) => return Err(other),
            };
            if matches!(cause, ModelError::Cancelled) {
                return Ok(Err(Stop::Cancelled));
            } else if cause.is_context_overflow() {
                if let Err(overflow) = conversation.shrink(size, cause.window()) {
                    return Ok(Err(self.refuse(format!("model: {cause}; {overflow}"))));
                }
            } else if let ModelError::Client {
                status: 400 | 404 | 422,
                ref detail,
            } = cause
                && conversation.may_drop_tools()
                && detail.to_ascii_lowercase().contains("tool")
            {
                // A gateway that takes no tools (a 400, 404 or 422 whose code or
                // reason says `tool`, as OpenRouter, vLLM and Ollama word it) is
                // asked again in the JSON protocol, once, before anything was
                // said in tools (ADR 0185).
                conversation.drop_tools(&system(self.template, false));
            } else {
                return Ok(Err(self.refuse(format!("model: {cause}"))));
            }
        }
    }

    /// Offers the change the session made in its copy and, on the person's yes, applies it
    /// as its own effect; a refused apply writes nothing and ends the session as that
    /// refusal.
    pub(super) fn offer(
        &mut self,
        island: &'a Island,
        origin: &'a Path,
        stop: &mut Stop,
    ) -> Result<(Offered, Option<Diff>), ExecError> {
        let diff = island.diff()?;
        let asked = island
            .proposed(diff.as_ref(), &mut **self.hands.observer.borrow_mut())
            .map(|yes| Diff {
                text: yes.text.clone(),
                truncated: yes.truncated,
                bytes: yes.bytes,
                digest: yes.digest.clone(),
            });
        let yes = match asked {
            Ok(yes) => yes,
            Err(settled) => return Ok((settled, diff)),
        };
        let bytes = self.bound(&json!({"apply": yes.digest.as_str()}))?;
        let spec = Spec::apply(self.hands.bench.task_id, self.tally.step(), bytes);
        let hands = self.hands.clone();
        let applying = self.fence.reach(spec, move || {
            Ok(island.apply(origin, &yes, &mut **hands.observer.borrow_mut()))
        })?;
        Ok(match applying {
            Reach::Ran(outcome) => (outcome, diff),
            Reach::Refused(line) => {
                self.hands.observer.borrow_mut().handed(
                    &format!("not applied: {line}; your folder is unchanged"),
                    false,
                );
                *stop = self.withdrawn(line);
                (Offered::Failed, diff)
            }
        })
    }
}
