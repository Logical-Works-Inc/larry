//! A conversation as a session's checkpoint holds it (larry#886, part 1 of larry#302): every
//! field that decides the next request, so a resumed session asks the model what the stopped
//! one would have. Nothing here reads a clock: the same conversation gives the same value.

use lgwks_std::json::{Value, json};

use super::{Answer, Conversation, Exchange, Pins, Said};

impl Conversation {
    /// The system and task turns, the record, every unfolded exchange, the window, the tools
    /// offered, what compaction did and the pinned facts.
    pub(in crate::executor) fn checkpoint(&self) -> Value {
        let [ref system, ref task] = self.head;
        json!({
            "head": [system.text(), task.text()],
            "record": self.record,
            "exchanges": self.exchanges.iter().map(exchange).collect::<Vec<_>>(),
            "window": self.window,
            "tools": self.tools.iter().map(|tool| tool.name).collect::<Vec<_>>(),
            "tally": {
                "runs": self.tally.runs,
                "cleared": self.tally.cleared,
                "folded": self.tally.folded,
                "shrinks": self.tally.shrinks,
            },
            "pins": pins(&self.pins),
        })
    }
}

/// One exchange: the reply's text or each call, and each answer with its output, `null` once
/// compaction cleared it.
fn exchange(exchange: &Exchange) -> Value {
    let reply = match exchange.reply {
        Said::Text(ref text) => json!({ "text": text }),
        Said::Called(ref calls) => json!({
            "calls": calls
                .iter()
                .map(|call| json!({"id": call.id, "name": call.name, "arguments": call.arguments}))
                .collect::<Vec<_>>(),
        }),
    };
    let answers: Vec<Value> = exchange
        .answers
        .iter()
        .map(|answer| match *answer {
            Answer::Observed {
                step,
                ref command,
                ref status,
                ref output,
            } => json!({"step": step, "command": command, "status": status, "output": output}),
            Answer::Refused { ref fault } => json!({ "refused": fault }),
        })
        .collect();
    json!({ "reply": reply, "answers": answers })
}

/// The pinned facts (larry#272): each changed path, how many were let go, the last pass and
/// each open failure with its command.
fn pins(pins: &Pins) -> Value {
    json!({
        "changed": pins.changed,
        "unlisted": pins.unlisted,
        "passed": pins.passed,
        "failing": pins.failing,
    })
}
