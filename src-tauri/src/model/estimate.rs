//! Heuristic context-composition estimate (ADR-0164 Decision 4 follow-up,
//! #1837): a fixed char-to-token rule answers "what fills the window" for the
//! built-in loop's assembled request. It is an ESTIMATE only -- never billing
//! evidence (ADR-0129) and never reconciled against the provider-measured
//! header reading (ADR-0164 Decision 4): the rule counts characters, so it
//! systematically under-estimates CJK text and code. Every surface that shows
//! these figures carries the `~` prefix and uses them for proportions only.
//!
//! The estimate is taken off the ACTUAL assembled request ([`ToolTurnRequest`],
//! after windowing and every tool-table extension), not the full thread.
//! That sample is the TURN-OPENING request: later round-trips of the same
//! turn re-send the accumulated history (the full-resend semantics), and
//! their additions reach the provider-measured numerator but never these
//! buckets -- the composition rides the turn-opening sample by design
//! (the stream exposes no per-roundtrip history to re-estimate), so long
//! tool turns read a stale, messages-understated ratio.

use crate::provider::tool_calling::{
    ThinkingBlock, ToolDefinition, ToolTurnMessage, ToolTurnRequest,
};

use super::OccupancyBreakdown;

/// Fixed characters-per-token denominator. English prose averages roughly
/// four characters per token; CJK and code run denser, hence the documented
/// systematic under-estimate.
const CHARS_PER_TOKEN: usize = 4;

/// Estimate tokens for a character count: ceil(chars / 4), zero for empty.
pub(crate) fn estimate_tokens(chars: usize) -> u64 {
    (chars as u64).div_ceil(CHARS_PER_TOKEN as u64)
}

/// Estimate the three composition buckets of one assembled tool turn:
/// system prompt, tool definitions (name + description + JSON schema), and
/// the windowed conversation messages (text, tool calls, thinking, results).
///
/// Character counts only -- no tokenizer, no per-role framing overhead. The
/// buckets are independent estimates, so their sum need not equal the
/// provider-measured numerator; the dialog shows them for ratio semantics.
pub(crate) fn breakdown(request: &ToolTurnRequest) -> OccupancyBreakdown {
    OccupancyBreakdown {
        system_tokens: estimate_tokens(request.system.chars().count()),
        tools_tokens: estimate_tokens(request.tools.iter().map(tool_chars).sum::<usize>()),
        message_tokens: estimate_tokens(request.messages.iter().map(message_chars).sum::<usize>()),
    }
}

fn tool_chars(tool: &ToolDefinition) -> usize {
    tool.name.chars().count()
        + tool.description.chars().count()
        + tool.input_schema.to_string().chars().count()
}

fn message_chars(message: &ToolTurnMessage) -> usize {
    match message {
        ToolTurnMessage::User { content } => content.chars().count(),
        ToolTurnMessage::Assistant {
            text,
            tool_calls,
            thinking,
        } => {
            text.as_deref().map_or(0, |t| t.chars().count())
                + tool_calls
                    .iter()
                    .map(|call| {
                        call.id.chars().count()
                            + call.name.chars().count()
                            + call.input.to_string().chars().count()
                    })
                    .sum::<usize>()
                + thinking.iter().map(thinking_chars).sum::<usize>()
        }
        ToolTurnMessage::ToolResult {
            tool_use_id,
            content,
            ..
        } => tool_use_id.chars().count() + content.chars().count(),
    }
}

fn thinking_chars(block: &ThinkingBlock) -> usize {
    match block {
        ThinkingBlock::Thinking { thinking, .. } => thinking.chars().count(),
        ThinkingBlock::Redacted { data } => data.chars().count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::tool_calling::{ToolResult, ToolUse};
    use serde_json::json;

    fn request(
        system: &str,
        tools: Vec<ToolDefinition>,
        messages: Vec<ToolTurnMessage>,
    ) -> ToolTurnRequest {
        ToolTurnRequest {
            system: system.to_string(),
            messages,
            tools,
            max_tokens: 4096,
            thought_level: None,
        }
    }

    fn tool(name: &str, description: &str) -> ToolDefinition {
        ToolDefinition {
            name: name.to_string(),
            description: description.to_string(),
            input_schema: json!({}),
        }
    }

    #[test]
    fn estimate_tokens_rounds_up_by_four_chars_and_zero_for_empty() {
        assert_eq!(estimate_tokens(0), 0);
        assert_eq!(estimate_tokens(1), 1);
        assert_eq!(estimate_tokens(4), 1);
        assert_eq!(estimate_tokens(5), 2);
        assert_eq!(estimate_tokens(8), 2);
    }

    #[test]
    fn breakdown_separates_system_tools_and_messages() {
        let req = request(
            "abcd",                                   // 4 chars -> 1 token
            vec![tool("x", "")],                      // "x" + "" + "{}" = 3 chars -> 1
            vec![ToolTurnMessage::user("123456789")], // 9 chars -> 3
        );
        assert_eq!(
            breakdown(&req),
            OccupancyBreakdown {
                system_tokens: 1,
                tools_tokens: 1,
                message_tokens: 3,
            }
        );
    }

    #[test]
    fn breakdown_counts_tool_calls_thinking_and_tool_results() {
        let req = request(
            "",
            vec![tool("tool", "desc")], // 4 + 3 + 2 = 9 -> 3
            vec![
                ToolTurnMessage::Assistant {
                    text: Some("abcd".into()), // 4
                    tool_calls: vec![ToolUse {
                        id: "id".into(),         // 2
                        name: "fn".into(),       // 2
                        input: json!({"k":"v"}), // 9 chars
                    }],
                    thinking: vec![ThinkingBlock::Thinking {
                        thinking: "12345678".into(), // 8
                        signature: "ignored".into(),
                    }],
                },
                ToolTurnMessage::tool_result(ToolResult {
                    tool_use_id: "id".into(), // 2
                    content: "result".into(), // 6
                    is_error: false,
                }),
            ],
        );
        // messages: (4 + 2 + 2 + 9 + 8) + (2 + 6) = 33 -> ceil(33/4)=9
        assert_eq!(breakdown(&req).message_tokens, 9);
        assert_eq!(breakdown(&req).tools_tokens, 3);
    }
}
