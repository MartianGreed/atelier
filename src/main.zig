const std = @import("std");
const vaxis = @import("vaxis");
const theme = @import("theme.zig");
const config = @import("config.zig");
const state = @import("state.zig");
const dashboard = @import("screens/dashboard.zig");
const new_session = @import("screens/new_session.zig");
const session_screen = @import("screens/session.zig");
const mock = @import("agents/mock.zig");
const claude_adapter = @import("agents/claude.zig");
const registry_mod = @import("agents/registry.zig");
const runner = @import("agents/runner.zig");

pub const std_options: std.Options = .{
    .log_level = .warn,
};

test {
    std.testing.refAllDecls(config);
    std.testing.refAllDecls(state);
    std.testing.refAllDecls(dashboard);
    std.testing.refAllDecls(registry_mod);
}

const Event = union(enum) {
    key_press: vaxis.Key,
    winsize: vaxis.Winsize,
    focus_in,
    focus_out,
};

const Route = enum { dashboard, new_session, session };

const version = "atelier 0.1.0";

fn isHelp(arg: []const u8) bool {
    return std.mem.eql(u8, arg, "--help") or
        std.mem.eql(u8, arg, "-h") or
        std.mem.eql(u8, arg, "help");
}

fn isVersion(arg: []const u8) bool {
    return std.mem.eql(u8, arg, "--version") or std.mem.eql(u8, arg, "-V");
}

