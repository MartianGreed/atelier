const std = @import("std");
const vaxis = @import("vaxis");
const theme = @import("theme.zig");
const config = @import("config.zig");
const state = @import("state.zig");
const dashboard = @import("screens/dashboard.zig");
const new_session = @import("screens/new_session.zig");
const session_screen = @import("screens/session.zig");
const mock = @import("agents/mock.zig");

pub const std_options: std.Options = .{
    .log_level = .warn,
};

test {
    std.testing.refAllDecls(config);
    std.testing.refAllDecls(state);
    std.testing.refAllDecls(dashboard);
}

const Event = union(enum) {
    key_press: vaxis.Key,
    winsize: vaxis.Winsize,
    focus_in,
    focus_out,
};

const Route = enum { dashboard, new_session, session };

pub fn main() !void {
    var gpa = std.heap.GeneralPurposeAllocator(.{}){};
    defer _ = gpa.deinit();
    const allocator = gpa.allocator();

    const args = try std.process.argsAlloc(allocator);
    defer std.process.argsFree(allocator, args);

    if (args.len >= 2 and std.mem.eql(u8, args[1], "config")) {
        return runConfigSubcommand(allocator, args[2..]);
    }
    if (args.len >= 2 and std.mem.eql(u8, args[1], "state")) {
        return runStateSubcommand(allocator, args[2..]);
    }

    var cfg = config.load(allocator) catch |err| {
        std.debug.print("atelier: failed to load config: {s}\n", .{@errorName(err)});
        return err;
    };
    defer cfg.deinit();

    const paths = try config.resolveConfigPath(allocator);
    defer allocator.free(paths.full);
    defer allocator.free(paths.dir);

    var jp = try state.JsonProvider.init(allocator, paths.dir);
    defer jp.deinit();
    try jp.ensureSeeded();
    const provider = jp.provider();

    try runTui(allocator, &cfg, provider);
}

fn runConfigSubcommand(allocator: std.mem.Allocator, args: []const [:0]u8) !void {
    if (args.len == 0) {
        std.debug.print("usage: atelier config <path|check>\n", .{});
        return;
    }
    if (std.mem.eql(u8, args[0], "path")) {
        const p = try config.resolveConfigPath(allocator);
        defer allocator.free(p.full);
        defer allocator.free(p.dir);
        std.debug.print("{s}\n", .{p.full});
        return;
    }
    if (std.mem.eql(u8, args[0], "check")) {
        var cfg = config.load(allocator) catch |err| {
            std.debug.print("invalid: {s}\n", .{@errorName(err)});
            return err;
        };
        defer cfg.deinit();
        std.debug.print(
            "ok: {d} global, {d} dashboard, {d} new_session, {d} session bindings\n",
            .{ cfg.global.len, cfg.dashboard.len, cfg.new_session.len, cfg.session.len },
        );
        return;
    }
    std.debug.print("unknown subcommand: {s}\n", .{args[0]});
}

