//! State layer: typed domain, a `StateProvider` vtable, and a JSON-file
//! backend that reads/writes `~/.atelier/{projects.json,sessions/<id>.json}`.
//! Callers pass an arena allocator for reads; all returned slices and
//! nested strings are owned by that arena and freed on `arena.deinit()`.

const std = @import("std");
const Allocator = std.mem.Allocator;

// ─── Types ────────────────────────────────────────────────────────────────

pub const ProjectStatus = enum { active, idle, archived };
pub const SessionStatus = enum { running, paused, completed, failed };
pub const LogKind = enum { user, agent, reasoning, tool, complete };

pub const Project = struct {
    id: []const u8,
    name: []const u8,
    path: []const u8,
    status: ProjectStatus,
    active_sessions: u32,
    archived_sessions: u32,
    touched_at_ms: i64,
};

pub const LogEntry = struct {
    timestamp_ms: i64,
    kind: LogKind,
    content: []const u8,
    meta: []const u8 = "",
};

pub const Session = struct {
    id: []const u8,
    project_id: []const u8,
    title: []const u8,
    model: []const u8,
    backend: []const u8,
    branch: []const u8,
    status: SessionStatus,
    status_text: []const u8,
    progress: f32,
    started_at_ms: i64,
    updated_at_ms: i64,
    tokens: u64,
    log: []const LogEntry,
};

// ─── StateProvider vtable ─────────────────────────────────────────────────

pub const StateProvider = struct {
    ptr: *anyopaque,
    vt: *const VTable,

    pub const VTable = struct {
        listProjects: *const fn (*anyopaque, Allocator) anyerror![]Project,
        listSessions: *const fn (*anyopaque, Allocator, ?[]const u8) anyerror![]Session,
        getSession: *const fn (*anyopaque, Allocator, []const u8) anyerror!?Session,
        upsertProject: *const fn (*anyopaque, Project) anyerror!void,
        createSession: *const fn (*anyopaque, Session) anyerror!void,
        appendLog: *const fn (*anyopaque, []const u8, LogEntry) anyerror!void,
    };

    pub fn listProjects(self: StateProvider, a: Allocator) ![]Project {
        return self.vt.listProjects(self.ptr, a);
    }
    pub fn listSessions(self: StateProvider, a: Allocator, project_id: ?[]const u8) ![]Session {
        return self.vt.listSessions(self.ptr, a, project_id);
    }
    pub fn getSession(self: StateProvider, a: Allocator, id: []const u8) !?Session {
        return self.vt.getSession(self.ptr, a, id);
    }
    pub fn upsertProject(self: StateProvider, p: Project) !void {
        return self.vt.upsertProject(self.ptr, p);
    }
    pub fn createSession(self: StateProvider, s: Session) !void {
        return self.vt.createSession(self.ptr, s);
    }
    pub fn appendLog(self: StateProvider, session_id: []const u8, e: LogEntry) !void {
        return self.vt.appendLog(self.ptr, session_id, e);
    }
};

// ─── JSON backend ─────────────────────────────────────────────────────────

