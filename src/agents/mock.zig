//! Scripted mock backend — emits a fixed sequence of log entries in
//! response to a prompt. Good enough to exercise the Session Detail UI
//! without any network or real CLI spawn. Replaced by `claude.zig` /
//! `codex.zig` in M7+.

const std = @import("std");
const state = @import("../state.zig");

pub const Script = struct {
    kind: state.LogKind,
    content: []const u8,
    meta: []const u8 = "",
    /// Simulated delay from the previous step (milliseconds), used so
    /// timestamps in the log feel organic even when we emit the whole script
    /// synchronously.
    delta_ms: i64 = 1000,
};

pub const default_script: [4]Script = .{
    .{ .kind = .reasoning, .content = "Reading the request and looking for existing patterns.", .delta_ms = 800 },
    .{ .kind = .tool, .content = "rg -n 'fn main' src/", .meta = "search", .delta_ms = 600 },
    .{ .kind = .agent, .content = "Here's a first pass. Let me know if you want me to adjust scope or style.", .meta = "assistant_message", .delta_ms = 1200 },
    .{ .kind = .complete, .content = "Turn complete.", .meta = "task complete", .delta_ms = 400 },
};

/// Append the default scripted reply to a session via the provider. Caller
/// passes a prompt (added as a user entry first) and a monotonic clock in ms.
pub fn runScripted(
    sp: state.StateProvider,
    session_id: []const u8,
    prompt: []const u8,
    now_ms: i64,
) !void {
    try sp.appendLog(session_id, .{
        .timestamp_ms = now_ms,
        .kind = .user,
        .content = prompt,
        .meta = "",
    });

    var t = now_ms;
    for (default_script) |step| {
        t += step.delta_ms;
        try sp.appendLog(session_id, .{
            .timestamp_ms = t,
            .kind = step.kind,
            .content = step.content,
            .meta = step.meta,
        });
    }
}
