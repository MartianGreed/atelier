//! Generic real CLI adapter for coding-agent binaries. Spawns a configured
//! command on a worker thread, streams stdout into the session log, and marks
//! the turn complete when the process exits successfully.
//!
//! Supported command shapes:
//! - claude:   `claude --print <prompt>`
//! - codex:    `codex exec <prompt>`
//! - opencode: `opencode run <prompt>`
//! - pi:       `pi --mode json -p <prompt>`

const std = @import("std");
const builtin = @import("builtin");
const state = @import("../state.zig");
const runner = @import("runner.zig");

const inline_stream_meta = "stream_chunk";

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

const ActiveProcess = struct {
    id: std.process.Child.Id,
    cancelled: bool = false,
};

pub const Adapter = struct {
    gpa: std.mem.Allocator,
    kind: Kind,
    bin: []const u8,
    extra_args: []const []const u8,
    active_mutex: std.Io.Mutex = .init,
    active: std.StringHashMap(ActiveProcess),

    pub fn init(gpa: std.mem.Allocator, kind: Kind, bin: []const u8, extra_args: []const []const u8) Adapter {
        return .{ .gpa = gpa, .kind = kind, .bin = bin, .extra_args = extra_args, .active = std.StringHashMap(ActiveProcess).init(gpa) };
    }

    pub fn deinit(self: *Adapter) void {
        std.Io.Threaded.mutexLock(&self.active_mutex);
        defer std.Io.Threaded.mutexUnlock(&self.active_mutex);
        var it = self.active.iterator();
        while (it.next()) |e| self.gpa.free(e.key_ptr.*);
        self.active.deinit();
    }

    pub fn cancelSession(self: *Adapter, session_id: []const u8) bool {
        std.Io.Threaded.mutexLock(&self.active_mutex);
        defer std.Io.Threaded.mutexUnlock(&self.active_mutex);
        const e = self.active.getEntry(session_id) orelse return false;
        e.value_ptr.cancelled = true;
        signalTerminate(e.value_ptr.id) catch |err| {
            std.log.warn("{s}: failed to cancel child: {s}", .{ @tagName(self.kind), @errorName(err) });
        };
        return true;
    }

    fn registerActive(self: *Adapter, session_id: []const u8, id: std.process.Child.Id) !void {
        std.Io.Threaded.mutexLock(&self.active_mutex);
        defer std.Io.Threaded.mutexUnlock(&self.active_mutex);
        if (self.active.getEntry(session_id)) |e| {
            e.value_ptr.* = .{ .id = id };
            return;
        }
        const key = try self.gpa.dupe(u8, session_id);
        try self.active.put(key, .{ .id = id });
    }

    fn isCancelled(self: *Adapter, session_id: []const u8) bool {
        std.Io.Threaded.mutexLock(&self.active_mutex);
        defer std.Io.Threaded.mutexUnlock(&self.active_mutex);
        const e = self.active.getEntry(session_id) orelse return false;
        return e.value_ptr.cancelled;
    }

    fn unregisterActive(self: *Adapter, session_id: []const u8) bool {
        std.Io.Threaded.mutexLock(&self.active_mutex);
        defer std.Io.Threaded.mutexUnlock(&self.active_mutex);
        const kv = self.active.fetchRemove(session_id) orelse return false;
        defer self.gpa.free(kv.key);
        return kv.value.cancelled;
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
        cwd: ?[]const u8,
    ) anyerror!void {
        const self: *Adapter = @ptrCast(@alignCast(ptr));

        var ctx = try self.gpa.create(Ctx);
        ctx.* = .{
            .gpa = self.gpa,
            .adapter = self,
            .sp = sp,
            .session_id = try self.gpa.dupe(u8, session_id),
            .kind = self.kind,
            .bin = try self.gpa.dupe(u8, self.bin),
            .args = try dupeArgs(self.gpa, self.extra_args),
            .prompt = try self.gpa.dupe(u8, prompt),
            .cwd = if (cwd) |dir| try self.gpa.dupe(u8, dir) else null,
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
    adapter: *Adapter,
    sp: state.StateProvider,
    session_id: []u8,
    kind: Kind,
    bin: []u8,
    args: [][]u8,
    prompt: []u8,
    cwd: ?[]u8,

    fn deinit(self: *Ctx) void {
        self.gpa.free(self.session_id);
        self.gpa.free(self.bin);
        for (self.args) |a| self.gpa.free(a);
        self.gpa.free(self.args);
        self.gpa.free(self.prompt);
        if (self.cwd) |cwd| self.gpa.free(cwd);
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

    var threaded = std.Io.Threaded.init(ctx.gpa, .{});
    defer threaded.deinit();
    const io = threaded.io();

    var argv: std.ArrayList([]const u8) = .empty;
    defer argv.deinit(ctx.gpa);
    buildArgv(ctx, &argv) catch return;

    var wrapped_argv: std.ArrayList([]const u8) = .empty;
    defer wrapped_argv.deinit(ctx.gpa);
    var path_assignment: ?[]u8 = null;
    defer if (path_assignment) |s| ctx.gpa.free(s);

    const child_argv = if (piEnvWrappedArgv(ctx, io, argv.items, &wrapped_argv, &path_assignment) catch null) |items| items else argv.items;

    var child = std.process.spawn(io, .{
        .argv = child_argv,
        .cwd = if (ctx.cwd) |cwd| .{ .path = cwd } else .inherit,
        .stdin = .ignore,
        .stdout = .pipe,
        .stderr = .ignore,
    }) catch |err| {
        var buf: [64]u8 = undefined;
        const msg = std.fmt.bufPrint(&buf, "(failed to spawn {s})", .{@tagName(ctx.kind)}) catch "(failed to spawn backend)";
        runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, msg, @errorName(err));
        return;
    };
    errdefer child.kill(io);
    ctx.adapter.registerActive(ctx.session_id, child.id.?) catch |err| {
        child.kill(io);
        runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "(failed to track backend process)", @errorName(err));
        return;
    };

    const stdout = child.stdout orelse {
        runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "(no stdout from child)", "");
        _ = child.wait(io) catch {};
        return;
    };

    streamStdout(ctx, io, stdout) catch |err| {
        if (!ctx.adapter.isCancelled(ctx.session_id)) {
            runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "(stdout read failed)", @errorName(err));
        }
    };

    const term = child.wait(io) catch |err| {
        const cancelled = ctx.adapter.unregisterActive(ctx.session_id);
        if (cancelled) {
            runner.appendAgentLine(ctx.sp, ctx.session_id, .complete, "Turn canceled.", "canceled");
        } else {
            runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "(wait failed)", @errorName(err));
        }
        return;
    };

    const cancelled = ctx.adapter.unregisterActive(ctx.session_id);
    if (cancelled) {
        runner.appendAgentLine(ctx.sp, ctx.session_id, .complete, "Turn canceled.", "canceled");
        return;
    }

    switch (term) {
        .exited => |code| {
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

fn piEnvWrappedArgv(
    ctx: *Ctx,
    io: std.Io,
    argv: []const []const u8,
    wrapped: *std.ArrayList([]const u8),
    path_assignment: *?[]u8,
) !?[]const []const u8 {
    if (ctx.kind != .pi) return null;
    const extra_node_dir = try findNodeBinDir(ctx.gpa, io) orelse return null;
    defer ctx.gpa.free(extra_node_dir);

    const current_path = if (std.c.getenv("PATH")) |p| std.mem.span(p) else "/usr/bin:/bin";
    path_assignment.* = try std.fmt.allocPrint(ctx.gpa, "PATH={s}:{s}", .{ extra_node_dir, current_path });

    try wrapped.append(ctx.gpa, "/usr/bin/env");
    try wrapped.append(ctx.gpa, path_assignment.*.?);
    for (argv) |arg| try wrapped.append(ctx.gpa, arg);
    return wrapped.items;
}

fn findNodeBinDir(gpa: std.mem.Allocator, io: std.Io) !?[]u8 {
    if (try firstExistingNodeDir(gpa, io, &.{ "/opt/homebrew/bin", "/usr/local/bin" })) |dir| return dir;

    const home = if (std.c.getenv("HOME")) |h| std.mem.span(h) else return null;

    const fnm_versions = try std.fs.path.join(gpa, &.{ home, ".local/share/fnm/node-versions" });
    defer gpa.free(fnm_versions);
    if (try firstChildNodeDir(gpa, io, fnm_versions, "installation/bin/node", "installation/bin")) |dir| return dir;

    const nvm_versions = try std.fs.path.join(gpa, &.{ home, ".nvm/versions/node" });
    defer gpa.free(nvm_versions);
    if (try firstChildNodeDir(gpa, io, nvm_versions, "bin/node", "bin")) |dir| return dir;

    const local_nvm = try std.fs.path.join(gpa, &.{ home, ".local/share/nvm" });
    defer gpa.free(local_nvm);
    if (try firstChildNodeDir(gpa, io, local_nvm, "bin/node", "bin")) |dir| return dir;

    return null;
}

fn firstExistingNodeDir(gpa: std.mem.Allocator, io: std.Io, dirs: []const []const u8) !?[]u8 {
    for (dirs) |dir| {
        const node = try std.fs.path.join(gpa, &.{ dir, "node" });
        defer gpa.free(node);
        std.Io.Dir.accessAbsolute(io, node, .{ .execute = true }) catch continue;
        return try gpa.dupe(u8, dir);
    }
    return null;
}

fn firstChildNodeDir(
    gpa: std.mem.Allocator,
    io: std.Io,
    root: []const u8,
    node_suffix: []const u8,
    dir_suffix: []const u8,
) !?[]u8 {
    var dir = std.Io.Dir.openDirAbsolute(io, root, .{ .iterate = true }) catch return null;
    defer dir.close(io);

    var it = dir.iterate();
    while (try it.next(io)) |entry| {
        if (entry.kind != .directory and entry.kind != .sym_link) continue;
        const node = try std.fs.path.join(gpa, &.{ root, entry.name, node_suffix });
        defer gpa.free(node);
        std.Io.Dir.accessAbsolute(io, node, .{ .execute = true }) catch continue;
        return try std.fs.path.join(gpa, &.{ root, entry.name, dir_suffix });
    }
    return null;
}

fn signalTerminate(id: std.process.Child.Id) !void {
    switch (builtin.os.tag) {
        .windows => {
            std.os.windows.TerminateProcess(id, 1) catch |err| switch (err) {
                error.AccessDenied => {},
                else => return err,
            };
        },
        .wasi => {},
        else => {
            std.posix.kill(id, std.posix.SIG.TERM) catch |err| switch (err) {
                error.ProcessNotFound => {},
                else => return err,
            };
        },
    }
}

fn buildArgv(ctx: *Ctx, argv: *std.ArrayList([]const u8)) !void {
    try argv.append(ctx.gpa, ctx.bin);
    for (ctx.args) |a| try argv.append(ctx.gpa, a);

    switch (ctx.kind) {
        .claude => {
            if (!hasAny(ctx.args, &.{ "--print", "-p" })) try argv.append(ctx.gpa, "--print");
        },
        .pi => {},
        .codex => {
            if (!hasAny(ctx.args, &.{"exec"})) try argv.append(ctx.gpa, "exec");
        },
        .opencode => {
            if (!hasAny(ctx.args, &.{"run"})) try argv.append(ctx.gpa, "run");
        },
    }

    try appendDefaultStreamingArgs(ctx, argv);

    if (ctx.kind == .pi and !hasAny(ctx.args, &.{ "--print", "-p" })) try argv.append(ctx.gpa, "-p");
    try argv.append(ctx.gpa, ctx.prompt);
}

fn appendDefaultStreamingArgs(ctx: *Ctx, argv: *std.ArrayList([]const u8)) !void {
    switch (ctx.kind) {
        .claude => {
            if (!hasFlagName(ctx.args, "--output-format")) {
                try argv.append(ctx.gpa, "--output-format=stream-json");
                if (!hasFlagName(ctx.args, "--include-partial-messages")) {
                    try argv.append(ctx.gpa, "--include-partial-messages");
                }
            }
        },
        .codex => {
            if (!hasFlagName(ctx.args, "--json")) {
                try argv.append(ctx.gpa, "--json");
            }
        },
        .opencode => {
            if (!hasFlagName(ctx.args, "--format")) {
                try argv.append(ctx.gpa, "--format");
                try argv.append(ctx.gpa, "json");
            }
        },
        .pi => {
            if (!hasFlagName(ctx.args, "--mode")) {
                try argv.append(ctx.gpa, "--mode");
                try argv.append(ctx.gpa, "json");
            }
        },
    }
}

fn hasAny(haystack: []const []const u8, needles: []const []const u8) bool {
    for (haystack) |arg| {
        for (needles) |needle| {
            if (std.mem.eql(u8, arg, needle)) return true;
        }
    }
    return false;
}

fn hasFlagName(args: []const []const u8, flag: []const u8) bool {
    for (args) |arg| {
        if (std.mem.eql(u8, arg, flag)) return true;
        if (std.mem.startsWith(u8, arg, flag) and arg.len > flag.len and arg[flag.len] == '=') return true;
    }
    return false;
}

const StructuredMode = enum { none, claude, codex, generic };

fn structuredModeFor(kind: Kind, args: []const []const u8) StructuredMode {
    return switch (kind) {
        .claude => if (!hasFlagName(args, "--output-format") or hasFlagValue(args, "--output-format", "stream-json")) .claude else .none,
        .codex => .codex,
        .opencode => if (!hasFlagName(args, "--format") or hasFlagValue(args, "--format", "json")) .generic else .none,
        .pi => if (!hasFlagName(args, "--mode") or hasFlagValue(args, "--mode", "json")) .generic else .none,
    };
}

fn hasFlagValue(args: []const []const u8, flag: []const u8, value: []const u8) bool {
    var idx: usize = 0;
    while (idx < args.len) : (idx += 1) {
        const arg = args[idx];
        if (std.mem.eql(u8, arg, flag)) {
            if (idx + 1 < args.len and std.mem.eql(u8, args[idx + 1], value)) return true;
            continue;
        }
        if (std.mem.startsWith(u8, arg, flag) and arg.len > flag.len and arg[flag.len] == '=') {
            if (std.mem.eql(u8, arg[flag.len + 1 ..], value)) return true;
        }
    }
    return false;
}

fn streamStdout(ctx: *Ctx, io: std.Io, stdout: std.Io.File) !void {
    var chunk: [4096]u8 = undefined;
    var pending: std.ArrayList(u8) = .empty;
    defer pending.deinit(ctx.gpa);
    const structured = structuredModeFor(ctx.kind, ctx.args);

    while (true) {
        const n = stdout.readStreaming(io, &.{chunk[0..]}) catch |err| switch (err) {
            error.WouldBlock => continue,
            error.EndOfStream => 0,
            else => return err,
        };
        if (n == 0) {
            if (pending.items.len > 0) {
                if (structured == .none) {
                    emitRawChunk(ctx, std.mem.trimEnd(u8, pending.items, "\r"), isInlineChunk(ctx));
                } else {
                    emitStructuredLine(ctx, structured, std.mem.trim(u8, pending.items, " \t\r\n"));
                }
                pending.clearRetainingCapacity();
            }
            return;
        }

        try pending.appendSlice(ctx.gpa, chunk[0..n]);

        while (std.mem.indexOfScalar(u8, pending.items, '\n')) |nl| {
            if (structured == .none) {
                const line = std.mem.trimEnd(u8, pending.items[0..nl], "\r");
                if (line.len > 0) emitRawChunk(ctx, line, false);
            } else {
                const line = std.mem.trim(u8, pending.items[0..nl], " \t\r");
                if (line.len > 0) emitStructuredLine(ctx, structured, line);
            }
            const remainder = pending.items[nl + 1 ..];
            std.mem.copyForwards(u8, pending.items[0..remainder.len], remainder);
            pending.shrinkRetainingCapacity(remainder.len);
        }

        if (structured == .none and pending.items.len > 0) {
            emitRawChunk(ctx, pending.items, true);
            pending.clearRetainingCapacity();
        }
    }
}

fn isInlineChunk(ctx: *Ctx) bool {
    return switch (ctx.kind) {
        .claude, .codex => false,
        else => true,
    };
}

fn emitStructuredLine(ctx: *Ctx, mode: StructuredMode, line: []const u8) void {
    if (line.len == 0) return;
    if (line[0] == '{') {
        if (parseStreamJson(ctx.gpa, mode, line)) |maybe_event| {
            if (maybe_event) |event| {
                defer event.deinit(ctx.gpa);
                if (event.text.len > 0) runner.appendAgentLine(ctx.sp, ctx.session_id, event.kind, event.text, event.meta);
            }
            return;
        } else |_| {}
    }

    emitRawChunk(ctx, line, false);
}

fn emitRawChunk(ctx: *Ctx, chunk: []const u8, is_inline: bool) void {
    if (chunk.len == 0) return;
    const copy = ctx.gpa.dupe(u8, chunk) catch return;
    defer ctx.gpa.free(copy);
    runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, copy, if (is_inline) inline_stream_meta else "");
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

fn parseStreamJson(gpa: std.mem.Allocator, mode: StructuredMode, line: []const u8) !?StreamEvent {
    const parsed = try std.json.parseFromSlice(std.json.Value, gpa, line, .{});
    defer parsed.deinit();
    const root = parsed.value;
    if (root != .object) return error.NotAnObject;

    return switch (mode) {
        .claude => try parseClaudeStreamEvent(gpa, root),
        .codex => try parseCodexStreamEvent(gpa, root),
        .generic => try parseGenericStreamEvent(gpa, root),
        .none => error.NotStructured,
    };
}

fn parseClaudeStreamEvent(gpa: std.mem.Allocator, root: std.json.Value) !?StreamEvent {
    const type_s = root.object.get("type") orelse return error.NoType;
    if (type_s != .string) return error.BadType;

    if (std.mem.eql(u8, type_s.string, "content_block_delta")) {
        if (root.object.get("delta")) |delta| {
            if (delta == .object) {
                if (delta.object.get("type")) |delta_type| {
                    if (delta_type == .string and std.mem.eql(u8, delta_type.string, "text_delta")) {
                        if (delta.object.get("text")) |text| {
                            if (text == .string and text.string.len > 0) {
                                return makeEvent(gpa, .agent, text.string, inline_stream_meta);
                            }
                        }
                    }
                }
            }
        }
        return null;
    }

    if (std.mem.eql(u8, type_s.string, "thinking") or std.mem.eql(u8, type_s.string, "reasoning")) {
        const text = extractText(root) orelse return null;
        return makeEvent(gpa, .reasoning, text, type_s.string);
    }

    if (std.mem.eql(u8, type_s.string, "content_block_start")) {
        if (root.object.get("content_block")) |block| {
            if (block == .object) {
                if (block.object.get("type")) |block_type| {
                    if (block_type == .string and std.mem.eql(u8, block_type.string, "tool_use")) {
                        return makeToolEvent(gpa, block, "tool_use");
                    }
                }
            }
        }
        return null;
    }

    if (std.mem.startsWith(u8, type_s.string, "tool_") or
        std.mem.eql(u8, type_s.string, "tool_use") or
        std.mem.eql(u8, type_s.string, "tool_result"))
    {
        return makeToolEvent(gpa, root, type_s.string);
    }

    if (std.mem.eql(u8, type_s.string, "assistant") or
        std.mem.eql(u8, type_s.string, "message") or
        std.mem.eql(u8, type_s.string, "message_start") or
        std.mem.eql(u8, type_s.string, "message_stop") or
        std.mem.eql(u8, type_s.string, "content_block_stop") or
        std.mem.eql(u8, type_s.string, "result") or
        std.mem.eql(u8, type_s.string, "system") or
        std.mem.eql(u8, type_s.string, "init"))
    {
        return null;
    }

    const text = extractText(root) orelse return null;
    return makeEvent(gpa, .agent, text, type_s.string);
}

fn parseCodexStreamEvent(gpa: std.mem.Allocator, root: std.json.Value) !?StreamEvent {
    if (root.object.get("method")) |method| {
        if (method != .string) return error.BadType;
        return parseCodexMethodEvent(gpa, method.string, root.object.get("params"));
    }

    if (root.object.get("msg")) |msg| {
        if (msg != .object) return error.BadType;
        return parseCodexMsgEvent(gpa, msg);
    }

    if (root.object.get("type")) |type_v| {
        if (type_v != .string) return error.BadType;
        if (std.mem.eql(u8, type_v.string, "TurnComplete")) return null;
        const text = extractText(root) orelse return null;
        return makeEvent(gpa, .agent, text, type_v.string);
    }

    return error.NoType;
}

fn parseCodexMethodEvent(gpa: std.mem.Allocator, method: []const u8, maybe_params: ?std.json.Value) !?StreamEvent {
    if (std.mem.eql(u8, method, "item/agentMessage/delta")) {
        const params = maybe_params orelse return null;
        if (params != .object) return error.BadType;
        if (params.object.get("delta")) |delta| {
            if (delta == .string and delta.string.len > 0) {
                return makeEvent(gpa, .agent, delta.string, inline_stream_meta);
            }
        }
        return null;
    }

    if (std.mem.eql(u8, method, "turn/completed") or
        std.mem.eql(u8, method, "item/completed") or
        std.mem.eql(u8, method, "turn/started") or
        std.mem.eql(u8, method, "item/started"))
    {
        return null;
    }

    return null;
}

fn parseCodexMsgEvent(gpa: std.mem.Allocator, msg: std.json.Value) !?StreamEvent {
    const type_v = msg.object.get("type") orelse return error.NoType;
    if (type_v != .string) return error.BadType;
    const type_s = type_v.string;

    if (std.mem.eql(u8, type_s, "turn_complete")) return null;
    if (std.mem.eql(u8, type_s, "text")) {
        if (msg.object.get("content")) |content| {
            if (content == .string and content.string.len > 0) {
                return makeEvent(gpa, .agent, content.string, inline_stream_meta);
            }
        }
        return null;
    }

    const text = extractText(msg) orelse return null;
    return makeEvent(gpa, .agent, text, type_s);
}

fn parseGenericStreamEvent(gpa: std.mem.Allocator, root: std.json.Value) !?StreamEvent {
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
            return null
        else
            .agent;

    const meta = if (std.mem.eql(u8, type_s, "message_update")) inline_stream_meta else type_s;
    if (kind == .tool) return makeToolEvent(gpa, root, meta);

    const text = extractText(root) orelse return null;
    return makeEvent(gpa, kind, text, meta);
}

fn makeToolEvent(gpa: std.mem.Allocator, root: std.json.Value, meta: []const u8) !?StreamEvent {
    var summary: std.ArrayList(u8) = .empty;
    errdefer summary.deinit(gpa);

    try appendToolSummary(gpa, &summary, root);
    if (summary.items.len == 0) {
        const text = extractText(root) orelse return null;
        return makeEvent(gpa, .tool, text, meta);
    }

    const text = try summary.toOwnedSlice(gpa);
    errdefer gpa.free(text);
    return .{
        .kind = .tool,
        .text = text,
        .meta = try gpa.dupe(u8, meta),
    };
}

fn appendToolSummary(gpa: std.mem.Allocator, out: *std.ArrayList(u8), root: std.json.Value) !void {
    if (root != .object) return;

    if (firstStringField(root, &.{ "tool_name", "toolName", "name", "command" })) |name| {
        try appendCollapsedExcerpt(gpa, out, name, 80);
    }

    for ([_][]const u8{ "input", "arguments", "args", "parameters", "params" }) |field| {
        if (root.object.get(field)) |value| {
            if (try appendToolValueExcerpt(gpa, out, value)) return;
        }
    }

    for ([_][]const u8{ "content", "output", "stdout", "stderr", "result", "message", "text" }) |field| {
        if (root.object.get(field)) |value| {
            if (try appendToolValueExcerpt(gpa, out, value)) return;
        }
    }
}

fn appendToolValueExcerpt(gpa: std.mem.Allocator, out: *std.ArrayList(u8), value: std.json.Value) !bool {
    switch (value) {
        .string => |s| return try appendToolStringExcerpt(gpa, out, s),
        .object => {
            if (value.object.count() == 0) return false;
            for ([_][]const u8{ "command", "path", "file_path", "pattern", "query", "description", "text", "content", "output", "stdout", "stderr", "result" }) |field| {
                if (value.object.get(field)) |nested| {
                    if (try appendToolValueExcerpt(gpa, out, nested)) return true;
                }
            }
            const json = try std.json.Stringify.valueAlloc(gpa, value, .{});
            defer gpa.free(json);
            return try appendToolStringExcerpt(gpa, out, json);
        },
        .array => |items| {
            if (items.items.len == 0) return false;
            for (items.items) |item| {
                if (try appendToolValueExcerpt(gpa, out, item)) return true;
            }
            return false;
        },
        else => {
            const json = try std.json.Stringify.valueAlloc(gpa, value, .{});
            defer gpa.free(json);
            return try appendToolStringExcerpt(gpa, out, json);
        },
    }
}

fn appendToolStringExcerpt(gpa: std.mem.Allocator, out: *std.ArrayList(u8), text: []const u8) !bool {
    const trimmed = std.mem.trim(u8, text, " \t\r\n");
    if (trimmed.len == 0) return false;
    if (out.items.len > 0 and std.mem.eql(u8, out.items, trimmed)) return false;
    if (out.items.len > 0) try out.appendSlice(gpa, " — ");
    try appendCollapsedExcerpt(gpa, out, trimmed, 160);
    return true;
}

fn appendCollapsedExcerpt(gpa: std.mem.Allocator, out: *std.ArrayList(u8), text: []const u8, max_bytes: usize) !void {
    var wrote_space = false;
    var written: usize = 0;
    for (text) |c| {
        if (written >= max_bytes) break;
        if (std.ascii.isWhitespace(c)) {
            wrote_space = out.items.len > 0;
            continue;
        }
        if (wrote_space and written < max_bytes) {
            try out.append(gpa, ' ');
            written += 1;
            wrote_space = false;
            if (written >= max_bytes) break;
        }
        try out.append(gpa, c);
        written += 1;
    }
    if (text.len > max_bytes and out.items.len >= 1) try out.appendSlice(gpa, "…");
}

fn firstStringField(v: std.json.Value, fields: []const []const u8) ?[]const u8 {
    if (v != .object) return null;
    for (fields) |field| {
        if (v.object.get(field)) |value| if (value == .string and value.string.len > 0) return value.string;
    }
    return null;
}

fn makeEvent(gpa: std.mem.Allocator, kind: state.LogKind, text: []const u8, meta: []const u8) !?StreamEvent {
    if (text.len == 0) return null;
    return .{
        .kind = kind,
        .text = try gpa.dupe(u8, text),
        .meta = try gpa.dupe(u8, meta),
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
    if (v.object.get("tool_name")) |name| if (name == .string) return name.string;
    if (v.object.get("name")) |name| if (name == .string) return name.string;
    if (v.object.get("command")) |cmd| if (cmd == .string) return cmd.string;
    return null;
}

test "buildArgv adds claude streaming defaults once" {
    var gpa = std.heap.DebugAllocator(.{}){};
    defer _ = gpa.deinit();
    const a = gpa.allocator();

    var ctx = Ctx{
        .gpa = a,
        .adapter = undefined,
        .sp = undefined,
        .session_id = try a.dupe(u8, "s1"),
        .kind = .claude,
        .bin = try a.dupe(u8, "claude"),
        .args = try a.alloc([]u8, 0),
        .prompt = try a.dupe(u8, "hello"),
        .cwd = null,
    };
    defer {
        a.free(ctx.session_id);
        a.free(ctx.bin);
        a.free(ctx.args);
        a.free(ctx.prompt);
    }

    var argv: std.ArrayList([]const u8) = .empty;
    defer argv.deinit(a);
    try buildArgv(&ctx, &argv);

    try std.testing.expect(hasAny(argv.items, &.{"--output-format=stream-json"}));
    try std.testing.expect(hasAny(argv.items, &.{"--include-partial-messages"}));
}

test "buildArgv adds codex json mode once" {
    var gpa = std.heap.DebugAllocator(.{}){};
    defer _ = gpa.deinit();
    const a = gpa.allocator();

    var ctx = Ctx{
        .gpa = a,
        .adapter = undefined,
        .sp = undefined,
        .session_id = try a.dupe(u8, "s1"),
        .kind = .codex,
        .bin = try a.dupe(u8, "codex"),
        .args = try a.alloc([]u8, 0),
        .prompt = try a.dupe(u8, "hello"),
        .cwd = null,
    };
    defer {
        a.free(ctx.session_id);
        a.free(ctx.bin);
        a.free(ctx.args);
        a.free(ctx.prompt);
    }

    var argv: std.ArrayList([]const u8) = .empty;
    defer argv.deinit(a);
    try buildArgv(&ctx, &argv);

    try std.testing.expect(hasAny(argv.items, &.{"--json"}));
}

test "parseStreamJson handles claude text deltas" {
    var gpa = std.heap.DebugAllocator(.{}){};
    defer _ = gpa.deinit();
    const a = gpa.allocator();

    const event = (try parseStreamJson(a, .claude,
        \\{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello"}}
    )).?;
    defer event.deinit(a);

    try std.testing.expectEqual(state.LogKind.agent, event.kind);
    try std.testing.expectEqualStrings("Hello", event.text);
    try std.testing.expectEqualStrings(inline_stream_meta, event.meta);
}

test "parseStreamJson summarizes claude tool use with input excerpt" {
    var gpa = std.heap.DebugAllocator(.{}){};
    defer _ = gpa.deinit();
    const a = gpa.allocator();

    const event = (try parseStreamJson(a, .claude,
        \\{"type":"content_block_start","content_block":{"type":"tool_use","name":"Read","input":{"path":"src/main.zig"}}}
    )).?;
    defer event.deinit(a);

    try std.testing.expectEqual(state.LogKind.tool, event.kind);
    try std.testing.expectEqualStrings("Read — src/main.zig", event.text);
    try std.testing.expectEqualStrings("tool_use", event.meta);
}

test "buildArgv adds opencode and pi json modes" {
    var gpa = std.heap.DebugAllocator(.{}){};
    defer _ = gpa.deinit();
    const a = gpa.allocator();

    var open_ctx = Ctx{
        .gpa = a,
        .adapter = undefined,
        .sp = undefined,
        .session_id = try a.dupe(u8, "s1"),
        .kind = .opencode,
        .bin = try a.dupe(u8, "opencode"),
        .args = try a.alloc([]u8, 0),
        .prompt = try a.dupe(u8, "hello"),
        .cwd = null,
    };
    defer {
        a.free(open_ctx.session_id);
        a.free(open_ctx.bin);
        a.free(open_ctx.args);
        a.free(open_ctx.prompt);
    }
    var open_argv: std.ArrayList([]const u8) = .empty;
    defer open_argv.deinit(a);
    try buildArgv(&open_ctx, &open_argv);
    try std.testing.expect(hasAny(open_argv.items, &.{"--format"}));
    try std.testing.expect(hasAny(open_argv.items, &.{"json"}));

    var pi_ctx = Ctx{
        .gpa = a,
        .adapter = undefined,
        .sp = undefined,
        .session_id = try a.dupe(u8, "s2"),
        .kind = .pi,
        .bin = try a.dupe(u8, "pi"),
        .args = try a.alloc([]u8, 0),
        .prompt = try a.dupe(u8, "hello"),
        .cwd = null,
    };
    defer {
        a.free(pi_ctx.session_id);
        a.free(pi_ctx.bin);
        a.free(pi_ctx.args);
        a.free(pi_ctx.prompt);
    }
    var pi_argv: std.ArrayList([]const u8) = .empty;
    defer pi_argv.deinit(a);
    try buildArgv(&pi_ctx, &pi_argv);
    try std.testing.expect(hasAny(pi_argv.items, &.{"--mode"}));
    try std.testing.expect(hasAny(pi_argv.items, &.{"json"}));
    try std.testing.expect(hasAny(pi_argv.items, &.{"-p"}));
}

test "parseStreamJson handles codex delta notifications" {
    var gpa = std.heap.DebugAllocator(.{}){};
    defer _ = gpa.deinit();
    const a = gpa.allocator();

    const event = (try parseStreamJson(a, .codex,
        \\{"method":"item/agentMessage/delta","params":{"itemId":"msg_1","delta":"Running"}}
    )).?;
    defer event.deinit(a);

    try std.testing.expectEqual(state.LogKind.agent, event.kind);
    try std.testing.expectEqualStrings("Running", event.text);
    try std.testing.expectEqualStrings(inline_stream_meta, event.meta);
}

test "parseStreamJson handles generic pi and opencode tool events" {
    var gpa = std.heap.DebugAllocator(.{}){};
    defer _ = gpa.deinit();
    const a = gpa.allocator();

    const pi_event = (try parseStreamJson(a, .generic,
        \\{"type":"tool_execution_start","tool_name":"read"}
    )).?;
    defer pi_event.deinit(a);
    try std.testing.expectEqual(state.LogKind.tool, pi_event.kind);
    try std.testing.expectEqualStrings("read", pi_event.text);
    try std.testing.expectEqualStrings("tool_execution_start", pi_event.meta);

    const pi_with_input = (try parseStreamJson(a, .generic,
        \\{"type":"tool_execution_start","tool_name":"bash","input":{"command":"pwd"}}
    )).?;
    defer pi_with_input.deinit(a);
    try std.testing.expectEqual(state.LogKind.tool, pi_with_input.kind);
    try std.testing.expectEqualStrings("bash — pwd", pi_with_input.text);

    const open_event = (try parseStreamJson(a, .generic,
        \\{"type":"message_update","content":"hello"}
    )).?;
    defer open_event.deinit(a);
    try std.testing.expectEqual(state.LogKind.agent, open_event.kind);
    try std.testing.expectEqualStrings("hello", open_event.text);
    try std.testing.expectEqualStrings(inline_stream_meta, open_event.meta);
}
