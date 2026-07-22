//! Stream-JSON parsers for the agent CLIs.
//!
//! Each backend speaks a different NDJSON dialect. A line either produces
//! [`StreamEvent`]s, is deliberately dropped (an empty `Vec`), or fails to
//! parse (`Err`) — in which case the caller emits the raw line as agent text.
//!
//! The *dropped* set matters as much as the parsed one: Claude emits both
//! incremental `content_block_delta`s and a final full `assistant` message, so
//! dropping the latter's text is what stops every reply appearing twice. Its
//! `tool_use` blocks are kept, though — they are the only place the CLI
//! reports a tool call's complete input.

use serde_json::Value;

use crate::state::{LogKind, INLINE_STREAM_META};
use crate::ui::text::trim_ascii_ws;

/// Separator between a tool name and its detail: space, EM DASH, space.
const TOOL_DETAIL_SEPARATOR: &str = " — ";
const TOOL_NAME_MAX_BYTES: usize = 80;
const TOOL_VALUE_MAX_BYTES: usize = 160;
const ELLIPSIS: &str = "…";

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct StreamEvent {
    pub kind: LogKind,
    pub text: String,
    pub meta: String,
}

impl StreamEvent {
    fn new(kind: LogKind, text: impl Into<String>, meta: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            meta: meta.into(),
        }
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("not a json object")]
    NotAnObject,
    #[error("no type field")]
    NoType,
    #[error("type field is not a string")]
    BadType,
}

/// Which dialect a backend's stdout is speaking.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StructuredMode {
    None,
    Claude,
    Codex,
    Generic,
}

pub fn parse_stream_json(mode: StructuredMode, line: &str) -> Result<Vec<StreamEvent>, ParseError> {
    let value: Value = serde_json::from_str(line).map_err(|_| ParseError::NotAnObject)?;
    let root = value.as_object().ok_or(ParseError::NotAnObject)?;
    match mode {
        StructuredMode::Claude => parse_claude(&value, root),
        StructuredMode::Codex => Ok(parse_codex(&value, root)?.into_iter().collect()),
        StructuredMode::Generic => Ok(parse_generic(&value, root)?.into_iter().collect()),
        StructuredMode::None => Err(ParseError::NoType),
    }
}

type Object = serde_json::Map<String, Value>;

fn type_of(root: &Object) -> Result<&str, ParseError> {
    match root.get("type") {
        None => Err(ParseError::NoType),
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(ParseError::BadType),
    }
}

// ─── Claude ───────────────────────────────────────────────────────────────

fn parse_claude(value: &Value, root: &Object) -> Result<Vec<StreamEvent>, ParseError> {
    let ty = type_of(root)?;

    // Modern claude CLIs (2.x) wrap every raw API event in an envelope:
    // `{"type":"stream_event","event":{...}}`. Unwrap and parse the inner
    // event; without this the whole stream renders as nothing.
    if ty == "stream_event" {
        let Some(event) = root.get("event") else {
            return Ok(Vec::new());
        };
        let Some(inner) = event.as_object() else {
            return Ok(Vec::new());
        };
        return parse_claude(event, inner);
    }

    // Incremental text. `thinking_delta` and `input_json_delta` are dropped.
    if ty == "content_block_delta" {
        let Some(delta) = root.get("delta").and_then(Value::as_object) else {
            return Ok(Vec::new());
        };
        if delta.get("type").and_then(Value::as_str) != Some("text_delta") {
            return Ok(Vec::new());
        }
        return Ok(match delta.get("text").and_then(Value::as_str) {
            Some(t) if !t.is_empty() => {
                vec![StreamEvent::new(LogKind::Agent, t, INLINE_STREAM_META)]
            }
            _ => Vec::new(),
        });
    }

    if ty == "thinking" || ty == "reasoning" {
        let text = extract_text(value).unwrap_or_default();
        return Ok(if text.is_empty() {
            Vec::new()
        } else {
            vec![StreamEvent::new(LogKind::Reasoning, text, ty)]
        });
    }

    if ty == "content_block_start" {
        let Some(block) = root.get("content_block") else {
            return Ok(Vec::new());
        };
        if block.get("type").and_then(Value::as_str) == Some("tool_use") {
            // Modern CLIs open tool blocks with an empty `input` and stream
            // the real arguments as `input_json_delta`s; the complete call is
            // reported by the later `assistant` event, so an inputless start
            // is dropped instead of rendering as a bare tool name.
            if tool_input_is_empty(block) {
                return Ok(Vec::new());
            }
            return Ok(make_tool_event(block, "tool_use").into_iter().collect());
        }
        return Ok(Vec::new());
    }

    if ty.starts_with("tool_") || ty == "tool_use" || ty == "tool_result" {
        return Ok(make_tool_event(value, ty).into_iter().collect());
    }

    // The full message duplicates the streamed text deltas, so its text is
    // dropped — but its `tool_use` blocks are the only place the CLI reports
    // complete tool input, so those become tool entries.
    if matches!(ty, "assistant" | "message") {
        return Ok(message_tool_events(root));
    }

    // Envelope and lifecycle events; dropping `result` is why token usage is
    // currently lost.
    if matches!(
        ty,
        "message_start" | "message_stop" | "content_block_stop" | "result" | "system" | "init"
    ) {
        return Ok(Vec::new());
    }

    let text = extract_text(value).unwrap_or_default();
    Ok(if text.is_empty() {
        Vec::new()
    } else {
        vec![StreamEvent::new(LogKind::Agent, text, ty)]
    })
}