pub const JsonProvider = struct {
    gpa: Allocator,
    /// Absolute path to `~/.atelier` (or whatever base dir was passed).
    base_dir: []u8,

    pub fn init(gpa: Allocator, base_dir: []const u8) !JsonProvider {
        const dir_owned = try gpa.dupe(u8, base_dir);
        errdefer gpa.free(dir_owned);
        try std.fs.cwd().makePath(dir_owned);
        const sessions_dir = try std.fs.path.join(gpa, &.{ dir_owned, "sessions" });
        defer gpa.free(sessions_dir);
        try std.fs.cwd().makePath(sessions_dir);
        return .{ .gpa = gpa, .base_dir = dir_owned };
    }

    pub fn deinit(self: *JsonProvider) void {
        self.gpa.free(self.base_dir);
        self.* = undefined;
    }

    pub fn provider(self: *JsonProvider) StateProvider {
        return .{ .ptr = self, .vt = &vtable };
    }

    /// If `projects.json` does not exist, populate the store with realistic
    /// seed data so the Dashboard has something to render on first run.
    pub fn ensureSeeded(self: *JsonProvider) !void {
        const path = try projectsPath(self.gpa, self.base_dir);
        defer self.gpa.free(path);
        std.fs.cwd().access(path, .{}) catch |err| switch (err) {
            error.FileNotFound => try writeSeed(self),
            else => return err,
        };
    }

    // ── vtable ────

    const vtable: StateProvider.VTable = .{
        .listProjects = listProjectsImpl,
        .listSessions = listSessionsImpl,
        .getSession = getSessionImpl,
        .upsertProject = upsertProjectImpl,
        .createSession = createSessionImpl,
        .appendLog = appendLogImpl,
    };

    fn cast(ptr: *anyopaque) *JsonProvider {
        return @ptrCast(@alignCast(ptr));
    }

    fn listProjectsImpl(ptr: *anyopaque, a: Allocator) anyerror![]Project {
        const s = cast(ptr);
        const path = try projectsPath(a, s.base_dir);
        return readJsonSlice(Project, a, path) catch |err| switch (err) {
            error.FileNotFound => return &.{},
            else => err,
        };
    }

    fn listSessionsImpl(ptr: *anyopaque, a: Allocator, project_id: ?[]const u8) anyerror![]Session {
        const s = cast(ptr);
        const dir_path = try std.fs.path.join(a, &.{ s.base_dir, "sessions" });
        var dir = std.fs.cwd().openDir(dir_path, .{ .iterate = true }) catch |err| switch (err) {
            error.FileNotFound => return &.{},
            else => return err,
        };
        defer dir.close();

        var out: std.ArrayList(Session) = .empty;
        var it = dir.iterate();
        while (try it.next()) |entry| {
            if (entry.kind != .file) continue;
            if (!std.mem.endsWith(u8, entry.name, ".json")) continue;
            const full = try std.fs.path.join(a, &.{ dir_path, entry.name });
            const session = try readJsonValue(Session, a, full);
            if (project_id) |pid| if (!std.mem.eql(u8, session.project_id, pid)) continue;
            try out.append(a, session);
        }

        std.mem.sort(Session, out.items, {}, struct {
            fn lt(_: void, x: Session, y: Session) bool {
                return x.updated_at_ms > y.updated_at_ms;
            }
        }.lt);

        return try out.toOwnedSlice(a);
    }

    fn getSessionImpl(ptr: *anyopaque, a: Allocator, id: []const u8) anyerror!?Session {
        const s = cast(ptr);
        const path = try sessionPath(a, s.base_dir, id);
        std.fs.cwd().access(path, .{}) catch |err| switch (err) {
            error.FileNotFound => return null,
            else => return err,
        };
        return try readJsonValue(Session, a, path);
    }

    fn upsertProjectImpl(ptr: *anyopaque, p: Project) anyerror!void {
        const s = cast(ptr);
        var arena = std.heap.ArenaAllocator.init(s.gpa);
        defer arena.deinit();
        const a = arena.allocator();

        var list: std.ArrayList(Project) = .empty;
        const existing = listProjectsImpl(ptr, a) catch |err| switch (err) {
            error.FileNotFound => @as([]Project, &.{}),
            else => return err,
        };
        var found = false;
        for (existing) |e| {
            if (std.mem.eql(u8, e.id, p.id)) {
                try list.append(a, p);
                found = true;
            } else try list.append(a, e);
        }
        if (!found) try list.append(a, p);

        const path = try projectsPath(a, s.base_dir);
        try writeJson(s.gpa, a, path, list.items);
    }

    fn createSessionImpl(ptr: *anyopaque, session: Session) anyerror!void {
        const s = cast(ptr);
        var arena = std.heap.ArenaAllocator.init(s.gpa);
        defer arena.deinit();
        const a = arena.allocator();
        const path = try sessionPath(a, s.base_dir, session.id);
        try writeJson(s.gpa, a, path, session);
    }

    fn appendLogImpl(ptr: *anyopaque, session_id: []const u8, entry: LogEntry) anyerror!void {
        const s = cast(ptr);
        var arena = std.heap.ArenaAllocator.init(s.gpa);
        defer arena.deinit();
        const a = arena.allocator();

        var session = (try getSessionImpl(ptr, a, session_id)) orelse return error.FileNotFound;
        const log = try a.alloc(LogEntry, session.log.len + 1);
        @memcpy(log[0..session.log.len], session.log);
        log[session.log.len] = entry;
        session.log = log;
        session.updated_at_ms = entry.timestamp_ms;

        const path = try sessionPath(a, s.base_dir, session_id);
        try writeJson(s.gpa, a, path, session);
    }
};

