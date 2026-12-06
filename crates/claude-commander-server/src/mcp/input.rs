//! The MCP `create_session` tool's own rule for its launch prompt.
//!
//! MCP input policy, not a wire contract: no route or client applies it, so
//! it lives here rather than in `claude_commander_protocol`. It builds on the
//! protocol's message rules ([`normalize_message`]), which the message route
//! and the remote client share. The session title's rule is a wire contract
//! — `POST /api/sessions` enforces it too — so it is
//! `claude_commander_protocol::title`'s.

use claude_commander_protocol::message::{MessageRejection, normalize_message};

/// Why a launch prompt was refused. Its `Display` is a sentence to say back
/// to the sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptRejection {
    /// It breaks a message rule ([`normalize_message`]).
    Message(MessageRejection),
    /// It starts with `-`, which the agent could read as a command-line
    /// option.
    LeadingDash,
}

impl std::fmt::Display for PromptRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Message(rejection) => rejection.fmt(f),
            Self::LeadingDash => f.write_str(
                "The prompt starts with \"-\", which the agent could read as a command-line option. Reword it so it starts with a word.",
            ),
        }
    }
}

/// The launch prompt to use for `raw` (`create_session`'s initial prompt), or
/// why it is refused: [`normalize_message`]'s rules, and not starting with
/// `-`.
///
/// The launch line already puts `--` before the prompt, so no supported
/// agent reads it as an option; this is the second guard. It is not a
/// message rule because a message is typed into a running agent's composer,
/// where "- item one" is just text.
pub fn normalize_prompt(raw: &str) -> Result<String, PromptRejection> {
    let text = normalize_message(raw).map_err(PromptRejection::Message)?;
    if text.starts_with('-') {
        return Err(PromptRejection::LeadingDash);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A launch prompt is a command-line argument, so one starting with `-`
    /// is refused as one an agent could read as an option. A message is typed
    /// into a running agent's composer, where a leading dash is just text.
    #[test]
    fn a_prompt_may_not_start_with_a_dash() {
        for raw in ["--dangerously-skip-permissions", "  -p hi", "-"] {
            assert_eq!(
                normalize_prompt(raw),
                Err(PromptRejection::LeadingDash),
                "{raw:?}"
            );
        }
        assert_eq!(normalize_message("- item one").unwrap(), "- item one");
        assert_eq!(
            normalize_prompt("fix it:\n- a\n- b").unwrap(),
            "fix it:\n- a\n- b"
        );
        assert_eq!(
            normalize_prompt("/clear"),
            Err(PromptRejection::Message(MessageRejection::InputMode {
                prefix: '/'
            }))
        );
        assert!(
            PromptRejection::LeadingDash
                .to_string()
                .contains("command-line option")
        );
        // A message rule's refusal reads as the message rule's.
        assert_eq!(
            PromptRejection::Message(MessageRejection::Empty).to_string(),
            MessageRejection::Empty.to_string()
        );
    }
}
