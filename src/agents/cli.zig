//! Generic real CLI adapter for coding-agent binaries. Spawns a configured
//! command on a worker thread, streams stdout into the session log, and marks
//! the turn complete when the process exits successfully.
//!
//! Supported command shapes:
//! - claude:   `claude --print <prompt>`
//! - codex:    `codex exec <prompt>`
//! - opencode: `opencode run <prompt>`
//! - pi:       `pi --print <prompt>`

const std = @import("std");
const state = @import("../state.zig");
const runner = @import("runner.zig");

pub const Kind = enum {
    claude,
    codex,
    opencode,
    pi,

    pub fn fromName(name: []const u8) ?Kind {
        inline for (@typeInfo(Kind).@"enum".fields) |f| {
            if (std.mem.eql(u8, name, f.name)) return @enumFromInt(f.value);
        }
        return null;
    }

    pub fn defaultBin(self: Kind) []const u8 {
        return @tagName(self);
    }
};

pub const Adapter = struct {
    gpa: std.mem.Allocator,
    kind: Kind,
    bin: []const u8,
    extra_args: []const []const u8,

    pub fn init(gpa: std.mem.Allocator, kind: Kind, bin: []const u8, extra_args: []const []const u8) Adapter {
        return .{ .gpa = gpa, .kind = kind, .bin = bin, .extra_args = extra_args };
    }

    pub fn backend(self: *Adapter) runner.Backend {
        return .{ .ptr = self, .vt = &vtable };
    }

    const vtable: runner.Backend.VTable = .{
        .runTurn = runTurnImpl,
        .name = nameImpl,
    };

    fn nameImpl(ptr: *anyopaque) []const u8 {
        const self: *Adapter = @ptrCast(@alignCast(ptr));
        return @tagName(self.kind);
    }

    fn runTurnImpl(
        ptr: *anyopaque,
        sp: state.StateProvider,
        session_id: []const u8,
        prompt: []const u8,
    ) anyerror!void {
        const self: *Adapter = @ptrCast(@alignCast(ptr));

        var ctx = try self.gpa.create(Ctx);
        ctx.* = .{
            .gpa = self.gpa,
            .sp = sp,
            .session_id = try self.gpa.dupe(u8, session_id),
            .kind = self.kind,
            .bin = try self.gpa.dupe(u8, self.bin),
            .args = try dupeArgs(self.gpa, self.extra_args),
            .prompt = try self.gpa.dupe(u8, prompt),
        };

        const thread = std.Thread.spawn(.{}, workerMain, .{ctx}) catch |err| {
            ctx.deinit();
            return err;
        };
        thread.detach();
    }
};

const Ctx = struct {
    gpa: std.mem.Allocator,
    sp: state.StateProvider,
    session_id: []u8,
    kind: Kind,
    bin: []u8,
    args: [][]u8,
    prompt: []u8,

    fn deinit(self: *Ctx) void {
        self.gpa.free(self.session_id);
        self.gpa.free(self.bin);
        for (self.args) |a| self.gpa.free(a);
        self.gpa.free(self.args);
        self.gpa.free(self.prompt);
        self.gpa.destroy(self);
    }
};

fn dupeArgs(gpa: std.mem.Allocator, src: []const []const u8) ![][]u8 {
    const out = try gpa.alloc([]u8, src.len);
    errdefer gpa.free(out);
    var i: usize = 0;
    errdefer for (out[0..i]) |s| gpa.free(s);
    while (i < src.len) : (i += 1) {
        out[i] = try gpa.dupe(u8, src[i]);
    }
    return out;
}

fn workerMain(ctx: *Ctx) void {
    defer ctx.deinit();

    var argv: std.ArrayList([]const u8) = .empty;
    defer argv.deinit(ctx.gpa);
    buildArgv(ctx, &argv) catch return;

    var child = std.process.Child.init(argv.items, ctx.gpa);
    child.stdin_behavior = .Ignore;
    child.stdout_behavior = .Pipe;
    child.stderr_behavior = .Ignore;

    child.spawn() catch |err| {
        var buf: [64]u8 = undefined;
        const msg = std.fmt.bufPrint(&buf, "(failed to spawn {s})", .{@tagName(ctx.kind)}) catch "(failed to spawn backend)";
        runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, msg, @errorName(err));
        return;
    };
    errdefer _ = child.kill() catch {};

    const stdout = child.stdout orelse {
        runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "(no stdout from child)", "");
        _ = child.wait() catch {};
        return;
    };

    streamStdout(ctx, stdout) catch |err| {
        runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "(stdout read failed)", @errorName(err));
    };

    const term = child.wait() catch |err| {
        runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "(wait failed)", @errorName(err));
        return;
    };

    switch (term) {
        .Exited => |code| {
            if (code == 0) {
                runner.appendAgentLine(ctx.sp, ctx.session_id, .complete, "Turn complete.", "task complete");
            } else {
                var buf: [64]u8 = undefined;
                const msg = std.fmt.bufPrint(&buf, "{s} exited with code {d}", .{ @tagName(ctx.kind), code }) catch "backend exited with non-zero code";
                runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, msg, "error");
            }
        },
        else => runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "backend terminated abnormally", @tagName(ctx.kind)),
    }
}

