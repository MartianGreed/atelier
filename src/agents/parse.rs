//! Stream-JSON parsers for the agent CLIs.
//!
//! Each backend speaks a different NDJSON dialect. A line either produces an
//! [`Outcome`], is deliberately dropped (an empty `Outcome`), or fails to parse
//! (`Err`) — in which case the caller emits the raw line as agent text.
//!
//! The *dropped* set matters as much as the parsed one: Claude emits both
//! incremental `content_block_delta`s and a final full `assistant` message, so
//! dropping the latter's text is what stops every reply appearing twice. Its
//! `tool_use` blocks are kept, though — they are the only place the CLI
//! reports a tool call's complete input.
//!
//! # Chain of responsibility
//!
//! Each dialect is a chain of [`LineHandler`]s. A handler either declines the
//! line (`None`, pass to the next link) or claims it — and a claim can be an
//! empty [`Outcome`], which is how "recognized, deliberately dropped" is
//! spelled. The last link in every chain is total: it either produces a
//! fallback event or reports why the line was unusable, so a line that no
//! handler wants still ends as `Err` and reaches the user as raw text.
//!
//! Handler order is behavior, not style. Moving a link past one that claims a
//! superset of its lines silently disables it.
//!
//! # Facts
//!
//! Besides display events, a line can carry [`TurnFact`]s — the backend's own
//! session id and its token usage. Session ids are harvested *ambiently*
//! (see [`ambient_session_id`]) rather than by a chain link, because opencode
//! and claude stamp the id on every line, including lines whose text a handler
//! must still claim.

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
    /// A file-mutating tool call's raw input JSON, kept so the timeline can
    /// expand it into a code block or a diff. Empty for everything else —
    /// [`tool_summary`] deliberately keeps only a one-line excerpt.
    pub payload: String,
}

impl StreamEvent {
    fn new(kind: LogKind, text: impl Into<String>, meta: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            meta: meta.into(),
            payload: String::new(),
        }
    }

    fn with_payload(mut self, payload: String) -> Self {
        self.payload = payload;
        self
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

/// A non-textual fact a line carries about the turn.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum TurnFact {
    /// The backend's own id for this conversation, replayed on the next turn
    /// to continue it.
    SessionId(String),
    /// `cumulative` means the backend reports a running total for the whole
    /// conversation rather than this turn; it selects max-vs-add in the store.
    /// Every backend measured so far reports per-turn, so this is `false`.
    Usage { tokens: u64, cumulative: bool },
}

/// What a handler produces when it claims a line. Empty means "recognized,
/// deliberately dropped".
#[derive(Default, PartialEq, Eq, Debug)]
pub struct Outcome {
    pub events: Vec<StreamEvent>,
    pub facts: Vec<TurnFact>,
}

impl Outcome {
    fn dropped() -> Self {
        Self::default()
    }

    fn event(e: StreamEvent) -> Self {
        Self {
            events: vec![e],
            facts: Vec::new(),
        }
    }

    fn maybe_event(e: Option<StreamEvent>) -> Self {
        Self {
            events: e.into_iter().collect(),
            facts: Vec::new(),
        }
    }

    fn events(events: Vec<StreamEvent>) -> Self {
        Self {
            events,
            facts: Vec::new(),
        }
    }

    fn fact(f: TurnFact) -> Self {
        Self {
            events: Vec::new(),
            facts: vec![f],
        }
    }
}

type Object = serde_json::Map<String, Value>;

/// One line, pre-resolved for the chain.
pub struct LineCtx<'a> {
    /// The object the chain is reading — the inner event after an envelope
    /// unwrap, not necessarily the whole line.
    node: &'a Value,
    obj: &'a Object,
    /// `None` when `type` is absent *or* not a string; `ty_malformed`
    /// distinguishes the two so terminal handlers can report `NoType` vs
    /// `BadType` exactly as the hand-rolled parsers did.
    ty: Option<&'a str>,
    ty_malformed: bool,
}

impl<'a> LineCtx<'a> {
    fn new(node: &'a Value) -> Option<Self> {
        let obj = node.as_object()?;
        let raw = obj.get("type");
        Some(Self {
            node,
            obj,
            ty: raw.and_then(Value::as_str),
            ty_malformed: matches!(raw, Some(v) if !v.is_string()),
        })
    }