fn runStateSubcommand(allocator: std.mem.Allocator, args: []const [:0]u8) !void {
    if (args.len == 0 or !std.mem.eql(u8, args[0], "check")) {
        std.debug.print("usage: atelier state check\n", .{});
        return;
    }
    const paths = try config.resolveConfigPath(allocator);
    defer allocator.free(paths.full);
    defer allocator.free(paths.dir);
    var jp = try state.JsonProvider.init(allocator, paths.dir);
    defer jp.deinit();
    try jp.ensureSeeded();
    const sp = jp.provider();

    var arena = std.heap.ArenaAllocator.init(allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const projects = try sp.listProjects(a);
    const sessions = try sp.listSessions(a, null);
    std.debug.print("ok: {d} projects, {d} sessions\n", .{ projects.len, sessions.len });
}

fn runTui(allocator: std.mem.Allocator, cfg: *const config.Config, sp: state.StateProvider) !void {
    var tty_buffer: [4096]u8 = undefined;
    var tty = try vaxis.Tty.init(&tty_buffer);
    defer tty.deinit();

    var vx = try vaxis.init(allocator, .{});
    defer vx.deinit(allocator, tty.writer());

    var loop: vaxis.Loop(Event) = .{ .tty = &tty, .vaxis = &vx };
    try loop.init();
    try loop.start();
    defer loop.stop();

    try vx.enterAltScreen(tty.writer());
    try vx.queryTerminal(tty.writer(), 1 * std.time.ns_per_s);

    const p = theme.default;
    const user_name = std.posix.getenv("USER") orelse "user";

    var route: Route = .dashboard;
    var ns = new_session.State.init(allocator);
    defer ns.deinit();
    var ss = session_screen.State.init(allocator);
    defer ss.deinit();

    // Currently-open session id (owned by `allocator`, freed when replaced).
    var current_session_id: ?[]u8 = null;
    defer if (current_session_id) |id| allocator.free(id);

    while (true) {
        const event = loop.nextEvent();
        switch (event) {
            .key_press => |key| {
                // Global bindings always win first.
                if (cfg.lookup(.global, key)) |action| switch (action) {
                    .quit => break,
                    .new_session => {
                        ns.reset();
                        route = .new_session;
                        continue;
                    },
                    else => {},
                };

                switch (route) {
                    .dashboard => {
                        if (cfg.lookup(.dashboard, key)) |action| switch (action) {
                            .open_item => {
                                // Open the first running session for now.
                                if (try firstRunningSessionId(allocator, sp)) |id| {
                                    if (current_session_id) |old| allocator.free(old);
                                    current_session_id = id;
                                    ss.reset();
                                    route = .session;
                                }
                            },
                            else => {},
                        };
                    },
                    .new_session => {
                        const r = new_session.handleKey(&ns, key) catch continue;
                        switch (r.outcome) {
                            .none => {},
                            .cancel => route = .dashboard,
                            .submit => {
                                var arena = std.heap.ArenaAllocator.init(allocator);
                                defer arena.deinit();
                                const session = new_session.buildSession(arena.allocator(), &ns) catch {
                                    route = .dashboard;
                                    continue;
                                };
                                sp.createSession(session) catch {
                                    route = .dashboard;
                                    continue;
                                };
                                if (current_session_id) |old| allocator.free(old);
                                current_session_id = allocator.dupe(u8, session.id) catch null;
                                ss.reset();
                                route = .session;
                            },
                        }
                    },
                    .session => {
                        const r = session_screen.handleKey(&ss, key, cfg) catch continue;
                        switch (r) {
                            .none => {},
                            .back => route = .dashboard,
                            .submit => {
                                if (current_session_id) |id| {
                                    const prompt = session_screen.takePrompt(&ss) catch continue;
                                    defer allocator.free(prompt);
                                    if (prompt.len > 0) {
                                        mock.runScripted(sp, id, prompt, std.time.milliTimestamp()) catch |e| {
                                            std.log.warn("mock run failed: {s}", .{@errorName(e)});
                                        };
                                    }
                                }
                            },
                        }
                    },
                }
            },
            .winsize => |ws| try vx.resize(allocator, tty.writer(), ws),
            else => {},
        }

        var frame = std.heap.ArenaAllocator.init(allocator);
        defer frame.deinit();
        const fa = frame.allocator();

        const root = vx.window();
        root.clear();

        switch (route) {
            .dashboard => {
                const data = dashboard.compute(fa, sp, capitalizeOwned(fa, user_name) catch user_name) catch continue;
                dashboard.render(fa, root, cfg, p, data) catch {};
            },
            .new_session => {
                new_session.render(root, cfg, p, &ns);
            },
            .session => {
                if (current_session_id) |id| {
                    const maybe = sp.getSession(fa, id) catch null;
                    if (maybe) |sess| {
                        const projects = sp.listProjects(fa) catch &.{};
                        session_screen.render(root, cfg, p, &ss, sess, projects);
                    } else {
                        route = .dashboard;
                    }
                } else {
                    route = .dashboard;
                }
            },
        }

        try vx.render(tty.writer());
    }
}

fn firstRunningSessionId(allocator: std.mem.Allocator, sp: state.StateProvider) !?[]u8 {
    var arena = std.heap.ArenaAllocator.init(allocator);
    defer arena.deinit();
    const sessions = try sp.listSessions(arena.allocator(), null);
    for (sessions) |s| {
        if (s.status == .running) return try allocator.dupe(u8, s.id);
    }
    if (sessions.len > 0) return try allocator.dupe(u8, sessions[0].id);
    return null;
}

fn capitalizeOwned(a: std.mem.Allocator, name: []const u8) ![]const u8 {
    if (name.len == 0) return a.dupe(u8, "");
    const buf = try a.alloc(u8, name.len);
    buf[0] = std.ascii.toUpper(name[0]);
    @memcpy(buf[1..], name[1..]);
    return buf;
}
