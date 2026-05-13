//! State layer: typed domain, a `StateProvider` vtable, and a JSON-file
//! backend that reads/writes `~/.atelier/sessions/<id>.json`.
//! Callers pass an arena allocator for reads; all returned slices and
//! nested strings are owned by that arena and freed on `arena.deinit()`.

const std = @import("std");
const Allocator = std.mem.Allocator;

const max_json_file_bytes = 64 * 1024 * 1024;
const inline_stream_meta = "stream_chunk";

// ─── Types ────────────────────────────────────────────────────────────────

pub const ProjectStatus = enum { active, idle, archived };
pub const SessionStatus = enum { running, paused, completed, failed };
pub const LogKind = enum { user, agent, reasoning, tool, complete };

pub const LogAttachmentKind = enum { file, image, session };

pub const LogAttachment = struct {
    kind: LogAttachmentKind,
    label: []const u8,

    pub fn deinit(self: *LogAttachment, a: Allocator) void {
        a.free(self.label);
    }
};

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
    attachments: []const LogAttachment = &.{},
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
        deleteSession: *const fn (*anyopaque, []const u8) anyerror!void,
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
    pub fn deleteSession(self: StateProvider, session_id: []const u8) !void {
        return self.vt.deleteSession(self.ptr, session_id);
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
        try fsMakePath(dir_owned);
        const sessions_dir = try std.fs.path.join(gpa, &.{ dir_owned, "sessions" });
        defer gpa.free(sessions_dir);
        try fsMakePath(sessions_dir);
        return .{ .gpa = gpa, .base_dir = dir_owned };
    }

    pub fn deinit(self: *JsonProvider) void {
        self.gpa.free(self.base_dir);
        self.* = undefined;
    }

    pub fn provider(self: *JsonProvider) StateProvider {
        return .{ .ptr = self, .vt = &vtable };
    }

    /// Remove the old placeholder dataset from ~/.atelier.
    pub fn cleanupSeedData(self: *JsonProvider) !void {
        try cleanupSeedSessions(self.gpa, self.base_dir);
        try cleanupSeedProjects(self.gpa, self.base_dir);
        try compactStoredSessions(self.gpa, self.base_dir);
    }

    // ── vtable ────

    const vtable: StateProvider.VTable = .{
        .listProjects = listProjectsImpl,
        .listSessions = listSessionsImpl,
        .getSession = getSessionImpl,
        .upsertProject = upsertProjectImpl,
        .createSession = createSessionImpl,
        .deleteSession = deleteSessionImpl,
        .appendLog = appendLogImpl,
    };

    fn cast(ptr: *anyopaque) *JsonProvider {
        return @ptrCast(@alignCast(ptr));
    }

    fn listProjectsImpl(ptr: *anyopaque, a: Allocator) anyerror![]Project {
        const s = cast(ptr);
        const sessions = try listSessionsImpl(ptr, a, null);
        return try deriveProjects(a, s.base_dir, sessions);
    }

    fn listSessionsImpl(ptr: *anyopaque, a: Allocator, project_id: ?[]const u8) anyerror![]Session {
        const s = cast(ptr);
        const dir_path = try std.fs.path.join(a, &.{ s.base_dir, "sessions" });
        var threaded = std.Io.Threaded.init(a, .{});
        defer threaded.deinit();
        const io = threaded.io();
        var dir = std.Io.Dir.cwd().openDir(io, dir_path, .{ .iterate = true }) catch |err| switch (err) {
            error.FileNotFound => return &.{},
            else => return err,
        };
        defer dir.close(io);

        var out: std.ArrayList(Session) = .empty;
        var it = dir.iterate();
        while (try it.next(io)) |entry| {
            if (entry.kind != .file) continue;
            if (!std.mem.endsWith(u8, entry.name, ".json")) continue;
            const full = try std.fs.path.join(a, &.{ dir_path, entry.name });
            const session = readSession(a, full) catch continue;
            if (project_id) |pid| if (!std.mem.eql(u8, session.project_id, pid)) continue;
            try out.append(a, session);
        }

        std.mem.sort(Session, out.items, {}, sessionListLessThan);

        return try out.toOwnedSlice(a);
    }

    fn getSessionImpl(ptr: *anyopaque, a: Allocator, id: []const u8) anyerror!?Session {
        const s = cast(ptr);
        const path = try sessionPath(a, s.base_dir, id);
        fsAccess(path) catch |err| switch (err) {
            error.FileNotFound => return null,
            else => return err,
        };
        return try readSession(a, path);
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

    fn deleteSessionImpl(ptr: *anyopaque, session_id: []const u8) anyerror!void {
        const s = cast(ptr);
        var arena = std.heap.ArenaAllocator.init(s.gpa);
        defer arena.deinit();
        const path = try sessionPath(arena.allocator(), s.base_dir, session_id);
        fsDeleteFile(path) catch |err| switch (err) {
            error.FileNotFound => {},
            else => return err,
        };
    }

    fn appendLogImpl(ptr: *anyopaque, session_id: []const u8, entry: LogEntry) anyerror!void {
        const s = cast(ptr);
        var arena = std.heap.ArenaAllocator.init(s.gpa);
        defer arena.deinit();
        const a = arena.allocator();

        var session = (try getSessionImpl(ptr, a, session_id)) orelse return error.FileNotFound;
        session.log = try appendLogEntry(a, session.log, entry);
        session.updated_at_ms = entry.timestamp_ms;

        const path = try sessionPath(a, s.base_dir, session_id);
        try writeJson(s.gpa, a, path, session);
    }
};