    fn is(&self, ty: &str) -> bool {
        self.ty == Some(ty)
    }

    fn is_any(&self, types: &[&str]) -> bool {
        self.ty.is_some_and(|t| types.contains(&t))
    }

    /// The error a terminal handler reports for a line it cannot type.
    fn type_error(&self) -> ParseError {
        if self.ty_malformed {
            ParseError::BadType
        } else {
            ParseError::NoType
        }
    }
}

/// `None` declines the line; `Some` claims it, successfully or not.
type Claim = Option<Result<Outcome, ParseError>>;

trait LineHandler: Sync {
    fn handle(&self, ctx: &LineCtx) -> Claim;
}

/// Walk a chain until a link claims the line. Reaching the end means every
/// link declined, which only happens if a chain's terminal link is not total.
fn run_chain(chain: &[&dyn LineHandler], ctx: &LineCtx) -> Result<Outcome, ParseError> {
    chain
        .iter()
        .find_map(|h| h.handle(ctx))
        .unwrap_or_else(|| Err(ctx.type_error()))
}

fn chain_for(mode: StructuredMode) -> Option<&'static [&'static dyn LineHandler]> {
    Some(match mode {
        StructuredMode::Claude => CLAUDE_CHAIN,
        StructuredMode::Codex => CODEX_CHAIN,
        StructuredMode::Generic => GENERIC_CHAIN,
        StructuredMode::None => return None,
    })
}

/// Display events only. The historical entry point; keeps every existing
/// caller and test working unchanged.
pub fn parse_stream_json(mode: StructuredMode, line: &str) -> Result<Vec<StreamEvent>, ParseError> {
    parse_stream_json_with_facts(mode, line).map(|o| o.events)
}

/// Display events plus the session id and usage the line carried.
pub fn parse_stream_json_with_facts(
    mode: StructuredMode,
    line: &str,
) -> Result<Outcome, ParseError> {
    let value: Value = serde_json::from_str(line).map_err(|_| ParseError::NotAnObject)?;
    let ctx = LineCtx::new(&value).ok_or(ParseError::NotAnObject)?;
    let chain = chain_for(mode).ok_or(ParseError::NoType)?;

    let mut outcome = run_chain(chain, &ctx)?;
    // Harvested outside the chain: claude and opencode stamp the id on every
    // line, including ones a handler must claim for their text.
    if let Some(id) = ambient_session_id(mode, &ctx) {
        outcome.facts.push(TurnFact::SessionId(id));
    }
    Ok(outcome)
}

/// The backend's conversation id, wherever this dialect puts it.
///
/// Verified against real captures: claude stamps `session_id` on every line,
/// codex reports `thread_id` once on `thread.started`, opencode stamps
/// `sessionID` on every line, and pi announces `id` on its opening
/// `{"type":"session"}` line.
fn ambient_session_id(mode: StructuredMode, ctx: &LineCtx) -> Option<String> {
    let key = match mode {
        StructuredMode::Claude => "session_id",
        StructuredMode::Codex => "thread_id",
        StructuredMode::Generic => {
            if ctx.is("session") {
                "id"
            } else {
                "sessionID"
            }
        }
        StructuredMode::None => return None,
    };
    let id = ctx.obj.get(key)?.as_str()?;
    (!id.is_empty()).then(|| id.to_string())
}

/// Sum the named counters, skipping any the backend omits.
fn sum_tokens(usage: &Value, keys: &[&str]) -> u64 {
    keys.iter()
        .filter_map(|k| usage.get(*k).and_then(Value::as_u64))
        .sum()
}

fn usage_fact(tokens: u64) -> Outcome {
    if tokens == 0 {
        return Outcome::dropped();
    }
    Outcome::fact(TurnFact::Usage {
        tokens,
        cumulative: false,
    })
}

fn type_of(root: &Object) -> Result<&str, ParseError> {
    match root.get("type") {
        None => Err(ParseError::NoType),
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(ParseError::BadType),
    }
}

// ─── Claude ───────────────────────────────────────────────────────────────

static CLAUDE_CHAIN: &[&dyn LineHandler] = &[
    &EnvelopeUnwrap,
    &TextDelta,
    &Thinking,
    &ToolBlockStart,
    &ToolEvent,
    &AssistantToolUse,
    &ClaudeUsage,
    &LifecycleDrop,
    &FallbackText,
];