/// Tool summaries for every `tool_use` block of a full `assistant` message.
fn message_tool_events(root: &Object) -> Vec<StreamEvent> {
    let Some(blocks) = root
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
        .filter_map(|b| make_tool_event(b, "tool_use"))
        .collect()
}

/// Is a `tool_use` block's `input` still empty (missing, `null`, `{}`, `""`)?
fn tool_input_is_empty(block: &Value) -> bool {
    match block.get("input") {
        None | Some(Value::Null) => true,
        Some(Value::Object(map)) => map.is_empty(),
        Some(Value::String(s)) => trim_ascii_ws(s).is_empty(),
        Some(_) => false,
    }
}

// ─── Codex ────────────────────────────────────────────────────────────────

fn parse_codex(value: &Value, root: &Object) -> Result<Option<StreamEvent>, ParseError> {
    // Dialect A: JSON-RPC style notifications.
    if let Some(method) = root.get("method") {
        let method = method.as_str().ok_or(ParseError::BadType)?;
        return Ok(parse_codex_method(method, root.get("params")));
    }

    // Dialect B: `{ msg: { type, ... } }`.
    if let Some(msg) = root.get("msg") {
        let msg_obj = msg.as_object().ok_or(ParseError::BadType)?;
        return parse_codex_msg(msg, msg_obj);
    }

    // Dialect C: a bare `type`.
    if let Some(ty) = root.get("type") {
        let ty = ty.as_str().ok_or(ParseError::BadType)?;
        if ty == "TurnComplete" {
            return Ok(None);
        }
        let text = extract_text(value).unwrap_or_default();
        return Ok(if text.is_empty() {
            None
        } else {
            Some(StreamEvent::new(LogKind::Agent, text, ty))
        });
    }

    Err(ParseError::NoType)
}

fn parse_codex_method(method: &str, params: Option<&Value>) -> Option<StreamEvent> {
    if method == "item/agentMessage/delta" {
        let params = params?.as_object()?;
        let delta = params.get("delta")?.as_str()?;
        if delta.is_empty() {
            return None;
        }
        return Some(StreamEvent::new(LogKind::Agent, delta, INLINE_STREAM_META));
    }
    // Every other method — including the turn/item lifecycle — is dropped.
    None
}

fn parse_codex_msg(msg: &Value, msg_obj: &Object) -> Result<Option<StreamEvent>, ParseError> {
    let ty = type_of(msg_obj)?;
    if ty == "turn_complete" {
        return Ok(None);
    }
    if ty == "text" {
        return Ok(match msg_obj.get("content").and_then(Value::as_str) {
            Some(c) if !c.is_empty() => {
                Some(StreamEvent::new(LogKind::Agent, c, INLINE_STREAM_META))
            }
            _ => None,
        });
    }
    let text = extract_text(msg).unwrap_or_default();
    Ok(if text.is_empty() {
        None
    } else {
        Some(StreamEvent::new(LogKind::Agent, text, ty))
    })
}

// ─── Generic (opencode, pi) ───────────────────────────────────────────────