// ─── Ordering helpers ─────────────────────────────────────────────────────

fn sessionListLessThan(_: void, x: Session, y: Session) bool {
    // Keep agent/session lists stable while work is happening. `updated_at_ms`
    // changes on every appended log line, so sorting by it makes an agent jump
    // to the top as soon as the user sends a request. Creation time is stable;
    // project/id tie-breakers make the result deterministic across filesystem
    // iteration orders.
    if (x.started_at_ms != y.started_at_ms) return x.started_at_ms > y.started_at_ms;
    if (!std.mem.eql(u8, x.project_id, y.project_id)) return std.mem.lessThan(u8, x.project_id, y.project_id);
    return std.mem.lessThan(u8, x.id, y.id);
}

// ─── I/O helpers ──────────────────────────────────────────────────────────

fn fsMakePath(path: []const u8) !void {
    var threaded = std.Io.Threaded.init(std.heap.page_allocator, .{});
    defer threaded.deinit();
    try std.Io.Dir.cwd().createDirPath(threaded.io(), path);
}

fn fsAccess(path: []const u8) !void {
    var threaded = std.Io.Threaded.init(std.heap.page_allocator, .{});
    defer threaded.deinit();
    try std.Io.Dir.cwd().access(threaded.io(), path, .{});
}

fn fsDeleteFile(path: []const u8) !void {
    var threaded = std.Io.Threaded.init(std.heap.page_allocator, .{});
    defer threaded.deinit();
    try std.Io.Dir.cwd().deleteFile(threaded.io(), path);
}

fn fsReadFileAlloc(a: Allocator, path: []const u8, max_bytes: usize) ![]u8 {
    var threaded = std.Io.Threaded.init(a, .{});
    defer threaded.deinit();
    return try std.Io.Dir.cwd().readFileAlloc(threaded.io(), path, a, .limited(max_bytes));
}

