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

    // Dashboard navigation: index into the running-sessions list.
    var dashboard_sel: u32 = 0;
    // Help overlay: when set, any key dismisses.
    var show_help: bool = false;
    // Transient status banner for unimplemented actions ("coming soon"). Expires
    // after `toast_ms` or on the next keypress.
    var toast_text: []const u8 = "";
    var toast_until_ms: i64 = 0;
    const toast_ms: i64 = 2000;

    var mock_adapter = mock.Adapter.init(allocator);
    var claude_a = claude_adapter.Adapter.init(allocator, "claude", &.{});

    var reg = registry_mod.Registry.init(allocator);
    defer reg.deinit();

    var current_session_id: ?[]u8 = null;
    defer if (current_session_id) |id| allocator.free(id);

    tui_loop: while (true) {
        const event = loop.nextEvent();
        switch (event) {
            .key_press => |key| key_handled: {
                // Expire any pending toast on the next keypress.
                if (toast_text.len > 0) toast_text = "";

                // Help overlay swallows the next keypress and closes.
                if (show_help) {
                    show_help = false;
                    break :key_handled;
                }

                // Global bindings are safe to handle before screen-specific
                // input. Scope-local bindings are dispatched by the active
                // screen so text fields can decide whether typing wins.
                if (!plainTextBelongsToSessionPrompt(route, &ss, key)) {
                    if (cfg.lookup(.global, key)) |action| switch (action) {
                        .quit => break :tui_loop,
                        .new_session => {
                            ns.reset();
                            route = .new_session;
                            break :key_handled;
                        },
                        .command_palette => {
                            setToast(&toast_text, &toast_until_ms, toast_ms, "Command palette — coming soon");
                            break :key_handled;
                        },
                        .open_settings => {
                            setToast(&toast_text, &toast_until_ms, toast_ms, "Settings — coming soon");
                            break :key_handled;
                        },
                        .help => {
                            show_help = true;
                            break :key_handled;
                        },
                        else => {},
                    };
                }

                if (route == .dashboard) {
                    if (cfg.lookup(.dashboard, key)) |action| {
                        var consumed = true;
                        switch (action) {
                            .new_session => {
                                ns.reset();
                                route = .new_session;
                            },
                            .command_palette => setToast(&toast_text, &toast_until_ms, toast_ms, "Command palette — coming soon"),
                            .open_settings => setToast(&toast_text, &toast_until_ms, toast_ms, "Settings — coming soon"),
                            .help => show_help = true,
                            .next_item => {
                                const n = runningSessionCount(allocator, sp);
                                if (n > 0) dashboard_sel = (dashboard_sel + 1) % n;
                            },
                            .prev_item => {
                                const n = runningSessionCount(allocator, sp);
                                if (n > 0) dashboard_sel = (dashboard_sel + n - 1) % n;
                            },
                            .open_item => {
                                if (nthRunningSessionId(allocator, sp, dashboard_sel)) |id| {
                                    if (current_session_id) |old| allocator.free(old);
                                    current_session_id = id;
                                    ss.reset();
                                    route = .session;
                                }
                            },
                            else => consumed = false,
                        }
                        if (consumed) break :key_handled;
                    }
                }

                // Fall through to the per-screen handler for anything left
                // (text input, tab cycling, submit/cancel, scroll…).
                switch (route) {
                    .dashboard => {},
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

        // Expire stale toast based on the wall clock in case no key arrived.
        if (toast_text.len > 0 and std.time.milliTimestamp() > toast_until_ms) {
            toast_text = "";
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
                // Clamp selection in case the number of running sessions
                // shrank between frames (e.g. one completed).
                const running_n = dashboard.countRunning(data.sessions);
                if (running_n == 0) dashboard_sel = 0 else if (dashboard_sel >= running_n) dashboard_sel = running_n - 1;
                dashboard.render(fa, root, cfg, p, data, dashboard_sel) catch {};
            },
            .new_session => {
                new_session.render(fa, root, cfg, p, &ns) catch {};
            },
            .session => {
                if (current_session_id) |id| {
                    const maybe = sp.getSession(fa, id) catch null;
                    if (maybe) |sess| {
                        const projects = sp.listProjects(fa) catch &.{};
                        const sessions = sp.listSessions(fa, null) catch &.{};
                        session_screen.render(fa, root, cfg, p, &ss, sess, projects, sessions) catch {};
                    } else {
                        route = .dashboard;
                    }
                } else {
                    route = .dashboard;
                }
            },
        }

        if (toast_text.len > 0) drawToast(root, p, toast_text);
        if (show_help) drawHelpOverlay(fa, root, cfg, p, scopeFor(route)) catch {};

        try vx.render(tty.writer());
    }
}

fn scopeFor(route: Route) config.Scope {
    return switch (route) {
        .dashboard => .dashboard,
        .new_session => .new_session,
        .session => .session,
    };
}

fn setToast(dest: *[]const u8, until_ms: *i64, duration_ms: i64, msg: []const u8) void {
    dest.* = msg;
    until_ms.* = std.time.milliTimestamp() + duration_ms;
}

fn plainTextBelongsToSessionPrompt(route: Route, ss: *const session_screen.State, key: vaxis.Key) bool {
    if (route != .session or ss.focus != .prompt) return false;
    if (key.text == null) return false;
    return !key.mods.ctrl and !key.mods.alt and !key.mods.super and !key.mods.meta and !key.mods.hyper;
}

fn drawToast(root: vaxis.Window, p: theme.Palette, text: []const u8) void {
    if (root.height < 2) return;
    const y: i17 = @intCast(root.height - 2);
    const bar = root.child(.{ .y_off = y, .height = 1 });
    bar.fill(.{ .style = .{ .bg = p.bg } });
    const segs = [_]vaxis.Segment{
        .{ .text = "› ", .style = .{ .fg = p.accent_purple, .bg = p.bg, .bold = true } },
        .{ .text = text, .style = .{ .fg = p.text, .bg = p.bg } },
    };
    _ = bar.print(&segs, .{ .col_offset = 2, .row_offset = 0, .wrap = .none });
}

fn drawHelpOverlay(
    a: std.mem.Allocator,
    root: vaxis.Window,
    cfg: *const config.Config,
    p: theme.Palette,
    scope: config.Scope,
) !void {
    // Dim the whole screen behind the modal.
    var y: u16 = 0;
    while (y < root.height) : (y += 1) {
        var x: u16 = 0;
        while (x < root.width) : (x += 1) {
            root.writeCell(x, y, .{
                .char = .{ .grapheme = " ", .width = 1 },
                .style = .{ .bg = p.bg },
            });
        }
    }

    const w: u16 = @min(@as(u16, 72), root.width -| 4);
    const desired_h: u16 = 22;
    const h: u16 = @min(desired_h, root.height -| 2);
    if (w < 20 or h < 6) return;
    const x: i17 = @intCast((root.width - w) / 2);
    const y0: i17 = @intCast((root.height - h) / 2);
    const modal = root.child(.{ .x_off = x, .y_off = y0, .width = w, .height = h });
    modal.fill(.{ .style = .{ .bg = p.surface } });
    drawModalBorder(modal, p);

    const title = [_]vaxis.Segment{
        .{ .text = "Keymap", .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
    };
    _ = modal.print(&title, .{ .col_offset = 2, .row_offset = 1, .wrap = .none });

    const scope_name: []const u8 = switch (scope) {
        .global => "global",
        .dashboard => "dashboard",
        .new_session => "new session",
        .session => "session",
    };
    const subtitle_text = try std.fmt.allocPrint(a, "scope: {s}", .{scope_name});
    const subtitle = [_]vaxis.Segment{
        .{ .text = subtitle_text, .style = .{ .fg = p.dim, .bg = p.surface } },
    };
    _ = modal.print(&subtitle, .{ .col_offset = 2, .row_offset = 2, .wrap = .none });

    var row: u16 = 4;
    row = try renderBindings(a, modal, row, p, "Global", cfg.global);
    if (row + 1 < modal.height) row += 1;
    if (scope != .global) {
        const header = switch (scope) {
            .dashboard => "Dashboard",
            .new_session => "New session",
            .session => "Session",
            .global => unreachable,
        };
        const bindings: []const config.Binding = switch (scope) {
            .dashboard => cfg.dashboard,
            .new_session => cfg.new_session,
            .session => cfg.session,
            .global => unreachable,
        };
        row = try renderBindings(a, modal, row, p, header, bindings);
    }

    if (modal.height >= 2) {
        const footer = [_]vaxis.Segment{
            .{ .text = "press any key to dismiss", .style = .{ .fg = p.label, .bg = p.surface } },
        };
        _ = modal.print(&footer, .{
            .col_offset = 2,
            .row_offset = modal.height -| 2,
            .wrap = .none,
        });
    }
}

fn drawModalBorder(modal: vaxis.Window, p: theme.Palette) void {
    if (modal.width < 2 or modal.height < 2) return;
    const W = modal.width;
    const H = modal.height;
    const style: vaxis.Cell.Style = .{ .fg = p.border, .bg = p.surface };
    modal.writeCell(0, 0, .{ .char = .{ .grapheme = "╭", .width = 1 }, .style = style });
    modal.writeCell(W - 1, 0, .{ .char = .{ .grapheme = "╮", .width = 1 }, .style = style });
    modal.writeCell(0, H - 1, .{ .char = .{ .grapheme = "╰", .width = 1 }, .style = style });
    modal.writeCell(W - 1, H - 1, .{ .char = .{ .grapheme = "╯", .width = 1 }, .style = style });
    var i: u16 = 1;
    while (i + 1 < W) : (i += 1) {
        modal.writeCell(i, 0, .{ .char = .{ .grapheme = "─", .width = 1 }, .style = style });
        modal.writeCell(i, H - 1, .{ .char = .{ .grapheme = "─", .width = 1 }, .style = style });
    }
    i = 1;
    while (i + 1 < H) : (i += 1) {
        modal.writeCell(0, i, .{ .char = .{ .grapheme = "│", .width = 1 }, .style = style });
        modal.writeCell(W - 1, i, .{ .char = .{ .grapheme = "│", .width = 1 }, .style = style });
    }
}

fn renderBindings(
    a: std.mem.Allocator,
    modal: vaxis.Window,
    start_row: u16,
    p: theme.Palette,
    header: []const u8,
    bindings: []const config.Binding,
) !u16 {
    var row = start_row;
    if (row >= modal.height -| 2) return row;
    const h = [_]vaxis.Segment{
        .{ .text = header, .style = .{ .fg = p.muted, .bg = p.surface, .bold = true } },
    };
    _ = modal.print(&h, .{ .col_offset = 2, .row_offset = row, .wrap = .none });
    row += 1;
    for (bindings) |b| {
        if (row >= modal.height -| 2) break;
        const line = try std.fmt.allocPrint(a, "  {s:<12}  {s}", .{ b.display, @tagName(b.action) });
        const segs = [_]vaxis.Segment{
            .{ .text = line, .style = .{ .fg = p.text, .bg = p.surface } },
        };
        _ = modal.print(&segs, .{ .col_offset = 2, .row_offset = row, .wrap = .none });
        row += 1;
    }
    return row;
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

fn runningSessionCount(gpa: std.mem.Allocator, sp: state.StateProvider) u32 {
    var arena = std.heap.ArenaAllocator.init(gpa);
    defer arena.deinit();
    const sessions = sp.listSessions(arena.allocator(), null) catch return 0;
    var n: u32 = 0;
    for (sessions) |s| if (s.status == .running) {
        n += 1;
    };
    return n;
}

/// Return the id of the nth running session (0-indexed), owned by `gpa`.
fn nthRunningSessionId(gpa: std.mem.Allocator, sp: state.StateProvider, idx: u32) ?[]u8 {
    var arena = std.heap.ArenaAllocator.init(gpa);
    defer arena.deinit();
    const sessions = sp.listSessions(arena.allocator(), null) catch return null;
    var seen: u32 = 0;
    for (sessions) |s| {
        if (s.status != .running) continue;
        if (seen == idx) return gpa.dupe(u8, s.id) catch null;
        seen += 1;
    }
    return null;
}

fn capitalizeOwned(a: std.mem.Allocator, name: []const u8) ![]const u8 {
    if (name.len == 0) return a.dupe(u8, "");
    const buf = try a.alloc(u8, name.len);
    buf[0] = std.ascii.toUpper(name[0]);
    @memcpy(buf[1..], name[1..]);
    return buf;
}

test "session prompt keeps plain text ahead of global shortcuts" {
    var ss = session_screen.State.init(std.testing.allocator);
    defer ss.deinit();

    try std.testing.expect(plainTextBelongsToSessionPrompt(.session, &ss, .{ .codepoint = 'q', .text = "q" }));
    try std.testing.expect(plainTextBelongsToSessionPrompt(.session, &ss, .{ .codepoint = '?', .text = "?" }));
    try std.testing.expect(!plainTextBelongsToSessionPrompt(.dashboard, &ss, .{ .codepoint = 'q', .text = "q" }));
    try std.testing.expect(!plainTextBelongsToSessionPrompt(.session, &ss, .{ .codepoint = 'n', .text = "n", .mods = .{ .ctrl = true } }));

    ss.focus = .timeline;
    try std.testing.expect(!plainTextBelongsToSessionPrompt(.session, &ss, .{ .codepoint = 'q', .text = "q" }));
}