fn printHelp() void {
    const text =
        \\atelier — a studio for coding agents
        \\
        \\USAGE
        \\  atelier                       Launch the TUI (dashboard).
        \\  atelier <command> [args…]     Run a non-interactive command.
        \\  atelier --help | -h           Show this help.
        \\  atelier --version | -V        Print the version.
        \\
        \\COMMANDS
        \\  config path                   Print the resolved config path
        \\                                (~/.atelier/config.yaml).
        \\  config check                  Validate the YAML config and report
        \\                                how many keybindings parsed per scope.
        \\  state check                   Ensure ~/.atelier is seeded and report
        \\                                project / session counts on disk.
        \\  agents [names…]               Probe installed coding-agent CLIs
        \\                                (default: claude, codex, opencode).
        \\
        \\FILES
        \\  ~/.atelier/config.yaml        User config (keymap, terminal, defaults).
        \\  ~/.atelier/projects.json      Seeded / user-created projects.
        \\  ~/.atelier/sessions/*.json    One file per session, log appended live.
        \\
        \\KEYS IN THE TUI
        \\  Ctrl+N         new session        Ctrl+K     command palette (todo)
        \\  Enter          open first session Esc        back to dashboard
        \\  i              toggle inspector   Ctrl+Enter send prompt / launch
        \\  j / k          scroll timeline    Tab        next form field
        \\  q | Ctrl+C     quit
        \\  All keys are rebindable in ~/.atelier/config.yaml.
        \\
    ;
    std.debug.print("{s}", .{text});
}

pub fn main() !void {
    var gpa = std.heap.GeneralPurposeAllocator(.{}){};
    defer _ = gpa.deinit();
    const allocator = gpa.allocator();

    const args = try std.process.argsAlloc(allocator);
    defer std.process.argsFree(allocator, args);

    if (args.len >= 2) {
        const cmd = args[1];
        if (isHelp(cmd)) {
            printHelp();
            return;
        }
        if (isVersion(cmd)) {
            std.debug.print("{s}\n", .{version});
            return;
        }
        if (std.mem.eql(u8, cmd, "config")) {
            return runConfigSubcommand(allocator, args[2..]);
        }
        if (std.mem.eql(u8, cmd, "state")) {
            return runStateSubcommand(allocator, args[2..]);
        }
        if (std.mem.eql(u8, cmd, "agents")) {
            return runAgentsSubcommand(allocator, args[2..]);
        }
        // Unknown subcommand: print error + usage and exit non-zero.
        std.debug.print("atelier: unknown command '{s}'\n\n", .{cmd});
        printHelp();
        std.process.exit(2);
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
    if (args.len == 0 or isHelp(args[0])) {
        std.debug.print(
            \\atelier config — inspect and validate the user config
            \\
            \\USAGE
            \\  atelier config path    Print the resolved config file path
            \\                         (~/.atelier/config.yaml).
            \\  atelier config check   Load + validate the config; report the
            \\                         number of keybindings per scope.
            \\
        , .{});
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
    if (args.len == 0 or isHelp(args[0])) {
        std.debug.print(
            \\atelier state — inspect the on-disk state
            \\
            \\USAGE
            \\  atelier state check    Create ~/.atelier if missing, seed default
            \\                         projects and sessions on first run, and
            \\                         report the counts found on disk.
            \\
        , .{});
        return;
    }
    if (!std.mem.eql(u8, args[0], "check")) {
        std.debug.print("atelier: unknown state subcommand '{s}'. Try `atelier state --help`.\n", .{args[0]});
        std.process.exit(2);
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

fn runAgentsSubcommand(allocator: std.mem.Allocator, args: []const [:0]u8) !void {
    if (args.len >= 1 and isHelp(args[0])) {
        std.debug.print(
            \\atelier agents — probe installed coding-agent CLIs via `--version`
            \\
            \\USAGE
            \\  atelier agents                 Probe the default set
            \\                                 (claude, codex, opencode).
            \\  atelier agents <name>…         Probe specific binaries by name.
            \\
        , .{});
        return;
    }
    var reg = registry_mod.Registry.init(allocator);
    defer reg.deinit();

    const defaults = [_][]const u8{ "claude", "codex", "opencode" };
    const bins: []const []const u8 = if (args.len == 0) &defaults else blk: {
        const slice = try allocator.alloc([]const u8, args.len);
        for (args, 0..) |a, i| slice[i] = a;
        break :blk slice;
    };
    defer if (args.len > 0) allocator.free(bins);

    for (bins) |bin| {
        const a = reg.probe(bin) catch registry_mod.Availability{
            .installed = false,
            .version = "",
            .checked_at_ms = 0,
        };
        const marker: []const u8 = if (a.installed) "✓" else "✗";
        if (a.installed) {
            std.debug.print("{s}  {s:<10}  {s}\n", .{ marker, bin, a.version });
        } else {
            std.debug.print("{s}  {s:<10}  not found\n", .{ marker, bin });
        }
    }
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

    // Agent backends. Mock is always available; claude is resolved at
    // submit time based on the session's `backend` field.
    var mock_adapter = mock.Adapter.init(allocator);
    var claude_a = claude_adapter.Adapter.init(allocator, "claude", &.{});

    var reg = registry_mod.Registry.init(allocator);
    defer reg.deinit();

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
                                        const backend = pickBackend(
                                            &reg,
                                            &mock_adapter,
                                            &claude_a,
                                            sp,
                                            allocator,
                                            id,
                                        );
                                        backend.runTurn(sp, id, prompt) catch |e| {
                                            std.log.warn("agent run failed: {s}", .{@errorName(e)});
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
                const display = if (cfg.defaults.user.display_name.len > 0)
                    cfg.defaults.user.display_name
                else
                    capitalizeOwned(fa, user_name) catch user_name;
                const initials = if (cfg.defaults.user.initials.len > 0)
                    cfg.defaults.user.initials
                else
                    dashboard.initialsOf(fa, display) catch "?";
                const data = dashboard.compute(fa, sp, display, initials) catch continue;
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

/// Resolve the appropriate backend for the current session. Reads the
/// session from disk (cheap — same path used by render) and picks:
/// - "claude" → real adapter, if registry says the binary is installed.
/// - "mock" or anything else → mock adapter.
fn pickBackend(
    reg: *registry_mod.Registry,
    mock_a: *mock.Adapter,
    claude_a: *claude_adapter.Adapter,
    sp: state.StateProvider,
    gpa: std.mem.Allocator,
    session_id: []const u8,
) runner.Backend {
    var arena = std.heap.ArenaAllocator.init(gpa);
    defer arena.deinit();
    const a = arena.allocator();
    const session = sp.getSession(a, session_id) catch return mock_a.backend();
    const s = session orelse return mock_a.backend();
    if (std.mem.eql(u8, s.backend, "claude")) {
        const avail = reg.probe("claude") catch {
            return mock_a.backend();
        };
        if (avail.installed) return claude_a.backend();
    }
    return mock_a.backend();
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