fn fsWriteFile(path: []const u8, bytes: []const u8) !void {
    var threaded = std.Io.Threaded.init(std.heap.page_allocator, .{});
    defer threaded.deinit();
    const io = threaded.io();

    const temp_path = try std.fmt.allocPrint(std.heap.page_allocator, "{s}.tmp-{d}-{d}", .{ path, milliTimestamp(), std.Thread.getCurrentId() });
    defer std.heap.page_allocator.free(temp_path);
    errdefer std.Io.Dir.cwd().deleteFile(io, temp_path) catch {};

    var file = try std.Io.Dir.cwd().createFile(io, temp_path, .{});
    errdefer file.close(io);
    try file.writeStreamingAll(io, bytes);
    file.close(io);
    try std.Io.Dir.rename(.cwd(), temp_path, .cwd(), path, io);
}

fn fsDeleteTree(path: []const u8) void {
    var threaded = std.Io.Threaded.init(std.heap.page_allocator, .{});
    defer threaded.deinit();
    std.Io.Dir.cwd().deleteTree(threaded.io(), path) catch {};
}

fn milliTimestamp() i64 {
    var ts: std.c.timespec = undefined;
    if (std.c.clock_gettime(.REALTIME, &ts) != 0) return 0;
    return @as(i64, @intCast(ts.sec)) * 1000 + @divTrunc(@as(i64, @intCast(ts.nsec)), 1_000_000);
}

fn projectsPath(a: Allocator, base: []const u8) ![]u8 {
    return try std.fs.path.join(a, &.{ base, "projects.json" });
}

fn sessionPath(a: Allocator, base: []const u8, id: []const u8) ![]u8 {
    const file = try std.fmt.allocPrint(a, "{s}.json", .{id});
    defer a.free(file);
    return try std.fs.path.join(a, &.{ base, "sessions", file });
}

const ProjectAggregate = struct {
    id: []const u8,
    running_or_paused: u32 = 0,
    archived: u32 = 0,
    touched_at_ms: i64 = 0,
};

fn deriveProjects(a: Allocator, base_dir: []const u8, sessions: []const Session) ![]Project {
    _ = base_dir;
    var aggs: std.ArrayList(ProjectAggregate) = .empty;
    defer aggs.deinit(a);

    for (sessions) |session| {
        const idx = findProjectAggregate(aggs.items, session.project_id) orelse blk: {
            try aggs.append(a, .{ .id = try a.dupe(u8, session.project_id) });
            break :blk aggs.items.len - 1;
        };
        var agg = &aggs.items[idx];
        switch (session.status) {
            .running, .paused => agg.running_or_paused += 1,
            .completed, .failed => agg.archived += 1,
        }
        agg.touched_at_ms = @max(agg.touched_at_ms, session.updated_at_ms);
    }

    var projects: std.ArrayList(Project) = .empty;
    defer projects.deinit(a);

    for (aggs.items) |agg| {
        const display = try deriveProjectDisplay(a, agg.id);
        try projects.append(a, .{
            .id = try a.dupe(u8, agg.id),
            .name = display.name,
            .path = display.path,
            .status = if (agg.running_or_paused > 0) .active else .archived,
            .active_sessions = agg.running_or_paused,
            .archived_sessions = agg.archived,
            .touched_at_ms = agg.touched_at_ms,
        });
    }

    std.mem.sort(Project, projects.items, {}, struct {
        fn lt(_: void, x: Project, y: Project) bool {
            return x.touched_at_ms > y.touched_at_ms;
        }
    }.lt);
    return try projects.toOwnedSlice(a);
}

fn findProjectAggregate(items: []const ProjectAggregate, id: []const u8) ?usize {
    for (items, 0..) |item, idx| {
        if (std.mem.eql(u8, item.id, id)) return idx;
    }
    return null;
}

const ProjectDisplay = struct {
    name: []const u8,
    path: []const u8,
};

fn deriveProjectDisplay(a: Allocator, id: []const u8) !ProjectDisplay {
    if (!looksLikePath(id)) {
        return .{
            .name = try a.dupe(u8, id),
            .path = try a.dupe(u8, ""),
        };
    }

    const trimmed = std.mem.trimEnd(u8, id, "/");
    const base = std.fs.path.basename(trimmed);
    const name = if (base.len > 0) base else trimmed;
    return .{
        .name = try a.dupe(u8, name),
        .path = try a.dupe(u8, id),
    };
}