fn buildArgv(ctx: *Ctx, argv: *std.ArrayList([]const u8)) !void {
    try argv.append(ctx.gpa, ctx.bin);
    for (ctx.args) |a| try argv.append(ctx.gpa, a);

    switch (ctx.kind) {
        .claude, .pi => {
            if (!hasAny(ctx.args, &.{ "--print", "-p" })) try argv.append(ctx.gpa, "--print");
        },
        .codex => {
            if (!hasAny(ctx.args, &.{"exec"})) try argv.append(ctx.gpa, "exec");
        },
        .opencode => {
            if (!hasAny(ctx.args, &.{"run"})) try argv.append(ctx.gpa, "run");
        },
    }

    try argv.append(ctx.gpa, ctx.prompt);
}

fn hasAny(haystack: []const []const u8, needles: []const []const u8) bool {
    for (haystack) |arg| {
        for (needles) |needle| {
            if (std.mem.eql(u8, arg, needle)) return true;
        }
    }
    return false;
}

fn streamStdout(ctx: *Ctx, stdout: std.fs.File) !void {
    var chunk: [4096]u8 = undefined;
    var pending: std.ArrayList(u8) = .empty;
    defer pending.deinit(ctx.gpa);

    while (true) {
        const n = stdout.read(&chunk) catch |err| switch (err) {
            error.WouldBlock => continue,
            else => return err,
        };
        if (n == 0) {
            if (pending.items.len > 0) {
                emitLine(ctx, std.mem.trim(u8, pending.items, " \t\r\n"));
                pending.clearRetainingCapacity();
            }
            return;
        }

        try pending.appendSlice(ctx.gpa, chunk[0..n]);

        while (std.mem.indexOfScalar(u8, pending.items, '\n')) |nl| {
            const line = std.mem.trim(u8, pending.items[0..nl], " \t\r");
            if (line.len > 0) emitLine(ctx, line);
            const remainder = pending.items[nl + 1 ..];
            std.mem.copyForwards(u8, pending.items[0..remainder.len], remainder);
            pending.shrinkRetainingCapacity(remainder.len);
        }
    }
}

fn emitLine(ctx: *Ctx, line: []const u8) void {
    if (line.len == 0) return;
    if (line[0] == '{') {
        if (parseStreamJson(ctx.gpa, line)) |event| {
            defer event.deinit(ctx.gpa);
            if (event.text.len > 0) runner.appendAgentLine(ctx.sp, ctx.session_id, event.kind, event.text, event.meta);
            return;
        } else |_| {}
    }

    const copy = ctx.gpa.dupe(u8, line) catch return;
    defer ctx.gpa.free(copy);
    runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, copy, "");
}

const StreamEvent = struct {
    kind: state.LogKind,
    text: []u8,
    meta: []u8,

    fn deinit(self: StreamEvent, gpa: std.mem.Allocator) void {
        gpa.free(self.text);
        gpa.free(self.meta);
    }
};

fn parseStreamJson(gpa: std.mem.Allocator, line: []const u8) !StreamEvent {
    const parsed = try std.json.parseFromSlice(std.json.Value, gpa, line, .{});
    defer parsed.deinit();
    const root = parsed.value;
    if (root != .object) return error.NotAnObject;

    const type_val = root.object.get("type") orelse return error.NoType;
    if (type_val != .string) return error.BadType;
    const type_s = type_val.string;

    const kind: state.LogKind =
        if (std.mem.eql(u8, type_s, "assistant") or std.mem.eql(u8, type_s, "text") or std.mem.eql(u8, type_s, "message") or std.mem.eql(u8, type_s, "message_update"))
            .agent
        else if (std.mem.eql(u8, type_s, "thinking") or std.mem.eql(u8, type_s, "reasoning"))
            .reasoning
        else if (std.mem.startsWith(u8, type_s, "tool_") or std.mem.eql(u8, type_s, "tool_use") or std.mem.eql(u8, type_s, "tool_result"))
            .tool
        else if (std.mem.eql(u8, type_s, "result") or std.mem.eql(u8, type_s, "end") or std.mem.eql(u8, type_s, "turn_end") or std.mem.eql(u8, type_s, "agent_end"))
            .complete
        else
            .agent;

    const text = extractText(root) orelse return error.NoText;
    return .{
        .kind = kind,
        .text = try gpa.dupe(u8, text),
        .meta = try gpa.dupe(u8, type_s),
    };
}

fn extractText(v: std.json.Value) ?[]const u8 {
    if (v != .object) return null;
    if (v.object.get("text")) |t| if (t == .string) return t.string;
    if (v.object.get("content")) |t| if (t == .string) return t.string;
    if (v.object.get("delta")) |d| {
        if (d == .string) return d.string;
        if (d == .object) if (d.object.get("text")) |t| if (t == .string) return t.string;
    }
    if (v.object.get("assistantMessageEvent")) |ame| {
        if (ame == .object) {
            if (ame.object.get("delta")) |d| if (d == .string) return d.string;
            if (ame.object.get("text")) |t| if (t == .string) return t.string;
        }
    }
    if (v.object.get("message")) |m| if (m == .object) {
        if (m.object.get("content")) |c| if (c == .string) return c.string;
    };
    if (v.object.get("toolName")) |name| if (name == .string) return name.string;
    return null;
}
