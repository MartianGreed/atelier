//! Shared `Backend` vtable implemented by every agent adapter. A backend
//! takes a prompt + session-id and writes log entries back through the
//! StateProvider. Implementations may run synchronously or spawn threads;
//! `runTurn` should return once the turn has been *initiated* — live
//! streaming into state is fine while the caller gets control back.

const std = @import("std");
const state = @import("../state.zig");

pub const plan_command = "/plan";
pub const clear_command = "/clear";

const planning_prompt_header =
    \\Atelier planning request (universal for every agent backend).
    \\Do not rely on any agent-specific planning mode or slash command.
    \\Do not implement, mutate files, or execute the plan yet.
    \\Produce a decision-complete implementation plan with:
    \\- goal and scope
    \\- proposed approach
    \\- file-level changes
    \\- edge cases and risks
    \\- validation/tests
    \\- open questions, if any
    \\Wait for an explicit follow-up before starting implementation.
    \\
;

/// Returns the body of an app-level `/plan` command, or null when `raw` is a
/// normal prompt. This strips the command so backend CLIs never receive a
/// native, agent-specific `/plan` command.
pub fn planCommandBody(raw: []const u8) ?[]const u8 {
    const trimmed_left = std.mem.trimStart(u8, raw, " \t\r\n");
    if (!std.mem.startsWith(u8, trimmed_left, plan_command)) return null;
    if (trimmed_left.len > plan_command.len and !std.ascii.isWhitespace(trimmed_left[plan_command.len])) return null;
    if (trimmed_left.len == plan_command.len) return "";
    return std.mem.trim(u8, trimmed_left[plan_command.len..], " \t\r\n");
}

/// Returns true when `raw` is exactly Atelier's app-level `/clear` command.
/// The command is handled by the UI/session layer and is never forwarded to a
/// backend CLI.
pub fn clearCommand(raw: []const u8) bool {
    const trimmed = std.mem.trim(u8, raw, " \t\r\n");
    return std.mem.eql(u8, trimmed, clear_command);
}

pub fn appendPlanningInstructions(a: std.mem.Allocator, out: *std.ArrayList(u8)) !void {
    try out.appendSlice(a, planning_prompt_header);
}

pub fn composePlanningPrompt(a: std.mem.Allocator, raw: []const u8) ![]u8 {
    var out: std.ArrayList(u8) = .empty;
    errdefer out.deinit(a);
    try appendPlanningInstructions(a, &out);
    try out.appendSlice(a, "\nUser request:\n");
    try out.appendSlice(a, raw);
    return out.toOwnedSlice(a);
}

pub const Backend = struct {
    ptr: *anyopaque,
    vt: *const VTable,

    pub const VTable = struct {
        /// Run a single turn with the backend-ready prompt payload and drive
        /// the agent. `cwd`, when present, is the resolved session project
        /// directory to use for backend execution. Callers own user-log
        /// rendering and append that entry before dispatching here.
        runTurn: *const fn (*anyopaque, sp: state.StateProvider, session_id: []const u8, prompt: []const u8, cwd: ?[]const u8) anyerror!void,
        name: *const fn (*anyopaque) []const u8,
    };

    pub fn runTurn(self: Backend, sp: state.StateProvider, session_id: []const u8, prompt: []const u8, cwd: ?[]const u8) !void {
        return self.vt.runTurn(self.ptr, sp, session_id, prompt, cwd);
    }

    pub fn name(self: Backend) []const u8 {
        return self.vt.name(self.ptr);
    }
};

pub fn appendUserTurn(
    sp: state.StateProvider,
    session_id: []const u8,
    content: []const u8,
    attachments: []const state.LogAttachment,
) !void {
    try sp.appendLog(session_id, .{
        .timestamp_ms = milliTimestamp(),
        .kind = .user,
        .content = content,
        .meta = "",
        .attachments = attachments,
    });
}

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
        .timestamp_ms = milliTimestamp(),
        .kind = kind,
        .content = content,
        .meta = meta,
    }) catch |err| {
        std.log.warn("agent: appendLog failed: {s}", .{@errorName(err)});
    };
}

// ─── tests ────────────────────────────────────────────────────────────────

test "plan command detection strips only app-level slash command" {
    try std.testing.expectEqualStrings("refactor auth", planCommandBody("/plan refactor auth").?);
    try std.testing.expectEqualStrings("refactor auth", planCommandBody("  /plan\nrefactor auth  ").?);
    try std.testing.expectEqualStrings("", planCommandBody("/plan").?);
    try std.testing.expect(planCommandBody("/planning refactor auth") == null);
    try std.testing.expect(planCommandBody("please /plan this") == null);
}

test "clear command detection accepts only exact app-level command" {
    try std.testing.expect(clearCommand("/clear"));
    try std.testing.expect(clearCommand("  /clear\n"));
    try std.testing.expect(!clearCommand("/clear history"));
    try std.testing.expect(!clearCommand("/clearer"));
    try std.testing.expect(!clearCommand("please /clear"));
}

test "compose planning prompt uses universal atelier instructions" {
    const prompt = try composePlanningPrompt(std.testing.allocator, "refactor auth");
    defer std.testing.allocator.free(prompt);
    try std.testing.expect(std.mem.indexOf(u8, prompt, "universal for every agent backend") != null);
    try std.testing.expect(std.mem.indexOf(u8, prompt, "Do not rely on any agent-specific planning mode") != null);
    try std.testing.expect(std.mem.indexOf(u8, prompt, "User request:\nrefactor auth") != null);
}

fn milliTimestamp() i64 {
    var ts: std.c.timespec = undefined;
    if (std.c.clock_gettime(.REALTIME, &ts) != 0) return 0;
    return @as(i64, @intCast(ts.sec)) * 1000 + @divTrunc(@as(i64, @intCast(ts.nsec)), 1_000_000);
}