// ─── I/O helpers ──────────────────────────────────────────────────────────

fn projectsPath(a: Allocator, base: []const u8) ![]u8 {
    return try std.fs.path.join(a, &.{ base, "projects.json" });
}

fn sessionPath(a: Allocator, base: []const u8, id: []const u8) ![]u8 {
    const file = try std.fmt.allocPrint(a, "{s}.json", .{id});
    defer a.free(file);
    return try std.fs.path.join(a, &.{ base, "sessions", file });
}

fn readJsonSlice(comptime T: type, a: Allocator, path: []const u8) ![]T {
    const data = try std.fs.cwd().readFileAlloc(a, path, 4 * 1024 * 1024);
    return try std.json.parseFromSliceLeaky([]T, a, data, .{});
}

fn readJsonValue(comptime T: type, a: Allocator, path: []const u8) !T {
    const data = try std.fs.cwd().readFileAlloc(a, path, 4 * 1024 * 1024);
    return try std.json.parseFromSliceLeaky(T, a, data, .{});
}

fn writeJson(gpa: Allocator, arena: Allocator, path: []const u8, value: anytype) !void {
    const bytes = try std.json.Stringify.valueAlloc(arena, value, .{ .whitespace = .indent_2 });
    _ = gpa;
    // atomicFile takes a scratch buffer to back its writer.
    var buf: [4096]u8 = undefined;
    var af = try std.fs.cwd().atomicFile(path, .{ .write_buffer = &buf, .make_path = true });
    defer af.deinit();
    try af.file_writer.interface.writeAll(bytes);
    try af.finish();
}

// ─── Seed ─────────────────────────────────────────────────────────────────

