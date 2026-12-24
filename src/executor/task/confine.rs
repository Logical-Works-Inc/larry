//! What a task says about where its acceptance commands run. Every task's commands run
//! confined (larry#498). The operator's opt-out never opens a task with a brief,
//! whose tree the model wrote, or one from `larry_submit_task`, which a remote peer drove and
//! no person watches (larry#324, ADR 0088). A task's `network` asks for sockets.

use super::Task;

impl Task {
    /// Whether this task stays confined under the operator's opt-out: a brief, or the MCP
    /// door's flag (larry#324).
    pub(crate) fn refuses_opt_out(&self) -> bool {
        self.brief.is_some() || self.confine_acceptance
    }

    /// Whether the document asks for network access for its commands; the policy's
    /// `net.egress` decides.
    pub(crate) const fn network(&self) -> bool {
        self.network
    }

    /// This task with acceptance confined even without a brief (larry#324).
    pub(crate) fn confining_acceptance(mut self) -> Self {
        self.confine_acceptance = true;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::super::Knobs;
    use super::Task;
    use crate::executor::sim_tree::rooted;

    /// larry#324: a brief, or the MCP door's flag, keeps a task confined under the operator's
    /// opt-out; only a plain `larry exec` task takes it. Only the document asks for network.
    #[test]
    fn a_brief_or_an_mcp_task_refuses_the_opt_out_and_only_a_document_asks_for_network()
    -> Result<(), Box<dyn std::error::Error>> {
        let plain = Task::parse(
            rooted(r#"{"repo":"/tmp/repo","base":"HEAD","acceptance":[["true"]]}"#).as_bytes(),
        )?;
        assert!(
            !plain.refuses_opt_out(),
            "a plain exec task takes the opt-out"
        );
        assert!(!plain.network(), "no network unless the document asks");
        let asking = Task::parse(
            rooted(r#"{"repo":"/tmp/repo","base":"HEAD","network":true,"acceptance":[["true"]]}"#)
                .as_bytes(),
        )?;
        assert!(asking.network());
        assert!(matches!(
            Task::parse(
                rooted(
                    r#"{"repo":"/tmp/repo","base":"HEAD","network":"yes","acceptance":[["true"]]}"#
                )
                .as_bytes()
            ),
            Err(super::super::TaskError::WrongType { key: "network" })
        ));
        let briefed = Task::parse(rooted(r#"{"repo":"/tmp/repo","base":"HEAD","goal":"g","files":["f"],"acceptance":[["true"]]}"#).as_bytes())?;
        assert!(
            briefed.refuses_opt_out(),
            "a brief means the model wrote the tree"
        );
        let mcp = Task::shell_via(
            &rooted("/tmp/repo"),
            "g",
            &["f"],
            &["true"],
            None,
            Knobs::default(),
        )?
        .confining_acceptance();
        assert!(
            mcp.refuses_opt_out(),
            "larry_submit_task stays confined under the opt-out"
        );
        assert!(!mcp.network(), "a remote peer cannot ask for network");
        Ok(())
    }
}