fn parse_generic(value: &Value, root: &Object) -> Result<Option<StreamEvent>, ParseError> {
    let ty = type_of(root)?;

    if matches!(ty, "result" | "end" | "turn_end" | "agent_end") {
        return Ok(None);
    }

    let kind = if matches!(ty, "assistant" | "text" | "message" | "message_update") {
        LogKind::Agent
    } else if matches!(ty, "thinking" | "reasoning") {
        LogKind::Reasoning
    } else if ty.starts_with("tool_") || ty == "tool_use" || ty == "tool_result" {
        LogKind::Tool
    } else {
        LogKind::Agent
    };

    let meta = if ty == "message_update" {
        INLINE_STREAM_META
    } else {
        ty
    };

    if kind == LogKind::Tool {
        return Ok(make_tool_event(value, meta));
    }
    let text = extract_text(value).unwrap_or_default();
    Ok(if text.is_empty() {
        None
    } else {
        Some(StreamEvent::new(kind, text, meta))
    })
}

// ─── Tool summaries ───────────────────────────────────────────────────────

fn make_tool_event(root: &Value, meta: &str) -> Option<StreamEvent> {
    let summary = tool_summary(root);
    if !summary.is_empty() {
        return Some(StreamEvent::new(LogKind::Tool, summary, meta));
    }
    let text = extract_text(root).unwrap_or_default();
    if text.is_empty() {
        None
    } else {
        Some(StreamEvent::new(LogKind::Tool, text, meta))
    }
}

/// Render a tool call as `"<name> — <detail>"`.
fn tool_summary(root: &Value) -> String {
    let mut out = String::new();
    let obj = match root.as_object() {
        Some(o) => o,
        None => return out,
    };

    for key in ["tool_name", "toolName", "name", "command"] {
        if let Some(name) = obj.get(key).and_then(Value::as_str) {
            if !name.is_empty() {
                append_collapsed_excerpt(&mut out, name, TOOL_NAME_MAX_BYTES);
                break;
            }
        }
    }

    for key in ["input", "arguments", "args", "parameters", "params"] {
        if let Some(v) = obj.get(key) {
            if append_tool_value_excerpt(&mut out, v) {
                return out;
            }
        }
    }
    for key in [
        "content", "output", "stdout", "stderr", "result", "message", "text",
    ] {
        if let Some(v) = obj.get(key) {
            if append_tool_value_excerpt(&mut out, v) {
                return out;
            }
        }
    }
    out
}

fn append_tool_value_excerpt(out: &mut String, value: &Value) -> bool {
    match value {
        Value::String(s) => append_tool_string_excerpt(out, s),
        Value::Object(map) => {
            if map.is_empty() {
                return false;
            }
            for key in [
                "command",
                "path",
                "file_path",
                "pattern",
                "query",
                "description",
                "text",
                "content",
                "output",
                "stdout",
                "stderr",
                "result",
            ] {
                if let Some(v) = map.get(key) {
                    if append_tool_value_excerpt(out, v) {
                        return true;
                    }
                }
            }
            // Nothing recognizable inside: show the object itself.
            append_tool_string_excerpt(out, &value.to_string())
        }
        Value::Array(items) => {
            if items.is_empty() {
                return false;
            }
            items.iter().any(|item| append_tool_value_excerpt(out, item))
        }
        Value::Null => false,
        other => append_tool_string_excerpt(out, &other.to_string()),
    }
}

fn append_tool_string_excerpt(out: &mut String, text: &str) -> bool {
    let trimmed = trim_ascii_ws(text);
    if trimmed.is_empty() {
        return false;
    }
    // Skip a detail identical to the name already rendered.
    if out == trimmed {
        return false;
    }
    if !out.is_empty() {
        out.push_str(TOOL_DETAIL_SEPARATOR);
    }
    append_collapsed_excerpt(out, trimmed, TOOL_VALUE_MAX_BYTES);
    true
}