fn writeSeed(p: *JsonProvider) !void {
    var arena = std.heap.ArenaAllocator.init(p.gpa);
    defer arena.deinit();
    const a = arena.allocator();

    const now = std.time.milliTimestamp();
    const min = std.time.ms_per_min;

    const projects = [_]Project{
        .{
            .id = "sqlv",
            .name = "sqlv",
            .path = "~/code/sqlv",
            .status = .active,
            .active_sessions = 2,
            .archived_sessions = 1,
            .touched_at_ms = now - 2 * min,
        },
        .{
            .id = "dojo",
            .name = "dojo",
            .path = "~/code/dojo",
            .status = .active,
            .active_sessions = 1,
            .archived_sessions = 0,
            .touched_at_ms = now - 4 * 60 * min,
        },
        .{
            .id = "pencil",
            .name = "pencil",
            .path = "~/work/pencil",
            .status = .archived,
            .active_sessions = 0,
            .archived_sessions = 3,
            .touched_at_ms = now - 2 * 24 * 60 * min,
        },
        .{
            .id = "atelier-cli",
            .name = "atelier-cli",
            .path = "~/work/atelier-cli",
            .status = .idle,
            .active_sessions = 0,
            .archived_sessions = 0,
            .touched_at_ms = now - 7 * 24 * 60 * min,
        },
    };

    const path = try projectsPath(a, p.base_dir);
    try writeJson(p.gpa, a, path, &projects);

    const sessions = [_]Session{
        .{
            .id = "s-01",
            .project_id = "sqlv",
            .title = "sqlv — SQLite viewer",
            .model = "opus-4.6",
            .backend = "claude",
            .branch = "opus/sqlv-rework",
            .status = .running,
            .status_text = "editing src/main.rs",
            .progress = 0.62,
            .started_at_ms = now - 12 * min,
            .updated_at_ms = now - 1 * min,
            .tokens = 12480,
            .log = &[_]LogEntry{
                .{
                    .timestamp_ms = now - 12 * min,
                    .kind = .user,
                    .content = "Initialize jj repo, add gitignore, and commit the scaffolding.",
                    .meta = "",
                },
                .{
                    .timestamp_ms = now - 11 * min,
                    .kind = .agent,
                    .content = "Initialized repo in \".\". Working copy (@) now at: ptrypspu 9f6f5abb (empty). Parent commit (@-): zttxmtkz df4d41bc chore: create repo.",
                    .meta = "ran 3 commands",
                },
                .{
                    .timestamp_ms = now - 3 * min,
                    .kind = .reasoning,
                    .content = "The remote didn't recognise the bookmark — I'll create it with --allow-new and push again.",
                    .meta = "",
                },
                .{
                    .timestamp_ms = now - 1 * min,
                    .kind = .agent,
                    .content = "Repo pushed to origin. Main bookmark points to c64923c7. Ready for the next task.",
                    .meta = "task complete",
                },
            },
        },
        .{
            .id = "s-02",
            .project_id = "sqlv",
            .title = "sqlv — query parser tests",
            .model = "sonnet-4.6",
            .backend = "claude",
            .branch = "sonnet/tests",
            .status = .running,
            .status_text = "writing query parser tests",
            .progress = 0.45,
            .started_at_ms = now - 4 * min,
            .updated_at_ms = now - 30 * 1000,
            .tokens = 3100,
            .log = &.{},
        },
        .{
            .id = "s-03",
            .project_id = "dojo",
            .title = "dojo — refactor assertions",
            .model = "sonnet-4.6",
            .backend = "claude",
            .branch = "sonnet/asserts",
            .status = .running,
            .status_text = "refactoring assertions",
            .progress = 0.30,
            .started_at_ms = now - 271 * min,
            .updated_at_ms = now - 271 * min,
            .tokens = 9800,
            .log = &.{},
        },
    };

    for (sessions) |s| {
        const sp = try sessionPath(a, p.base_dir, s.id);
        try writeJson(p.gpa, a, sp, s);
    }
}

// ─── tests ────────────────────────────────────────────────────────────────

test "json round-trip projects + sessions" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-state" });
    defer std.testing.allocator.free(tmp_base);
    std.fs.cwd().deleteTree(tmp_base) catch {};

    var jp = try JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();

    try jp.ensureSeeded();

    const sp = jp.provider();
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const projects = try sp.listProjects(a);
    try std.testing.expect(projects.len >= 2);

    const sessions = try sp.listSessions(a, "sqlv");
    try std.testing.expect(sessions.len == 2);
    try std.testing.expect(std.mem.eql(u8, sessions[0].project_id, "sqlv"));
}

test "append log persists" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-append" });
    defer std.testing.allocator.free(tmp_base);
    std.fs.cwd().deleteTree(tmp_base) catch {};

    var jp = try JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();

    try sp.createSession(.{
        .id = "t1",
        .project_id = "x",
        .title = "t",
        .model = "opus-4.6",
        .backend = "mock",
        .branch = "main",
        .status = .running,
        .status_text = "",
        .progress = 0,
        .started_at_ms = 0,
        .updated_at_ms = 0,
        .tokens = 0,
        .log = &.{},
    });

    try sp.appendLog("t1", .{
        .timestamp_ms = 42,
        .kind = .agent,
        .content = "hello",
        .meta = "",
    });

    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const s = (try sp.getSession(arena.allocator(), "t1")) orelse return error.TestMissingSession;
    try std.testing.expectEqual(@as(usize, 1), s.log.len);
    try std.testing.expectEqual(@as(i64, 42), s.updated_at_ms);
    try std.testing.expect(std.mem.eql(u8, s.log[0].content, "hello"));
}