fn looksLikePath(id: []const u8) bool {
    return std.mem.startsWith(u8, id, "~/") or
        std.mem.startsWith(u8, id, "./") or
        std.mem.startsWith(u8, id, "../") or
        std.mem.startsWith(u8, id, "/") or
        std.mem.indexOfScalar(u8, id, '/') != null;
}

const seeded_project_ids = [_][]const u8{ "sqlv", "dojo", "pencil", "atelier-cli" };
const seeded_session_ids = [_][]const u8{ "s-01", "s-02", "s-03" };

fn cleanupSeedSessions(gpa: Allocator, base_dir: []const u8) !void {
    var arena = std.heap.ArenaAllocator.init(gpa);
    defer arena.deinit();
    const a = arena.allocator();

    for (seeded_session_ids) |id| {
        const path = try sessionPath(a, base_dir, id);
        fsDeleteFile(path) catch |err| switch (err) {
            error.FileNotFound => {},
            else => return err,
        };
    }
}

fn cleanupSeedProjects(gpa: Allocator, base_dir: []const u8) !void {
    var arena = std.heap.ArenaAllocator.init(gpa);
    defer arena.deinit();
    const a = arena.allocator();
    const path = try projectsPath(a, base_dir);
    const projects = readJsonSlice(Project, a, path) catch |err| switch (err) {
        error.FileNotFound => return,
        else => return err,
    };

    var filtered: std.ArrayList(Project) = .empty;
    for (projects) |project| {
        if (isSeedProject(project.id)) continue;
        try filtered.append(a, project);
    }

    if (filtered.items.len == 0) {
        fsDeleteFile(path) catch |err| switch (err) {
            error.FileNotFound => {},
            else => return err,
        };
        return;
    }
    try writeJson(gpa, a, path, filtered.items);
}

fn isSeedProject(id: []const u8) bool {
    for (seeded_project_ids) |seed_id| {
        if (std.mem.eql(u8, id, seed_id)) return true;
    }
    return false;
}

fn compactStoredSessions(gpa: Allocator, base_dir: []const u8) !void {
    var arena = std.heap.ArenaAllocator.init(gpa);
    defer arena.deinit();
    const a = arena.allocator();

    const dir_path = try std.fs.path.join(a, &.{ base_dir, "sessions" });
    var threaded = std.Io.Threaded.init(a, .{});
    defer threaded.deinit();
    const io = threaded.io();
    var dir = std.Io.Dir.cwd().openDir(io, dir_path, .{ .iterate = true }) catch |err| switch (err) {
        error.FileNotFound => return,
        else => return err,
    };
    defer dir.close(io);

    var it = dir.iterate();
    while (try it.next(io)) |entry| {
        if (entry.kind != .file) continue;
        if (!std.mem.endsWith(u8, entry.name, ".json")) continue;
        const full = try std.fs.path.join(a, &.{ dir_path, entry.name });
        var session = readJsonValue(Session, a, full) catch continue;
        const compacted = try compactLog(a, session.log);
        if (compacted.len == session.log.len) continue;
        session.log = compacted;
        try writeJson(gpa, a, full, session);
    }
}

fn readJsonSlice(comptime T: type, a: Allocator, path: []const u8) ![]T {
    const data = try fsReadFileAlloc(a, path, max_json_file_bytes);
    return try std.json.parseFromSliceLeaky([]T, a, data, .{});
}

fn readJsonValue(comptime T: type, a: Allocator, path: []const u8) !T {
    const data = try fsReadFileAlloc(a, path, max_json_file_bytes);
    return try std.json.parseFromSliceLeaky(T, a, data, .{});
}

fn readSession(a: Allocator, path: []const u8) !Session {
    var session = try readJsonValue(Session, a, path);
    session.log = try compactLog(a, session.log);
    return session;
}