/// Modern claude CLIs (2.x) wrap every raw API event in an envelope:
/// `{"type":"stream_event","event":{...}}`. Unwrap and re-enter the chain on
/// the inner event; without this the whole stream renders as nothing.
struct EnvelopeUnwrap;
impl LineHandler for EnvelopeUnwrap {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        if !ctx.is("stream_event") {
            return None;
        }
        let Some(event) = ctx.obj.get("event") else {
            return Some(Ok(Outcome::dropped()));
        };
        let Some(inner) = LineCtx::new(event) else {
            return Some(Ok(Outcome::dropped()));
        };
        Some(run_chain(CLAUDE_CHAIN, &inner))
    }
}

/// Incremental text. `thinking_delta` and `input_json_delta` are dropped.
struct TextDelta;
impl LineHandler for TextDelta {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        if !ctx.is("content_block_delta") {
            return None;
        }
        let Some(delta) = ctx.obj.get("delta").and_then(Value::as_object) else {
            return Some(Ok(Outcome::dropped()));
        };
        if delta.get("type").and_then(Value::as_str) != Some("text_delta") {
            return Some(Ok(Outcome::dropped()));
        }
        Some(Ok(match delta.get("text").and_then(Value::as_str) {
            Some(t) if !t.is_empty() => {
                Outcome::event(StreamEvent::new(LogKind::Agent, t, INLINE_STREAM_META))
            }
            _ => Outcome::dropped(),
        }))
    }
}

struct Thinking;
impl LineHandler for Thinking {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        let ty = ctx.ty?;
        if !matches!(ty, "thinking" | "reasoning") {
            return None;
        }
        let text = extract_text(ctx.node).unwrap_or_default();
        Some(Ok(if text.is_empty() {
            Outcome::dropped()
        } else {
            Outcome::event(StreamEvent::new(LogKind::Reasoning, text, ty))
        }))
    }
}

struct ToolBlockStart;
impl LineHandler for ToolBlockStart {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        if !ctx.is("content_block_start") {
            return None;
        }
        let Some(block) = ctx.obj.get("content_block") else {
            return Some(Ok(Outcome::dropped()));
        };
        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
            return Some(Ok(Outcome::dropped()));
        }
        // Modern CLIs open tool blocks with an empty `input` and stream the
        // real arguments as `input_json_delta`s; the complete call is reported
        // by the later `assistant` event, so an inputless start is dropped
        // instead of rendering as a bare tool name.
        if tool_input_is_empty(block) {
            return Some(Ok(Outcome::dropped()));
        }
        Some(Ok(Outcome::maybe_event(make_tool_event(block, "tool_use"))))
    }
}

struct ToolEvent;
impl LineHandler for ToolEvent {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        let ty = ctx.ty?;
        if !(ty.starts_with("tool_") || ty == "tool_use" || ty == "tool_result") {
            return None;
        }
        Some(Ok(Outcome::maybe_event(make_tool_event(ctx.node, ty))))
    }
}

/// The full message duplicates the streamed text deltas, so its text is
/// dropped — but its `tool_use` blocks are the only place the CLI reports
/// complete tool input, so those become tool entries.
struct AssistantToolUse;
impl LineHandler for AssistantToolUse {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        if !ctx.is_any(&["assistant", "message"]) {
            return None;
        }
        Some(Ok(Outcome::events(message_tool_events(ctx.obj))))
    }
}

/// The terminal `result` line. On a successful turn its text is a duplicate
/// summary, so it stays dropped; what it uniquely carries is the token usage.
///
/// When the turn *failed*, that text is the only account of why: an API refusal
/// ("Credit balance is too low") is reported here, with the process still
/// writing nothing to stderr, so dropping it leaves the user with a bare
/// "claude exited with code 1".
///
/// Claude's four counters are disjoint — cache reads are *not* included in
/// `input_tokens` — so they sum.
struct ClaudeUsage;
impl LineHandler for ClaudeUsage {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        if !ctx.is("result") {
            return None;
        }
        let mut outcome = match ctx.obj.get("usage") {
            Some(usage) => usage_fact(sum_tokens(
                usage,
                &[
                    "input_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                    "output_tokens",
                ],
            )),
            None => Outcome::dropped(),
        };
        if let Some(text) = result_error_text(ctx.obj) {
            outcome.events.push(StreamEvent::new(LogKind::Agent, text, "error"));
        }
        Some(Ok(outcome))
    }
}

