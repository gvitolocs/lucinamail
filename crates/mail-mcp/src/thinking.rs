//! A thought log, ported from Zero's `sequentialthinking` tool.
//!
//! It does no thinking. It appends the caller's labelled thoughts to a list,
//! prints them back, and keeps the revision and branch bookkeeping honest. No
//! model, no network, no storage: state lives in memory for the length of one
//! tool session.

use mail_core::{MailError, MailResult};

/// One entry of the ladder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thought {
    /// Which thought this is, from 1.
    pub number: usize,
    /// How many the caller expects, never below `number`.
    pub total: usize,
    /// The caller's text, stored as given.
    pub text: String,
    /// Whether this entry revises an earlier one.
    pub is_revision: bool,
    /// The thought number being revised.
    pub revises: Option<usize>,
    /// The branch this thought belongs to.
    pub branch_id: Option<String>,
    /// The thought the branch split from.
    pub branch_from: Option<usize>,
}

/// `think` arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThoughtArgs {
    /// The thought itself.
    pub thought: String,
    /// Whether the caller intends to continue.
    pub next_thought_needed: bool,
    /// Which thought this is, from 1.
    pub thought_number: usize,
    /// How many the caller expects.
    pub total_thoughts: usize,
    /// Whether this entry revises an earlier one.
    pub is_revision: bool,
    /// The thought number being revised.
    pub revises_thought: Option<usize>,
    /// The thought a branch splits from.
    pub branch_from_thought: Option<usize>,
    /// The branch name.
    pub branch_id: Option<String>,
    /// Whether the caller expects to add thoughts later.
    pub needs_more_thoughts: bool,
}

impl Default for ThoughtArgs {
    fn default() -> Self {
        Self {
            thought: String::new(),
            next_thought_needed: true,
            thought_number: 1,
            total_thoughts: 1,
            is_revision: false,
            revises_thought: None,
            branch_from_thought: None,
            branch_id: None,
            needs_more_thoughts: false,
        }
    }
}

/// The thoughts of one session.
#[derive(Debug, Clone, Default)]
pub struct ThoughtLog {
    history: Vec<Thought>,
}

impl ThoughtLog {
    /// An empty log.
    pub fn new() -> Self {
        Self::default()
    }

    /// Thoughts recorded so far, in order.
    pub fn history(&self) -> &[Thought] {
        &self.history
    }

    /// Append one thought.
    ///
    /// A total below the number that arrived is raised to it, which is the only
    /// correction this type makes. Anything that points at a thought which does
    /// not exist is refused.
    pub fn think(&mut self, args: ThoughtArgs) -> MailResult<Thought> {
        if args.thought_number < 1 {
            return Err(MailError::Permanent(
                "thought_number must be at least 1".to_string(),
            ));
        }
        if args.thought.trim().is_empty() {
            return Err(MailError::Permanent("a thought needs text".to_string()));
        }
        if let Some(revised) = args.revises_thought {
            if revised < 1 || !self.history.iter().any(|t| t.number == revised) {
                return Err(MailError::Permanent(format!(
                    "revises_thought {revised} names no recorded thought"
                )));
            }
        }
        if let Some(from) = args.branch_from_thought {
            if from < 1 || !self.history.iter().any(|t| t.number == from) {
                return Err(MailError::Permanent(format!(
                    "branch_from_thought {from} names no recorded thought"
                )));
            }
        }
        if let Some(branch) = &args.branch_id {
            if branch.is_empty()
                || branch.len() > 64
                || branch.contains(['/', ' ', '\n'])
            {
                return Err(MailError::Permanent(format!(
                    "branch_id is not a plain token: {branch}"
                )));
            }
        }
        let thought = Thought {
            number: args.thought_number,
            total: args.total_thoughts.max(args.thought_number),
            text: args.thought,
            is_revision: args.is_revision,
            revises: args.revises_thought,
            branch_id: args.branch_id,
            branch_from: args.branch_from_thought,
        };
        self.history.push(thought.clone());
        Ok(thought)
    }

    /// The names of the branches in order of first appearance.
    pub fn branches(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for thought in &self.history {
            if let Some(branch) = &thought.branch_id {
                if !out.iter().any(|seen| seen == branch) {
                    out.push(branch.clone());
                }
            }
        }
        out
    }

    /// The ladder as text. Nothing here comes from a model.
    pub fn render(&self) -> String {
        if self.history.is_empty() {
            return "no thoughts recorded".to_string();
        }
        let mut out = String::from("+ thinking\n");
        for thought in &self.history {
            out.push_str(&format!(
                "| {}.{} {}\n",
                thought.number,
                thought.total,
                thought.text.replace('\n', " ")
            ));
        }
        out.push('+ end');
        out
    }

    /// Forget everything, which is what a new conversation does.
    pub fn reset(&mut self) {
        self.history.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thought(number: usize, total: usize, text: &str) -> ThoughtArgs {
        ThoughtArgs {
            thought: text.into(),
            thought_number: number,
            total_thoughts: total,
            ..Default::default()
        }
    }

    #[test]
    fn the_log_keeps_the_callers_words_and_adds_none_of_its_own() {
        let mut log = ThoughtLog::new();
        log.think(thought(1, 3, "check the thread first")).unwrap();
        let second = log.think(thought(2, 3, "then the labels")).unwrap();
        assert_eq!(log.history().len(), 2);
        assert_eq!(second.text, "then the labels");
        let rendered = log.render();
        assert!(rendered.contains("1.3 check the thread first"));
        assert!(rendered.contains("2.3 then the labels"));
        log.reset();
        assert!(log.history().is_empty());
        assert_eq!(log.render(), "no thoughts recorded");
    }

    #[test]
    fn a_total_below_the_number_that_arrived_is_raised_to_it() {
        let mut log = ThoughtLog::new();
        let late = log.think(thought(7, 2, "still thinking")).unwrap();
        assert_eq!(late.total, 7);
        assert_eq!(late.number, 7);
    }

    #[test]
    fn a_revision_or_branch_must_point_at_a_recorded_thought() {
        let mut log = ThoughtLog::new();
        log.think(thought(1, 2, "first")).unwrap();
        let mut revision = thought(2, 3, "corrected");
        revision.is_revision = true;
        revision.revises_thought = Some(1);
        let stored = log.think(revision).unwrap();
        assert_eq!(stored.revises, Some(1));

        let mut ghost = thought(3, 4, "revises nothing");
        ghost.revises_thought = Some(99);
        assert!(log.think(ghost).is_err());

        let mut branch = thought(3, 4, "another way");
        branch.branch_id = Some("alt/path".into());
        branch.branch_from_thought = Some(1);
        assert!(log.think(branch).is_err(), "the branch name is not a token");

        let mut from_nothing = thought(3, 4, "splits from nothing");
        from_nothing.branch_id = Some("alt".into());
        from_nothing.branch_from_thought = Some(42);
        assert!(log.think(from_nothing).is_err());

        let ok = {
            let mut args = thought(4, 5, "a real branch");
            args.branch_id = Some("alt".into());
            args.branch_from_thought = Some(1);
            log.think(args).unwrap()
        };
        assert_eq!(ok.branch_id.as_deref(), Some("alt"));
        assert_eq!(log.branches(), vec!["alt".to_string()]);
    }

    #[test]
    fn a_thought_needs_a_number_and_a_text() {
        let mut log = ThoughtLog::new();
        assert!(log.think(thought(0, 1, "zero is not a rung")).is_err());
        let blank = thought(1, 1, "   ");
        assert!(log.think(blank).is_err());
        assert!(log.history().is_empty());
    }
}