fn appendLogEntry(a: Allocator, log: []const LogEntry, entry: LogEntry) ![]LogEntry {
    if (log.len > 0 and canCoalesceLogEntries(log[log.len - 1], entry)) {
        const out = try a.alloc(LogEntry, log.len);
        @memcpy(out, log);
        const last = &out[out.len - 1];
        last.content = try std.fmt.allocPrint(a, "{s}{s}", .{ last.content, entry.content });
        last.timestamp_ms = entry.timestamp_ms;
        return out;
    }

    const out = try a.alloc(LogEntry, log.len + 1);
    @memcpy(out[0..log.len], log);
    out[log.len] = entry;
    return out;
}

fn compactLog(a: Allocator, log: []const LogEntry) ![]LogEntry {
    var out: std.ArrayList(LogEntry) = .empty;
    for (log) |entry| {
        if (out.items.len > 0 and canCoalesceLogEntries(out.items[out.items.len - 1], entry)) {
            const last = &out.items[out.items.len - 1];
            last.content = try std.fmt.allocPrint(a, "{s}{s}", .{ last.content, entry.content });
            last.timestamp_ms = entry.timestamp_ms;
            continue;
        }
        try out.append(a, entry);
    }
    return out.toOwnedSlice(a);
}

fn canCoalesceLogEntries(left: LogEntry, right: LogEntry) bool {
    return left.kind == right.kind and
        std.mem.eql(u8, left.meta, inline_stream_meta) and
        std.mem.eql(u8, right.meta, inline_stream_meta) and
        left.attachments.len == 0 and
        right.attachments.len == 0;
}

fn writeJson(gpa: Allocator, arena: Allocator, path: []const u8, value: anytype) !void {
    const bytes = try std.json.Stringify.valueAlloc(arena, value, .{ .whitespace = .indent_2 });
    _ = gpa;
    try fsWriteFile(path, bytes);
}

// ─── Seed ─────────────────────────────────────────────────────────────────

fn writeSeed(p: *JsonProvider) !void {
    var arena = std.heap.ArenaAllocator.init(p.gpa);
    defer arena.deinit();
    const a = arena.allocator();

    const now = milliTimestamp();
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
    fsDeleteTree(tmp_base);

    var jp = try JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();
    try sp.createSession(.{
        .id = "t1",
        .project_id = "~/workspace/atelier",
        .title = "atelier — first",
        .model = "opus-4.6",
        .backend = "claude",
        .branch = "main",
        .status = .running,
        .status_text = "building",
        .progress = 0,
        .started_at_ms = 10,
        .updated_at_ms = 20,
        .tokens = 0,
        .log = &.{},
    });
    try sp.createSession(.{
        .id = "t2",
        .project_id = "~/workspace/atelier",
        .title = "atelier — second",
        .model = "sonnet-4.6",
        .backend = "claude",
        .branch = "main",
        .status = .completed,
        .status_text = "done",
        .progress = 1,
        .started_at_ms = 30,
        .updated_at_ms = 40,
        .tokens = 0,
        .log = &.{},
    });
    try sp.createSession(.{
        .id = "t3",
        .project_id = "scratch",
        .title = "scratch — work",
        .model = "opus-4.6",
        .backend = "claude",
        .branch = "main",
        .status = .running,
        .status_text = "working",
        .progress = 0,
        .started_at_ms = 50,
        .updated_at_ms = 60,
        .tokens = 0,
        .log = &.{},
    });

    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const projects = try sp.listProjects(a);
    try std.testing.expect(projects.len >= 2);
    try std.testing.expectEqualStrings("scratch", projects[0].id);
    try std.testing.expectEqualStrings("atelier", projects[1].name);
    try std.testing.expectEqualStrings("~/workspace/atelier", projects[1].path);
    try std.testing.expectEqual(@as(u32, 1), projects[1].active_sessions);
    try std.testing.expectEqual(@as(u32, 1), projects[1].archived_sessions);

    const sessions = try sp.listSessions(a, "~/workspace/atelier");
    try std.testing.expect(sessions.len == 2);
    try std.testing.expect(std.mem.eql(u8, sessions[0].project_id, "~/workspace/atelier"));
}