/// The failure reason a `result` line carries, if it reports one.
///
/// `subtype` is an unreliable signal — a 400 still arrives as
/// `"subtype":"success"` — so `is_error` decides, with a numeric
/// `api_error_status` as the fallback. A *successful* turn carries
/// `"api_error_status": null`, so presence alone would mark every reply an
/// error; the status only counts when it is a real number.
fn result_error_text(root: &Object) -> Option<String> {
    let status = root.get("api_error_status").and_then(Value::as_u64);
    let failed = root.get("is_error").and_then(Value::as_bool).unwrap_or(false) || status.is_some();
    if !failed {
        return None;
    }
    let reason = root
        .get("result")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    Some(match (reason, status) {
        (Some(reason), Some(status)) => format!("{reason} (HTTP {status})"),
        (Some(reason), None) => reason.to_string(),
        (None, Some(status)) => format!("the API returned HTTP {status}"),
        (None, None) => "the turn ended in an error".to_string(),
    })
}

/// Envelope and lifecycle events, kept out of the timeline.
struct LifecycleDrop;
impl LineHandler for LifecycleDrop {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        ctx.is_any(&[
            "message_start",
            "message_stop",
            "content_block_stop",
            "system",
            "init",
        ])
        .then(|| Ok(Outcome::dropped()))
    }
}

/// Terminal link: anything still unclaimed becomes agent text, or reports why
/// it could not be typed.
struct FallbackText;
impl LineHandler for FallbackText {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        let Some(ty) = ctx.ty else {
            return Some(Err(ctx.type_error()));
        };
        let text = extract_text(ctx.node).unwrap_or_default();
        Some(Ok(if text.is_empty() {
            Outcome::dropped()
        } else {
            Outcome::event(StreamEvent::new(LogKind::Agent, text, ty))
        }))
    }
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

/// Codex speaks three dialects at once, so the chain is ordered by dialect:
/// JSON-RPC notifications, then `{msg:{…}}`, then a bare `type`.
static CODEX_CHAIN: &[&dyn LineHandler] = &[
    &JsonRpcDelta,
    &MsgEnvelope,
    &CodexUsage,
    &CodexBareType,
];

/// Dialect A: JSON-RPC style notifications.
struct JsonRpcDelta;
impl LineHandler for JsonRpcDelta {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        let method = ctx.obj.get("method")?;
        let Some(method) = method.as_str() else {
            return Some(Err(ParseError::BadType));
        };
        Some(Ok(Outcome::maybe_event(parse_codex_method(
            method,
            ctx.obj.get("params"),
        ))))
    }
}

/// Dialect B: `{ msg: { type, ... } }`.
struct MsgEnvelope;
impl LineHandler for MsgEnvelope {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        let msg = ctx.obj.get("msg")?;
        let Some(msg_obj) = msg.as_object() else {
            return Some(Err(ParseError::BadType));
        };
        Some(parse_codex_msg(msg, msg_obj).map(Outcome::maybe_event))
    }
}

/// `turn.completed` carries the turn's usage and no text.
///
/// Unlike claude, codex's `cached_input_tokens` is a *subset* of
/// `input_tokens`, so only input and output sum — adding the cache counters
/// would double-count.
struct CodexUsage;
impl LineHandler for CodexUsage {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        if !ctx.is("turn.completed") {
            return None;
        }
        let Some(usage) = ctx.obj.get("usage") else {
            return Some(Ok(Outcome::dropped()));
        };
        Some(Ok(usage_fact(sum_tokens(
            usage,
            &["input_tokens", "output_tokens"],
        ))))
    }
}

/// Dialect C, terminal: a bare `type`.
struct CodexBareType;
impl LineHandler for CodexBareType {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        if !ctx.obj.contains_key("type") {
            return Some(Err(ParseError::NoType));
        }
        let Some(ty) = ctx.ty else {
            return Some(Err(ParseError::BadType));
        };
        if ty == "TurnComplete" {
            return Some(Ok(Outcome::dropped()));
        }
        let text = extract_text(ctx.node).unwrap_or_default();
        Some(Ok(if text.is_empty() {
            Outcome::dropped()
        } else {
            Outcome::event(StreamEvent::new(LogKind::Agent, text, ty))
        }))
    }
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

