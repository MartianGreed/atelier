//! Shared `Backend` vtable implemented by every agent adapter. A backend
//! takes a prompt + session-id and writes log entries back through the
//! StateProvider. Implementations may run synchronously or spawn threads;
//! `runTurn` should return once the turn has been *initiated* — live
//! streaming into state is fine while the caller gets control back.

const std = @import("std");
const state = @import("../state.zig");

pub const Backend = struct {
    ptr: *anyopaque,
    vt: *const VTable,

    pub const VTable = struct {
        /// Run a single turn: append a user log entry with `prompt`, drive
        /// the agent, append each event from the agent. Implementations
        /// typically spawn a worker thread so this returns quickly.
        runTurn: *const fn (*anyopaque, sp: state.StateProvider, session_id: []const u8, prompt: []const u8) anyerror!void,
        name: *const fn (*anyopaque) []const u8,
    };

    pub fn runTurn(self: Backend, sp: state.StateProvider, session_id: []const u8, prompt: []const u8) !void {
        return self.vt.runTurn(self.ptr, sp, session_id, prompt);
    }

    pub fn name(self: Backend) []const u8 {
        return self.vt.name(self.ptr);
    }
};

/// Append a log entry to a session. Convenience used by adapter threads
/// so the spawning logic stays readable.
pub fn appendAgentLine(
    sp: state.StateProvider,
    session_id: []const u8,
    kind: state.LogKind,
    content: []const u8,
    meta: []const u8,
) void {
    sp.appendLog(session_id, .{
        .timestamp_ms = std.time.milliTimestamp(),
        .kind = kind,
        .content = content,
        .meta = meta,
    }) catch |err| {
        std.log.warn("agent: appendLog failed: {s}", .{@errorName(err)});
    };
}