test "listSessions ignores updated_at when ordering" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-session-order" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();

    try sp.createSession(.{
        .id = "older",
        .project_id = "x",
        .title = "older",
        .model = "opus-4.6",
        .backend = "mock",
        .branch = "main",
        .status = .running,
        .status_text = "",
        .progress = 0,
        .started_at_ms = 10,
        .updated_at_ms = 10,
        .tokens = 0,
        .log = &.{},
    });
    try sp.createSession(.{
        .id = "newer",
        .project_id = "x",
        .title = "newer",
        .model = "opus-4.6",
        .backend = "mock",
        .branch = "main",
        .status = .running,
        .status_text = "",
        .progress = 0,
        .started_at_ms = 20,
        .updated_at_ms = 20,
        .tokens = 0,
        .log = &.{},
    });

    // Updating the older session must not make it jump above the newer one.
    try sp.appendLog("older", .{ .timestamp_ms = 30, .kind = .user, .content = "continue", .meta = "" });

    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const sessions = try sp.listSessions(arena.allocator(), "x");
    try std.testing.expectEqual(@as(usize, 2), sessions.len);
    try std.testing.expectEqualStrings("newer", sessions[0].id);
    try std.testing.expectEqualStrings("older", sessions[1].id);
}

test "append log coalesces inline stream chunks" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-coalesce" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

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

    try sp.appendLog("t1", .{ .timestamp_ms = 1, .kind = .agent, .content = "hel", .meta = inline_stream_meta });
    try sp.appendLog("t1", .{ .timestamp_ms = 2, .kind = .agent, .content = "lo", .meta = inline_stream_meta });

    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const s = (try sp.getSession(arena.allocator(), "t1")) orelse return error.TestMissingSession;
    try std.testing.expectEqual(@as(usize, 1), s.log.len);
    try std.testing.expectEqualStrings("hello", s.log[0].content);
    try std.testing.expectEqual(@as(i64, 2), s.updated_at_ms);
}

test "append log persists" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-append" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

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

test "append log persists attachment summaries" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-append-attachments" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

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
        .kind = .user,
        .content = "count these",
        .meta = "",
        .attachments = &[_]LogAttachment{
            .{ .kind = .image, .label = "Screenshot 2026-04-23 at 09.49.57.png" },
        },
    });

    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const s = (try sp.getSession(arena.allocator(), "t1")) orelse return error.TestMissingSession;
    try std.testing.expectEqual(@as(usize, 1), s.log.len);
    try std.testing.expectEqual(@as(usize, 1), s.log[0].attachments.len);
    try std.testing.expectEqual(LogAttachmentKind.image, s.log[0].attachments[0].kind);
    try std.testing.expectEqualStrings("Screenshot 2026-04-23 at 09.49.57.png", s.log[0].attachments[0].label);
}

test "delete session removes persisted json" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-delete" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();

    try sp.createSession(.{
        .id = "t-delete",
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

    try sp.deleteSession("t-delete");
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    try std.testing.expect((try sp.getSession(arena.allocator(), "t-delete")) == null);
}

test "cleanup seed data removes known placeholder files" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-cleanup" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    try writeSeed(&jp);
    try jp.cleanupSeedData();

    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const projects = try jp.provider().listProjects(a);
    try std.testing.expectEqual(@as(usize, 0), projects.len);
    try std.testing.expect((try jp.provider().getSession(a, "s-01")) == null);
    try std.testing.expect((try jp.provider().getSession(a, "s-02")) == null);
    try std.testing.expect((try jp.provider().getSession(a, "s-03")) == null);
}