/// opencode and pi.
///
/// `GenericUsage` must precede `TerminalDrop`: pi reports usage on `turn_end`,
/// which is in the terminal set, so behind the drop the fact would be lost.
static GENERIC_CHAIN: &[&dyn LineHandler] = &[&GenericUsage, &TerminalDrop, &GenericText];

/// pi reports the same usage three times — on the assistant `message_end`, on
/// `turn_end` and on `agent_end` — so exactly one of them may be read or the
/// turn is counted three times. `turn_end` fires once per turn and is the one
/// chosen; opencode reports on `step_finish`.
///
/// Both backends pre-total their counters, so the reported total is used
/// verbatim rather than summed.
struct GenericUsage;
impl LineHandler for GenericUsage {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        let tokens = if ctx.is("turn_end") {
            ctx.obj
                .get("message")
                .and_then(|m| m.get("usage"))
                .and_then(|u| u.get("totalTokens"))
                .and_then(Value::as_u64)
        } else if ctx.is("step_finish") {
            ctx.obj
                .get("part")
                .and_then(|p| p.get("tokens"))
                .and_then(|t| t.get("total"))
                .and_then(Value::as_u64)
        } else {
            return None;
        };
        // Claim `turn_end` either way — it is in the terminal set below and
        // must not reach the timeline whether or not usage was present.
        match tokens {
            Some(n) => Some(Ok(usage_fact(n))),
            None if ctx.is("turn_end") => Some(Ok(Outcome::dropped())),
            None => None,
        }
    }
}

struct TerminalDrop;
impl LineHandler for TerminalDrop {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        ctx.is_any(&["result", "end", "turn_end", "agent_end"])
            .then(|| Ok(Outcome::dropped()))
    }
}

/// Terminal link: map the event name to a log kind and render its text.
struct GenericText;
impl LineHandler for GenericText {
    fn handle(&self, ctx: &LineCtx) -> Claim {
        let Some(ty) = ctx.ty else {
            return Some(Err(ctx.type_error()));
        };

        let kind = if matches!(ty, "thinking" | "reasoning") {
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
            return Some(Ok(Outcome::maybe_event(make_tool_event(ctx.node, meta))));
        }
        let text = extract_text(ctx.node).unwrap_or_default();
        Some(Ok(if text.is_empty() {
            Outcome::dropped()
        } else {
            Outcome::event(StreamEvent::new(kind, text, meta))
        }))
    }
}

// ─── Tool summaries ───────────────────────────────────────────────────────

fn make_tool_event(root: &Value, meta: &str) -> Option<StreamEvent> {
    let payload = root.as_object().map(tool_payload).unwrap_or_default();
    let summary = tool_summary(root);
    if !summary.is_empty() {
        return Some(StreamEvent::new(LogKind::Tool, summary, meta).with_payload(payload));
    }
    let text = extract_text(root).unwrap_or_default();
    if text.is_empty() {
        None
    } else {
        Some(StreamEvent::new(LogKind::Tool, text, meta).with_payload(payload))
    }
}

/// The tool's name, by the key each backend spells it with.
fn tool_name_of(obj: &Object) -> Option<&str> {
    ["tool_name", "toolName", "name", "command"]
        .iter()
        .find_map(|k| {
            obj.get(*k)
                .and_then(Value::as_str)
                .filter(|n| !n.is_empty())
        })
}

/// The tool's argument object, by the key each backend spells it with.
fn tool_input_of(obj: &Object) -> Option<&Value> {
    ["input", "arguments", "args", "parameters", "params"]
        .iter()
        .find_map(|k| obj.get(*k))
}

/// Tools whose input is worth keeping whole, because the timeline can render it
/// as a code block or a diff. Everything else keeps only its summary line.
const MUTATING_TOOLS: &[&str] = &[
    "write",
    "write_file",
    "create_file",
    "edit",
    "edit_file",
    "multiedit",
    "multi_edit",
    "str_replace",
    "str_replace_editor",
    "notebookedit",
    "notebook_edit",
    "apply_patch",
    "applypatch",
    "patch",
];

/// Above this a payload is dropped and the row degrades to its summary line.
/// A sanity valve, not a UX limit: payloads are held in memory for the life of
/// the session, so one pathological input must not pin megabytes.
const TOOL_PAYLOAD_MAX_BYTES: usize = 256 * 1024;

