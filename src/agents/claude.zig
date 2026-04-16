//! Real `claude` CLI adapter. Spawns `claude --print <prompt>` as a child
//! process on a dedicated worker thread, reads stdout line-by-line, and
//! appends each chunk into the session's log via StateProvider.
//!
//! stream-json output (if the installed `claude` version supports it) is
//! detected heuristically: if a line starts with `{` and parses as JSON
//! with a `type` field, we route it by type. Otherwise the line is
//! treated as a plain-text assistant-message chunk.

const std = @import("std");
const state = @import("../state.zig");
const runner = @import("runner.zig");

pub const Adapter = struct {
    gpa: std.mem.Allocator,
    bin: []const u8,
    extra_args: []const []const u8,

    pub fn init(gpa: std.mem.Allocator, bin: []const u8, extra_args: []const []const u8) Adapter {
        return .{ .gpa = gpa, .bin = bin, .extra_args = extra_args };
    }

    pub fn backend(self: *Adapter) runner.Backend {
        return .{ .ptr = self, .vt = &vtable };
    }

    const vtable: runner.Backend.VTable = .{
        .runTurn = runTurnImpl,
        .name = nameImpl,
    };

    fn nameImpl(_: *anyopaque) []const u8 {
        return "claude";
    }

    fn runTurnImpl(
        ptr: *anyopaque,
        sp: state.StateProvider,
        session_id: []const u8,
        prompt: []const u8,
    ) anyerror!void {
        const self: *Adapter = @ptrCast(@alignCast(ptr));

        // Record the user turn immediately so the UI reflects the submission.
        try sp.appendLog(session_id, .{
            .timestamp_ms = std.time.milliTimestamp(),
            .kind = .user,
            .content = prompt,
            .meta = "",
        });

        // Every arg needs to outlive the worker thread — allocate on gpa and
        // own them inside Ctx, freed by the worker on exit.
        var ctx = try self.gpa.create(Ctx);
        ctx.* = .{
            .gpa = self.gpa,
            .sp = sp,
            .session_id = try self.gpa.dupe(u8, session_id),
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

    // Build argv: [bin, ...extra_args, "--print", prompt]. If extra_args
    // already contains "--print" we trust the user's config.
    var argv: std.ArrayList([]const u8) = .empty;
    defer argv.deinit(ctx.gpa);
    argv.append(ctx.gpa, ctx.bin) catch return;
    var saw_print = false;
    for (ctx.args) |a| {
        argv.append(ctx.gpa, a) catch return;
        if (std.mem.eql(u8, a, "--print") or std.mem.eql(u8, a, "-p")) saw_print = true;
    }
    if (!saw_print) argv.append(ctx.gpa, "--print") catch return;
    argv.append(ctx.gpa, ctx.prompt) catch return;

    var child = std.process.Child.init(argv.items, ctx.gpa);
    child.stdin_behavior = .Ignore;
    child.stdout_behavior = .Pipe;
    child.stderr_behavior = .Pipe;

    child.spawn() catch |err| {
        runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "(failed to spawn claude)", @errorName(err));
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
                var buf: [32]u8 = undefined;
                const msg = std.fmt.bufPrint(&buf, "claude exited with code {d}", .{code}) catch "claude exited with non-zero code";
                runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, msg, "error");
            }
        },
        else => runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "claude terminated abnormally", ""),
    }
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
            // EOF — flush any remainder as one last line.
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
            // Shift remainder to front.
            const remainder = pending.items[nl + 1 ..];
            std.mem.copyForwards(u8, pending.items[0..remainder.len], remainder);
            pending.shrinkRetainingCapacity(remainder.len);
        }
    }
}

fn emitLine(ctx: *Ctx, line: []const u8) void {
    // Try parsing a stream-json event — `{"type":"..."}`. Fall back to
    // treating the whole line as plain assistant text.
    if (line.len > 0 and line[0] == '{') {
        if (parseStreamJson(ctx.gpa, line)) |event| {
            defer event.deinit(ctx.gpa);
            runner.appendAgentLine(ctx.sp, ctx.session_id, event.kind, event.text, event.meta);
            return;
        } else |_| {
            // fall through to plain-text emission
        }
    }
    // Plain text: duplicate onto the heap so the caller's buffer can be reused.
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
        if (std.mem.eql(u8, type_s, "assistant") or std.mem.eql(u8, type_s, "text") or std.mem.eql(u8, type_s, "message"))
        .agent
    else if (std.mem.eql(u8, type_s, "thinking") or std.mem.eql(u8, type_s, "reasoning"))
        .reasoning
    else if (std.mem.eql(u8, type_s, "tool_use") or std.mem.eql(u8, type_s, "tool_result"))
        .tool
    else if (std.mem.eql(u8, type_s, "result") or std.mem.eql(u8, type_s, "end"))
        .complete
    else
        .agent;

    const text = extractText(root) orelse "";
    return .{
        .kind = kind,
        .text = try gpa.dupe(u8, text),
        .meta = try gpa.dupe(u8, type_s),
    };
}

fn extractText(v: std.json.Value) ?[]const u8 {
    if (v != .object) return null;
    // Common fields across stream-json dialects: "text", "content", "delta".
    if (v.object.get("text")) |t| if (t == .string) return t.string;
    if (v.object.get("content")) |t| if (t == .string) return t.string;
    if (v.object.get("delta")) |d| {
        if (d == .string) return d.string;
        if (d == .object) if (d.object.get("text")) |t| if (t == .string) return t.string;
    }
    if (v.object.get("message")) |m| if (m == .object) if (m.object.get("content")) |c| if (c == .string) return c.string;
    return null;
}