/// Append `text` with whitespace runs collapsed to single spaces, capped at
/// `max_bytes` *written by this call*, with an ellipsis when truncated.
///
/// The Zig version truncated on a raw byte index and could split a UTF-8
/// sequence; this respects char boundaries while keeping the same budget.
fn append_collapsed_excerpt(out: &mut String, text: &str, max_bytes: usize) {
    let mut written = 0usize;
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_ascii_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if written + 1 > max_bytes {
                break;
            }
            out.push(' ');
            written += 1;
            pending_space = false;
        }
        let len = ch.len_utf8();
        if written + len > max_bytes {
            break;
        }
        out.push(ch);
        written += len;
    }
    if text.len() > max_bytes && !out.is_empty() {
        out.push_str(ELLIPSIS);
    }
}

// ─── Text extraction ──────────────────────────────────────────────────────

/// Pull display text out of an event, trying the shapes the backends use.
fn extract_text(value: &Value) -> Option<String> {
    let obj = value.as_object()?;

    if let Some(s) = obj.get("text").and_then(Value::as_str) {
        return Some(s.to_string());
    }
    if let Some(s) = obj.get("content").and_then(Value::as_str) {
        return Some(s.to_string());
    }
    if let Some(delta) = obj.get("delta") {
        if let Some(s) = delta.as_str() {
            return Some(s.to_string());
        }
        if let Some(s) = delta.get("text").and_then(Value::as_str) {
            return Some(s.to_string());
        }
    }
    if let Some(ev) = obj.get("assistantMessageEvent") {
        if let Some(s) = ev.get("delta").and_then(Value::as_str) {
            return Some(s.to_string());
        }
        if let Some(s) = ev.get("text").and_then(Value::as_str) {
            return Some(s.to_string());
        }
    }
    if let Some(msg) = obj.get("message") {
        if let Some(s) = msg.get("content").and_then(Value::as_str) {
            return Some(s.to_string());
        }
    }
    for key in ["toolName", "tool_name", "name", "command"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            return Some(s.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claude_all(line: &str) -> Vec<StreamEvent> {
        parse_stream_json(StructuredMode::Claude, line).unwrap()
    }
    fn claude(line: &str) -> Option<StreamEvent> {
        claude_all(line).into_iter().next()
    }
    fn codex(line: &str) -> Option<StreamEvent> {
        parse_stream_json(StructuredMode::Codex, line)
            .unwrap()
            .into_iter()
            .next()
    }
    fn generic(line: &str) -> Option<StreamEvent> {
        parse_stream_json(StructuredMode::Generic, line)
            .unwrap()
            .into_iter()
            .next()
    }

    #[test]
    fn claude_text_deltas_become_stream_chunks() {
        let e = claude(r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello"}}"#)
            .unwrap();
        assert_eq!(e.kind, LogKind::Agent);
        assert_eq!(e.text, "Hello");
        assert_eq!(e.meta, INLINE_STREAM_META);
    }

    #[test]
    fn claude_stream_event_envelopes_are_unwrapped() {
        // The modern (claude 2.x) wire format: every raw API event arrives
        // inside `{"type":"stream_event","event":{...}}`.
        let e = claude(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hi"}},"session_id":"x"}"#,
        )
        .unwrap();
        assert_eq!(e.kind, LogKind::Agent);
        assert_eq!(e.text, "Hi");
        assert_eq!(e.meta, INLINE_STREAM_META);

        // Wrapped lifecycle events are still dropped.
        for inner in ["message_start", "message_stop", "content_block_stop"] {
            let line = format!(r#"{{"type":"stream_event","event":{{"type":"{inner}"}}}}"#);
            assert!(claude(&line).is_none(), "should drop wrapped {inner}");
        }
        // A wrapped tool_use start still becomes a tool summary.
        let e = claude(
            r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","name":"Read","input":{"path":"a.rs"}}}}"#,
        )
        .unwrap();
        assert_eq!(e.kind, LogKind::Tool);
        assert_eq!(e.text, "Read — a.rs");

        // Envelopes with a missing or malformed inner event are dropped, not
        // passed through as raw JSON noise.
        assert!(claude(r#"{"type":"stream_event"}"#).is_none());
        assert!(claude(r#"{"type":"stream_event","event":"weird"}"#).is_none());
    }

    #[test]
    fn claude_message_delta_carries_no_text_and_is_dropped() {
        assert!(claude(
            r#"{"type":"stream_event","event":{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":5}}}"#
        )
        .is_none());
    }

    #[test]
    fn claude_non_text_deltas_are_dropped() {
        assert!(claude(
            r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hm"}}"#
        )
        .is_none());
        assert!(claude(
            r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"{"}}"#
        )
        .is_none());
    }

    #[test]
    fn claude_tool_use_is_summarized_with_an_input_excerpt() {
        let e = claude(
            r#"{"type":"content_block_start","content_block":{"type":"tool_use","name":"Read","input":{"path":"src/main.zig"}}}"#,
        )
        .unwrap();
        assert_eq!(e.kind, LogKind::Tool);
        assert_eq!(e.text, "Read — src/main.zig");
        assert_eq!(e.meta, "tool_use");
    }

    #[test]
    fn claude_inputless_tool_start_waits_for_the_full_message() {
        // Modern CLIs open tool blocks with `input: {}` and stream the real
        // arguments as `input_json_delta`s, so the start alone must not render
        // as a bare tool name — the `assistant` event carries the details.
        for line in [
            r#"{"type":"content_block_start","content_block":{"type":"tool_use","name":"Bash","input":{}}}"#,
            r#"{"type":"content_block_start","content_block":{"type":"tool_use","name":"Bash"}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","name":"Bash","input":{}}}}"#,
        ] {
            assert!(claude(line).is_none(), "should drop {line}");
        }
    }

    #[test]
    fn claude_assistant_message_reports_tool_calls_with_full_input() {
        let events = claude_all(
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"On it."},{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}},{"type":"tool_use","name":"Read","input":{"file_path":"src/main.rs"}}]}}"#,
        );
        // The text block is dropped (it duplicates the streamed deltas); both
        // tool calls surface with their arguments.
        let texts: Vec<&str> = events.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, vec!["Bash — cargo test", "Read — src/main.rs"]);
        assert!(events
            .iter()
            .all(|e| e.kind == LogKind::Tool && e.meta == "tool_use"));
    }

    #[test]
    fn claude_envelope_events_are_dropped_so_replies_do_not_duplicate() {
        for line in [
            r#"{"type":"assistant","message":{"content":"full reply"}}"#,
            r#"{"type":"message_start"}"#,
            r#"{"type":"message_stop"}"#,
            r#"{"type":"content_block_stop"}"#,
            r#"{"type":"result","usage":{"input_tokens":5}}"#,
            r#"{"type":"system"}"#,
            r#"{"type":"init"}"#,
        ] {
            assert!(claude(line).is_none(), "should drop {line}");
        }
    }

    #[test]
    fn claude_thinking_becomes_reasoning() {
        let e = claude(r#"{"type":"thinking","text":"weighing options"}"#).unwrap();
        assert_eq!(e.kind, LogKind::Reasoning);
        assert_eq!(e.text, "weighing options");
        assert_eq!(e.meta, "thinking");
    }

    #[test]
    fn codex_delta_notifications_stream() {
        let e = codex(r#"{"method":"item/agentMessage/delta","params":{"itemId":"msg_1","delta":"Running"}}"#)
            .unwrap();
        assert_eq!(e.kind, LogKind::Agent);
        assert_eq!(e.text, "Running");
        assert_eq!(e.meta, INLINE_STREAM_META);
    }

    #[test]
    fn codex_lifecycle_methods_are_dropped() {
        for m in ["turn/completed", "item/completed", "turn/started", "item/started", "anything/else"] {
            let line = format!(r#"{{"method":"{m}","params":{{}}}}"#);
            assert!(codex(&line).is_none(), "should drop {m}");
        }
    }

    #[test]
    fn codex_msg_dialect_handles_text_and_fallback() {
        let e = codex(r#"{"msg":{"type":"text","content":"hi"}}"#).unwrap();
        assert_eq!(e.text, "hi");
        assert_eq!(e.meta, INLINE_STREAM_META);

        assert!(codex(r#"{"msg":{"type":"turn_complete"}}"#).is_none());

        let e = codex(r#"{"msg":{"type":"note","text":"see this"}}"#).unwrap();
        assert_eq!(e.text, "see this");
        assert_eq!(e.meta, "note");
    }

    #[test]
    fn codex_bare_type_dialect() {
        assert!(codex(r#"{"type":"TurnComplete"}"#).is_none());
        let e = codex(r#"{"type":"note","text":"x"}"#).unwrap();
        assert_eq!(e.text, "x");
        assert_eq!(e.meta, "note");
    }

    #[test]
    fn codex_without_a_recognizable_shape_is_an_error() {
        assert_eq!(
            parse_stream_json(StructuredMode::Codex, r#"{"other":1}"#),
            Err(ParseError::NoType)
        );
    }

    #[test]
    fn generic_pi_and_opencode_tool_events() {
        let e = generic(r#"{"type":"tool_execution_start","tool_name":"read"}"#).unwrap();
        assert_eq!(e.kind, LogKind::Tool);
        assert_eq!(e.text, "read");
        assert_eq!(e.meta, "tool_execution_start");

        let e = generic(
            r#"{"type":"tool_execution_start","tool_name":"bash","input":{"command":"pwd"}}"#,
        )
        .unwrap();
        assert_eq!(e.text, "bash — pwd");

        let e = generic(r#"{"type":"message_update","content":"hello"}"#).unwrap();
        assert_eq!(e.kind, LogKind::Agent);
        assert_eq!(e.text, "hello");
        assert_eq!(e.meta, INLINE_STREAM_META);
    }

    #[test]
    fn generic_terminal_events_are_dropped() {
        for ty in ["result", "end", "turn_end", "agent_end"] {
            let line = format!(r#"{{"type":"{ty}","text":"x"}}"#);
            assert!(generic(&line).is_none(), "should drop {ty}");
        }
    }

    #[test]
    fn malformed_lines_report_an_error_so_the_caller_can_pass_them_through() {
        assert_eq!(
            parse_stream_json(StructuredMode::Claude, "not json"),
            Err(ParseError::NotAnObject)
        );
        assert_eq!(
            parse_stream_json(StructuredMode::Claude, "[1,2]"),
            Err(ParseError::NotAnObject)
        );
        assert_eq!(
            parse_stream_json(StructuredMode::Claude, r#"{"a":1}"#),
            Err(ParseError::NoType)
        );
        assert_eq!(
            parse_stream_json(StructuredMode::Claude, r#"{"type":5}"#),
            Err(ParseError::BadType)
        );
    }

    #[test]
    fn tool_summary_dedupes_a_detail_equal_to_the_name() {
        let e = generic(r#"{"type":"tool_x","tool_name":"read","input":"read"}"#).unwrap();
        assert_eq!(e.text, "read");
    }

    #[test]
    fn tool_summary_collapses_whitespace() {
        let e = generic(
            r#"{"type":"tool_x","tool_name":"bash","input":{"command":"echo   a\n\n  b"}}"#,
        )
        .unwrap();
        assert_eq!(e.text, "bash — echo a b");
    }

    #[test]
    fn tool_summary_falls_back_to_serializing_an_unrecognized_object() {
        let e = generic(r#"{"type":"tool_x","tool_name":"odd","input":{"zzz":1}}"#).unwrap();
        assert_eq!(e.text, "odd — {\"zzz\":1}");
    }

    #[test]
    fn tool_summary_truncation_never_splits_a_character() {
        let long = "é".repeat(200);
        let line = format!(
            r#"{{"type":"tool_x","tool_name":"n","input":{{"command":"{long}"}}}}"#
        );
        let e = generic(&line).unwrap();
        assert!(e.text.ends_with(ELLIPSIS));
        // Valid UTF-8 by construction; the assertion is that we got here at all.
        assert!(e.text.chars().count() > 1);
    }

    #[test]
    fn extract_text_probe_order() {
        let v: Value = serde_json::from_str(r#"{"text":"a","content":"b"}"#).unwrap();
        assert_eq!(extract_text(&v).as_deref(), Some("a"));

        let v: Value = serde_json::from_str(r#"{"delta":{"text":"d"}}"#).unwrap();
        assert_eq!(extract_text(&v).as_deref(), Some("d"));

        let v: Value = serde_json::from_str(r#"{"message":{"content":"m"}}"#).unwrap();
        assert_eq!(extract_text(&v).as_deref(), Some("m"));

        let v: Value =
            serde_json::from_str(r#"{"assistantMessageEvent":{"delta":"ame"}}"#).unwrap();
        assert_eq!(extract_text(&v).as_deref(), Some("ame"));

        let v: Value = serde_json::from_str(r#"{"nothing":1}"#).unwrap();
        assert_eq!(extract_text(&v), None);
    }
}