fn is_mutating_tool(name: &str) -> bool {
    MUTATING_TOOLS.iter().any(|t| name.eq_ignore_ascii_case(t))
}

/// A file-mutating tool call's input, re-serialized verbatim.
///
/// Stored raw rather than wrapped: the tool name already travels in the log
/// entry's meta, and the renderer dispatches on the input's *shape*, so an
/// envelope would buy nothing.
fn tool_payload(obj: &Object) -> String {
    let Some(name) = tool_name_of(obj) else {
        return String::new();
    };
    if !is_mutating_tool(name) {
        return String::new();
    }
    let Some(input) = tool_input_of(obj).filter(|v| v.is_object()) else {
        return String::new();
    };
    let json = input.to_string();
    if json.len() > TOOL_PAYLOAD_MAX_BYTES {
        return String::new();
    }
    json
}

/// Render a tool call as `"<name> — <detail>"`.
fn tool_summary(root: &Value) -> String {
    let mut out = String::new();
    let obj = match root.as_object() {
        Some(o) => o,
        None => return out,
    };

    if let Some(name) = tool_name_of(obj) {
        append_collapsed_excerpt(&mut out, name, TOOL_NAME_MAX_BYTES);
    }

    // Each key is tried in turn: an `input` that yields nothing (an empty
    // object) must still fall through to `arguments` and the rest.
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
    // Codex 0.147 delivers its reply as `item.completed` with the text under
    // `item`, and opencode nests every payload under `part`. Without these two
    // probes both backends stream into the void: every line parses, yields no
    // text, and is dropped.
    for key in ["item", "part"] {
        let Some(inner) = obj.get(key) else { continue };
        if let Some(s) = inner.get("text").and_then(Value::as_str) {
            return Some(s.to_string());
        }
        if let Some(s) = inner.get("content").and_then(Value::as_str) {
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

    fn outcome(mode: StructuredMode, line: &str) -> Outcome {
        parse_stream_json_with_facts(mode, line).unwrap()
    }

    /// The session id a line reports, if any.
    fn session_id(mode: StructuredMode, line: &str) -> Option<String> {
        outcome(mode, line).facts.into_iter().find_map(|f| match f {
            TurnFact::SessionId(id) => Some(id),
            _ => None,
        })
    }

    /// The token count a line reports, if any.
    fn tokens(mode: StructuredMode, line: &str) -> Option<u64> {
        outcome(mode, line).facts.into_iter().find_map(|f| match f {
            TurnFact::Usage { tokens, .. } => Some(tokens),
            _ => None,
        })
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
    fn a_file_mutating_tool_keeps_its_whole_input_as_a_payload() {
        // The summary is still the one-line excerpt; the payload is what the
        // timeline needs to expand the row, and `content` never reaches it
        // through `text` because the excerpt stops at the path.
        let e = claude(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Write","input":{"file_path":"/tmp/x.rs","content":"fn main() {}\n"}}]}}"#,
        )
        .unwrap();
        assert_eq!(e.text, "Write — /tmp/x.rs");
        assert!(e.payload.contains(r#""content""#));
        assert!(e.payload.contains("fn main()"));
    }

    #[test]
    fn a_read_only_tool_carries_no_payload() {
        // Only tools the timeline can render as code or a diff are worth
        // holding in memory for the life of the session.
        for line in [
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"cargo test"}}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Read","input":{"file_path":"src/main.rs"}}]}}"#,
        ] {
            assert!(claude(line).unwrap().payload.is_empty(), "for {line}");
        }
    }

    #[test]
    fn tool_names_match_case_insensitively_across_backends() {
        // opencode spells it `edit`, claude spells it `Edit`.
        let e = claude(
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"edit","input":{"file_path":"a.rs","old_string":"a","new_string":"b"}}]}}"#,
        )
        .unwrap();
        assert!(e.payload.contains(r#""old_string""#));
    }

    #[test]
    fn an_oversized_tool_input_falls_back_to_the_summary_row() {
        let huge = "x".repeat(TOOL_PAYLOAD_MAX_BYTES + 1);
        let line = format!(
            r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"Write","input":{{"file_path":"big.txt","content":"{huge}"}}}}]}}}}"#
        );
        let e = claude(&line).unwrap();
        assert_eq!(e.text, "Write — big.txt", "the row still renders");
        assert!(e.payload.is_empty(), "but the payload is dropped");
    }

    #[test]
    fn generic_backend_tool_events_carry_payloads_too() {
        let e = parse_stream_json(
            StructuredMode::Generic,
            r#"{"type":"tool_execution_start","tool_name":"write","input":{"path":"a.txt","content":"hi"}}"#,
        )
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
        assert_eq!(e.kind, LogKind::Tool);
        assert!(e.payload.contains(r#""content""#));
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

    // ── turn facts ────────────────────────────────────────────────────────
    //
    // Every line below is copied from a real capture of the CLI named, so the
    // shapes are observed rather than assumed. See the accompanying comments
    // for the per-backend counter semantics, which differ.

    #[test]
    fn claude_stamps_the_session_id_on_every_line() {
        use StructuredMode::Claude;
        // It rides on the opening `system` line, on the terminal `result`, and
        // on lines the chain claims for their content — which is why it is
        // harvested outside the chain rather than by a link.
        for line in [
            r#"{"type":"system","subtype":"init","session_id":"2aeaa771-367a"}"#,
            r#"{"type":"system","subtype":"status","status":"requesting","session_id":"2aeaa771-367a"}"#,
            r#"{"type":"assistant","message":{"content":[]},"session_id":"2aeaa771-367a"}"#,
            r#"{"type":"result","subtype":"success","session_id":"2aeaa771-367a","usage":{}}"#,
        ] {
            assert_eq!(
                session_id(Claude, line).as_deref(),
                Some("2aeaa771-367a"),
                "no session id from {line}"
            );
        }
    }

    #[test]
    fn claude_result_reports_usage_and_stays_out_of_the_timeline() {
        let line = r#"{"type":"result","subtype":"success","usage":{"input_tokens":12,"cache_creation_input_tokens":3,"cache_read_input_tokens":100,"output_tokens":5}}"#;
        // Claude's four counters are disjoint, so they sum.
        assert_eq!(tokens(StructuredMode::Claude, line), Some(120));
        // Its text duplicates the streamed deltas and must not reach the log.
        assert!(claude(line).is_none());
    }

    #[test]
    fn a_failed_claude_result_surfaces_why_the_turn_died() {
        // Verbatim from a real failing turn (trimmed): the CLI exits 1, writes
        // only an unrelated connectors warning to stderr, and reports the
        // actual cause here — while still calling itself `"success"`.
        let line = r#"{"type":"result","subtype":"success","is_error":true,"result":"Credit balance is too low","api_error_status":400,"terminal_reason":"api_error","usage":{"input_tokens":4,"output_tokens":0}}"#;
        let event = claude(line).expect("the failure reaches the timeline");
        assert_eq!(event.text, "Credit balance is too low (HTTP 400)");
        assert_eq!(event.meta, "error");
        // Usage from the failed turn is still recorded.
        assert_eq!(tokens(StructuredMode::Claude, line), Some(4));
    }

    #[test]
    fn a_successful_result_stays_out_of_the_timeline() {
        // Verbatim from a successful turn: `api_error_status` is *present* and
        // null, so testing for the key rather than a number marked every reply
        // an error — and reprinted the whole answer under it.
        let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"I'm here — what would you like me to work on?","api_error_status":null,"usage":{"input_tokens":4}}"#;
        assert!(claude(line).is_none(), "a successful reply must not repeat");
        assert_eq!(tokens(StructuredMode::Claude, line), Some(4));
    }

    #[test]
    fn a_result_error_without_a_reason_still_says_something() {
        let event = claude(r#"{"type":"result","is_error":true}"#).expect("an event");
        assert_eq!(event.text, "the turn ended in an error");
        let event = claude(r#"{"type":"result","api_error_status":529}"#).expect("an event");
        assert_eq!(event.text, "the API returned HTTP 529");
        // And a plain success stays out of the timeline.
        assert!(claude(r#"{"type":"result","is_error":false,"result":"ok"}"#).is_none());
    }

    #[test]
    fn codex_thread_started_reports_the_session_id() {
        let line = r#"{"type":"thread.started","thread_id":"019ff05e-8a82-7972"}"#;
        assert_eq!(
            session_id(StructuredMode::Codex, line).as_deref(),
            Some("019ff05e-8a82-7972")
        );
        assert!(codex(line).is_none());
    }

    #[test]
    fn codex_usage_does_not_double_count_cached_input() {
        // `cached_input_tokens` is a *subset* of `input_tokens` here, unlike
        // claude's disjoint counters: 14382 + 5, not 14382 + 11008 + 5.
        let line = r#"{"type":"turn.completed","usage":{"input_tokens":14382,"cached_input_tokens":11008,"cache_write_input_tokens":0,"output_tokens":5,"reasoning_output_tokens":0}}"#;
        assert_eq!(tokens(StructuredMode::Codex, line), Some(14387));
        assert!(codex(line).is_none());
    }

    #[test]
    fn codex_item_completed_renders_the_reply() {
        // Regression: codex 0.147 delivers its whole reply this way. Before
        // `extract_text` learned to look inside `item`, every codex turn
        // rendered as nothing at all.
        let e = codex(r#"{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"ok"}}"#)
            .unwrap();
        assert_eq!(e.kind, LogKind::Agent);
        assert_eq!(e.text, "ok");
    }

    #[test]
    fn opencode_text_parts_render_and_carry_the_session_id() {
        // Same regression class as codex: opencode nests everything under
        // `part`, so its replies were invisible too.
        let line = r#"{"type":"text","timestamp":1786444225958,"sessionID":"ses_00fa06fc","part":{"type":"text","text":"ok"}}"#;
        let e = generic(line).unwrap();
        assert_eq!(e.kind, LogKind::Agent);
        assert_eq!(e.text, "ok");
        assert_eq!(
            session_id(StructuredMode::Generic, line).as_deref(),
            Some("ses_00fa06fc")
        );
    }

    #[test]
    fn opencode_step_finish_reports_a_pretotalled_count() {
        // `total` already includes input, output, reasoning and cache.
        let line = r#"{"type":"step_finish","sessionID":"ses_00fa06fc","part":{"type":"step-finish","tokens":{"total":9977,"input":3278,"output":13,"reasoning":30,"cache":{"write":0,"read":6656}}}}"#;
        assert_eq!(tokens(StructuredMode::Generic, line), Some(9977));
        assert!(generic(line).is_none());
    }

    #[test]
    fn pi_announces_its_session_id_on_the_opening_line() {
        let line = r#"{"type":"session","version":3,"id":"019ff05f-aab5-7c4c","cwd":"/tmp"}"#;
        assert_eq!(
            session_id(StructuredMode::Generic, line).as_deref(),
            Some("019ff05f-aab5-7c4c")
        );
    }

    #[test]
    fn pi_usage_is_counted_once_per_turn_from_turn_end() {
        // pi repeats identical usage on the assistant `message_end`, on
        // `turn_end` and on `agent_end`. Reading more than one would triple
        // every turn, so only `turn_end` yields the fact.
        let usage = r#""usage":{"input":907,"output":3,"cacheRead":1088,"totalTokens":1998}"#;
        assert_eq!(
            tokens(
                StructuredMode::Generic,
                &format!(r#"{{"type":"turn_end","message":{{{usage}}}}}"#)
            ),
            Some(1998)
        );
        for ty in ["message_end", "agent_end"] {
            assert_eq!(
                tokens(
                    StructuredMode::Generic,
                    &format!(r#"{{"type":"{ty}","message":{{{usage}}}}}"#)
                ),
                None,
                "{ty} must not report usage"
            );
        }
    }

    #[test]
    fn generic_usage_precedes_the_terminal_drop() {
        // `turn_end` is in the terminal-drop set, so a usage handler placed
        // after it would never see the line. This guards that ordering.
        let line = r#"{"type":"turn_end","message":{"usage":{"totalTokens":42}}}"#;
        let out = outcome(StructuredMode::Generic, line);
        assert_eq!(
            out.facts,
            vec![TurnFact::Usage {
                tokens: 42,
                cumulative: false
            }]
        );
        assert!(out.events.is_empty(), "turn_end must stay out of the log");
    }

    #[test]
    fn a_turn_end_without_usage_is_still_dropped() {
        let out = outcome(StructuredMode::Generic, r#"{"type":"turn_end"}"#);
        assert!(out.events.is_empty());
        assert!(out.facts.is_empty());
    }
}
