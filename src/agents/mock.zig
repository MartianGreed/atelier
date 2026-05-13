//! Scripted mock backend — emits a fixed sequence of log entries in
//! response to a prompt. Exposed via the `Backend` vtable so screens
//! can dispatch to it without knowing it isn't real. Good enough to
//! exercise the Session Detail UI without any network or real CLI spawn.

const std = @import("std");
const state = @import("../state.zig");
const runner = @import("runner.zig");

pub const Script = struct {
    kind: state.LogKind,
    content: []const u8,
    meta: []const u8 = "",
    delta_ms: i64 = 1000,
};

pub const default_script: [4]Script = .{
    .{ .kind = .reasoning, .content = "Reading the request and looking for existing patterns.", .delta_ms = 800 },
    .{ .kind = .tool, .content = "rg -n 'fn main' src/", .meta = "search", .delta_ms = 600 },
    .{ .kind = .agent, .content = "Here's a first pass. Let me know if you want me to adjust scope or style.", .meta = "assistant_message", .delta_ms = 1200 },
    .{ .kind = .complete, .content = "Turn complete.", .meta = "task complete", .delta_ms = 400 },
};

pub const Adapter = struct {
    gpa: std.mem.Allocator,

    pub fn init(gpa: std.mem.Allocator) Adapter {
        return .{ .gpa = gpa };
    }

    pub fn backend(self: *Adapter) runner.Backend {
        return .{ .ptr = self, .vt = &vtable };
    }

    const vtable: runner.Backend.VTable = .{
        .runTurn = runTurnImpl,
        .name = nameImpl,
    };

    fn nameImpl(_: *anyopaque) []const u8 {
        return "mock";
    }

    fn runTurnImpl(
        _: *anyopaque,
        sp: state.StateProvider,
        session_id: []const u8,
        prompt: []const u8,
        cwd: ?[]const u8,
    ) anyerror!void {
        _ = cwd;
        try runScripted(sp, session_id, prompt, milliTimestamp());
    }
};

/// Append the default scripted reply to a session via the provider. Caller
/// owns the user entry and passes a monotonic clock in ms.
pub fn runScripted(
    sp: state.StateProvider,
    session_id: []const u8,
    prompt: []const u8,
    now_ms: i64,
) !void {
    _ = prompt;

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

fn milliTimestamp() i64 {
    var ts: std.c.timespec = undefined;
    if (std.c.clock_gettime(.REALTIME, &ts) != 0) return 0;
    return @as(i64, @intCast(ts.sec)) * 1000 + @divTrunc(@as(i64, @intCast(ts.nsec)), 1_000_000);
}
