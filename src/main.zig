const std = @import("std");
const builtin = @import("builtin");
const vaxis = @import("vaxis");
const theme = @import("theme.zig");
const config = @import("config.zig");
const state = @import("state.zig");
const dashboard = @import("screens/dashboard.zig");
const new_session = @import("screens/new_session.zig");
const session_screen = @import("screens/session.zig");
const mock = @import("agents/mock.zig");
const cli_adapter = @import("agents/cli.zig");
const registry_mod = @import("agents/registry.zig");
const runner = @import("agents/runner.zig");
const project_paths = @import("project_paths.zig");

pub const std_options: std.Options = .{
    .log_level = if (builtin.is_test) .err else .warn,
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
    paste_start,
    paste_end,
    paste: []const u8,
    tick,
    start_pending_turn,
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
        \\  state check                   Inspect ~/.atelier, clean known demo
        \\                                data, and report project / session counts.
        \\  agents [names…]               Probe installed coding-agent CLIs
        \\                                (default: claude, codex, opencode, pi).
        \\
        \\FILES
        \\  ~/.atelier/config.yaml        User config (keymap, terminal, defaults).
        \\  ~/.atelier/projects.json      Optional legacy metadata (ignored for UI).
        \\  ~/.atelier/sessions/*.json    One file per session, log appended live.
        \\
        \\KEYS IN THE TUI
        \\  Ctrl+N         new session        Ctrl+K     command palette (todo)
        \\  Enter          open first session Esc        back to dashboard
        \\  i              toggle inspector   Shift+Tab  build/plan mode
        \\  /plan <task>   app-level plan     /clear     clear current session
        \\  Ctrl+Enter     send prompt / launch
        \\  j / k          scroll timeline    Tab        next form field
        \\  q | Ctrl+C     quit
        \\  All keys are rebindable in ~/.atelier/config.yaml.
        \\
    ;
    std.debug.print("{s}", .{text});
}

pub fn main(init: std.process.Init) !void {
    const allocator = init.gpa;
    const args = try init.minimal.args.toSlice(init.arena.allocator());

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
    try jp.cleanupSeedData();
    const provider = jp.provider();

    try runTui(init.io, allocator, init.environ_map, &cfg, provider);
}

fn runConfigSubcommand(allocator: std.mem.Allocator, args: []const [:0]const u8) !void {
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

fn runStateSubcommand(allocator: std.mem.Allocator, args: []const [:0]const u8) !void {
    if (args.len == 0 or isHelp(args[0])) {
        std.debug.print(
            \\atelier state — inspect the on-disk state
            \\
            \\USAGE
            \\  atelier state check    Inspect ~/.atelier, remove known demo
            \\                         seed data if present, and report the
            \\                         counts found on disk.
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
    try jp.cleanupSeedData();
    const sp = jp.provider();

    var arena = std.heap.ArenaAllocator.init(allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const projects = try sp.listProjects(a);
    const sessions = try sp.listSessions(a, null);
    std.debug.print("ok: {d} projects, {d} sessions\n", .{ projects.len, sessions.len });
}

fn runAgentsSubcommand(allocator: std.mem.Allocator, args: []const [:0]const u8) !void {
    if (args.len >= 1 and isHelp(args[0])) {
        std.debug.print(
            \\atelier agents — probe installed coding-agent CLIs via `--version`
            \\
            \\USAGE
            \\  atelier agents                 Probe the default set
            \\                                 (claude, codex, opencode, pi).
            \\  atelier agents <name>…         Probe specific binaries by name.
            \\
        , .{});
        return;
    }
    var reg = registry_mod.Registry.init(allocator);
    defer reg.deinit();

    const defaults = [_][]const u8{ "claude", "codex", "opencode", "pi" };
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

fn runTui(io: std.Io, allocator: std.mem.Allocator, env_map: *std.process.Environ.Map, cfg: *const config.Config, sp: state.StateProvider) !void {
    var tty_buffer: [4096]u8 = undefined;
    var tty = try vaxis.Tty.init(io, &tty_buffer);
    defer tty.deinit();

    var vx = try vaxis.init(io, allocator, env_map, .{
        .kitty_keyboard_flags = .{
            .disambiguate = true,
            .report_alternate_keys = true,
            .report_all_as_ctl_seqs = true,
            .report_text = true,
        },
    });
    defer vx.deinit(allocator, tty.writer());

    var loop = vaxis.Loop(Event).init(io, &tty, &vx);
    try loop.installResizeHandler();
    try loop.start();
    defer loop.stop();

    try vx.enterAltScreen(tty.writer());
    try vx.queryTerminal(tty.writer(), .fromSeconds(2));
    const kitty_keyboard_missing = !vx.caps.kitty_keyboard;
    try vx.setBracketedPaste(tty.writer(), true);

    const p = theme.default;
    const user_name = if (std.c.getenv("USER")) |u| std.mem.span(u) else "user";

    var route: Route = .dashboard;
    var ns = new_session.State.init(allocator);
    ns.applyDefaults(cfg);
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
    if (kitty_keyboard_missing) {
        setToast(&toast_text, &toast_until_ms, toast_ms * 2, "warning: kitty keyboard not negotiated");
    }
    var mock_adapter = mock.Adapter.init(allocator);
    var claude_a = cli_adapter.Adapter.init(allocator, .claude, cfg.agents.claude.bin, cfg.agents.claude.args);
    var codex_a = cli_adapter.Adapter.init(allocator, .codex, cfg.agents.codex.bin, cfg.agents.codex.args);
    var opencode_a = cli_adapter.Adapter.init(allocator, .opencode, cfg.agents.opencode.bin, cfg.agents.opencode.args);
    var pi_a = cli_adapter.Adapter.init(allocator, .pi, cfg.agents.pi.bin, cfg.agents.pi.args);

    var current_session_id: ?[]u8 = null;
    defer if (current_session_id) |id| allocator.free(id);
    var pending_turn: ?PendingTurn = null;
    defer clearPendingTurn(allocator, &pending_turn);
    var pending_cancel_esc_ms: ?i64 = null;
    var tick_phase: u32 = 0;
    var bracketed_paste_active = false;
    var bracketed_paste: std.ArrayList(u8) = .empty;
    defer bracketed_paste.deinit(allocator);

    var tick_stop: std.atomic.Value(bool) = .init(false);
    var tick_ctx = TickThreadCtx{
        .loop = &loop,
        .stop = &tick_stop,
        .interval_ns = 150 * std.time.ns_per_ms,
    };
    const tick_thread = try std.Thread.spawn(.{}, tickThreadMain, .{&tick_ctx});
    defer {
        tick_stop.store(true, .release);
        tick_thread.join();
    }

    tui_loop: while (true) {
        const event = try loop.nextEvent();
        switch (event) {
            .key_press => |key| key_handled: {
                if (bracketed_paste_active) {
                    appendBracketedPasteKey(&bracketed_paste, allocator, key) catch {};
                    break :key_handled;
                }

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
                if (!screenOwnsKeyBeforeGlobal(route, &ns, &ss, key)) {
                    if (cfg.lookup(.global, key)) |action| switch (action) {
                        .quit => break :tui_loop,
                        .new_session => {
                            ns.resetWithDefaults(cfg);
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
                                ns.resetWithDefaults(cfg);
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
                                const submission = new_session.buildSubmission(arena.allocator(), &ns) catch {
                                    route = .dashboard;
                                    continue;
                                };
                                const launch = prepareNewSessionLaunch(
                                    allocator,
                                    sp,
                                    submission,
                                ) catch {
                                    route = .dashboard;
                                    continue;
                                };
                                if (current_session_id) |old| allocator.free(old);
                                current_session_id = launch.launched_id;
                                clearPendingTurn(allocator, &pending_turn);
                                pending_turn = launch.pending_turn;
                                if (pending_turn != null) loop.postEvent(.start_pending_turn) catch {};
                                ss.reset();
                                route = .session;
                            },
                        }
                    },
                    .session => {
                        if (key.matches(vaxis.Key.escape, .{})) {
                            const cancel_action = escCancelAction(
                                &pending_cancel_esc_ms,
                                milliTimestamp(),
                                cfg.agents.cancel_double_press_ms,
                                currentSessionBusy(allocator, sp, current_session_id, pending_turn),
                                ss.mode == .insert,
                            );
                            switch (cancel_action) {
                                .none => {},
                                .arm => setToast(&toast_text, &toast_until_ms, toast_ms, "Press Esc again to cancel request"),
                                .cancel => {
                                    const canceled = cancelActiveTurn(
                                        sp,
                                        current_session_id,
                                        allocator,
                                        &pending_turn,
                                        &claude_a,
                                        &codex_a,
                                        &opencode_a,
                                        &pi_a,
                                    );
                                    if (canceled) {
                                        setToast(&toast_text, &toast_until_ms, toast_ms, "Agent request canceled");
                                    } else {
                                        setToast(&toast_text, &toast_until_ms, toast_ms, "No active request to cancel");
                                    }
                                    break :key_handled;
                                },
                            }
                        } else {
                            pending_cancel_esc_ms = null;
                        }

                        var key_arena = std.heap.ArenaAllocator.init(allocator);
                        defer key_arena.deinit();
                        const key_session: ?state.Session = if (current_session_id) |id|
                            sp.getSession(key_arena.allocator(), id) catch null
                        else
                            null;
                        const r = session_screen.handleKeyWithSession(&ss, key, cfg, key_session) catch continue;
                        switch (r) {
                            .none => {},
                            .back => route = .dashboard,
                            .sidebar_activate => {
                                if (current_session_id) |current_id| {
                                    var arena = std.heap.ArenaAllocator.init(allocator);
                                    defer arena.deinit();
                                    const a = arena.allocator();
                                    const maybe = sp.getSession(a, current_id) catch null;
                                    if (maybe) |sess| {
                                        const projects = sp.listProjects(a) catch &.{};
                                        const sessions = sp.listSessions(a, null) catch &.{};
                                        if (session_screen.activateSidebarSelection(a, &ss, projects, sessions, sess) catch null) |next_id| {
                                            if (!std.mem.eql(u8, next_id, current_id)) {
                                                if (current_session_id) |old| allocator.free(old);
                                                current_session_id = allocator.dupe(u8, next_id) catch null;
                                                ss.resetForSessionSwitch();
                                            }
                                        }
                                    }
                                }
                            },
                            .create_sub_session => {
                                if (current_session_id) |current_id| {
                                    var arena = std.heap.ArenaAllocator.init(allocator);
                                    defer arena.deinit();
                                    const a = arena.allocator();
                                    const maybe = sp.getSession(a, current_id) catch null;
                                    if (maybe) |sess| {
                                        const projects = sp.listProjects(a) catch &.{};
                                        const sessions = sp.listSessions(a, null) catch &.{};
                                        if (session_screen.selectedSidebarSessionId(a, &ss, projects, sessions, sess) catch null) |selected_id| {
                                            if (sp.getSession(a, selected_id) catch null) |selected| {
                                                ns.reset();
                                                ns.prefillFromSession(selected) catch continue;
                                                route = .new_session;
                                            }
                                        }
                                    }
                                }
                            },
                            .overlay_attach_selected => {
                                if (current_session_id) |current_id| {
                                    var arena = std.heap.ArenaAllocator.init(allocator);
                                    defer arena.deinit();
                                    const a = arena.allocator();
                                    const maybe = sp.getSession(a, current_id) catch null;
                                    if (maybe) |sess| {
                                        const projects = sp.listProjects(a) catch &.{};
                                        const sessions = sp.listSessions(a, null) catch &.{};
                                        const attached = session_screen.attachSelectedOverlay(a, &ss, sess, projects, sessions) catch false;
                                        if (attached) {
                                            setToast(&toast_text, &toast_until_ms, toast_ms, "Context attached");
                                        } else {
                                            setToast(&toast_text, &toast_until_ms, toast_ms, "No matching context");
                                        }
                                    }
                                }
                            },
                            .delete_session_requested => {
                                if (current_session_id) |current_id| {
                                    var arena = std.heap.ArenaAllocator.init(allocator);
                                    defer arena.deinit();
                                    const a = arena.allocator();
                                    const maybe = sp.getSession(a, current_id) catch null;
                                    if (maybe) |sess| {
                                        const projects = sp.listProjects(a) catch &.{};
                                        const sessions = sp.listSessions(a, null) catch &.{};
                                        if (session_screen.selectedSidebarSessionId(a, &ss, projects, sessions, sess) catch null) |selected_id| {
                                            const selected = sp.getSession(a, selected_id) catch null;
                                            if (try session_screen.requestDelete(&ss, selected_id)) {
                                                sp.deleteSession(selected_id) catch |e| {
                                                    std.log.warn("session delete failed: {s}", .{@errorName(e)});
                                                    continue;
                                                };
                                                ss.clearPendingDelete();
                                                setToast(&toast_text, &toast_until_ms, toast_ms, "Session deleted");
                                                if (std.mem.eql(u8, selected_id, current_id)) {
                                                    const remaining = sp.listSessions(a, null) catch &.{};
                                                    const replacement = nextSessionAfterDelete(remaining, selected, selected_id);
                                                    if (replacement) |next_id| {
                                                        if (current_session_id) |old| allocator.free(old);
                                                        current_session_id = allocator.dupe(u8, next_id) catch null;
                                                        ss.resetForSessionSwitch();
                                                    } else {
                                                        if (current_session_id) |old| allocator.free(old);
                                                        current_session_id = null;
                                                        ss.reset();
                                                        route = .dashboard;
                                                    }
                                                }
                                            } else {
                                                setToast(&toast_text, &toast_until_ms, toast_ms, "Press d again or Enter to delete selected session");
                                            }
                                        }
                                    }
                                }
                            },
                            .clear_session_requested => {
                                if (current_session_id) |current_id| {
                                    var arena = std.heap.ArenaAllocator.init(allocator);
                                    defer arena.deinit();
                                    const a = arena.allocator();
                                    const maybe = sp.getSession(a, current_id) catch null;
                                    if (maybe) |sess| {
                                        const projects = sp.listProjects(a) catch &.{};
                                        const sessions = sp.listSessions(a, null) catch &.{};
                                        if (session_screen.selectedSidebarSessionId(a, &ss, projects, sessions, sess) catch null) |selected_id| {
                                            const selected = sp.getSession(a, selected_id) catch null;
                                            if (selected) |selected_s| {
                                                const busy_pending = if (pending_turn) |turn| std.mem.eql(u8, turn.session_id, selected_id) else false;
                                                if (busy_pending or session_screen.sessionBusy(selected_s.log)) {
                                                    ss.clearPendingClear();
                                                    setToast(&toast_text, &toast_until_ms, toast_ms, "Cannot clear while a request is running");
                                                    continue;
                                                }
                                            }
                                            if (try session_screen.requestClear(&ss, selected_id)) {
                                                clearSessionLog(allocator, sp, selected_id) catch |e| {
                                                    std.log.warn("session clear failed: {s}", .{@errorName(e)});
                                                    continue;
                                                };
                                                setToast(&toast_text, &toast_until_ms, toast_ms, "Session cleared");
                                                if (std.mem.eql(u8, selected_id, current_id)) {
                                                    ss.resetForSessionSwitch();
                                                } else {
                                                    ss.clearPendingClear();
                                                }
                                            } else {
                                                setToast(&toast_text, &toast_until_ms, toast_ms, "Press c again or Enter to clear selected session");
                                            }
                                        }
                                    }
                                }
                            },
                            .submit => {
                                if (current_session_id) |id| {
                                    var arena = std.heap.ArenaAllocator.init(allocator);
                                    defer arena.deinit();
                                    const a = arena.allocator();
                                    const maybe = sp.getSession(a, id) catch null;
                                    const sess = maybe orelse continue;
                                    const projects = sp.listProjects(a) catch &.{};
                                    var submission = session_screen.takeSubmission(allocator, &ss, sp, sess, projects) catch continue;
                                    defer submission.deinit(allocator);
                                    switch (handleClearCommandSubmission(allocator, sp, &ss, id, submission.display_prompt, pending_turn) catch |e| {
                                        std.log.warn("session clear failed: {s}", .{@errorName(e)});
                                        continue;
                                    }) {
                                        .not_clear => {},
                                        .busy => {
                                            setToast(&toast_text, &toast_until_ms, toast_ms, "Cannot clear while a request is running");
                                            continue;
                                        },
                                        .cleared => {
                                            setToast(&toast_text, &toast_until_ms, toast_ms, "Session cleared");
                                            continue;
                                        },
                                    }
                                    if (std.mem.trim(u8, submission.display_prompt, " \t\r\n").len > 0 or submission.attachments.len > 0) {
                                        const backend = pickBackendForName(
                                            sess.backend,
                                            &mock_adapter,
                                            &claude_a,
                                            &codex_a,
                                            &opencode_a,
                                            &pi_a,
                                        );
                                        spawnTurnDispatch(
                                            allocator,
                                            backend,
                                            sp,
                                            id,
                                            submission.display_prompt,
                                            submission.attachments,
                                            submission.backend_prompt,
                                        ) catch |e| {
                                            std.log.warn("agent run failed: {s}", .{@errorName(e)});
                                        };
                                    }
                                }
                            },
                        }
                    },
                }
            },
            .paste_start => {
                bracketed_paste_active = true;
                bracketed_paste.clearRetainingCapacity();
            },
            .paste_end => {
                bracketed_paste_active = false;
                if (bracketed_paste.items.len > 0) {
                    handlePastePayload(
                        allocator,
                        &route,
                        &ns,
                        &ss,
                        sp,
                        current_session_id,
                        bracketed_paste.items,
                        &toast_text,
                        &toast_until_ms,
                        toast_ms,
                    );
                    bracketed_paste.clearRetainingCapacity();
                }
            },
            .paste => |text| {
                defer allocator.free(text);
                handlePastePayload(
                    allocator,
                    &route,
                    &ns,
                    &ss,
                    sp,
                    current_session_id,
                    text,
                    &toast_text,
                    &toast_until_ms,
                    toast_ms,
                );
            },
            .tick => tick_phase +%= 1,
            .start_pending_turn => {
                if (pending_turn) |turn| {
                    defer clearOwnedPendingTurn(allocator, turn);
                    pending_turn = null;
                    startPendingTurn(
                        allocator,
                        sp,
                        &mock_adapter,
                        &claude_a,
                        &codex_a,
                        &opencode_a,
                        &pi_a,
                        turn,
                    ) catch |e| {
                        std.log.warn("agent run failed: {s}", .{@errorName(e)});
                    };
                }
            },
            .winsize => |ws| try vx.resize(allocator, tty.writer(), ws),
            else => {},
        }

        // Expire stale toast based on the wall clock in case no key arrived.
        if (toast_text.len > 0 and milliTimestamp() > toast_until_ms) {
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
                        const busy = if (pending_turn) |turn|
                            std.mem.eql(u8, turn.session_id, sess.id) or session_screen.sessionBusy(sess.log)
                        else
                            session_screen.sessionBusy(sess.log);
                        session_screen.render(fa, root, cfg, p, &ss, sess, projects, sessions, busy, tick_phase) catch {};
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

fn appendBracketedPasteKey(buf: *std.ArrayList(u8), allocator: std.mem.Allocator, key: vaxis.Key) !void {
    if (key.text) |text| {
        try buf.appendSlice(allocator, text);
        return;
    }
    if (key.matches(vaxis.Key.enter, .{})) {
        try buf.append(allocator, '\n');
        return;
    }
    if (key.matches(vaxis.Key.tab, .{})) {
        try buf.append(allocator, '\t');
    }
}

fn handlePastePayload(
    allocator: std.mem.Allocator,
    route: *Route,
    ns: *new_session.State,
    ss: *session_screen.State,
    sp: state.StateProvider,
    current_session_id: ?[]const u8,
    text: []const u8,
    toast_text: *[]const u8,
    toast_until_ms: *i64,
    toast_ms: i64,
) void {
    switch (route.*) {
        .new_session => {
            new_session.handlePaste(ns, text) catch {};
        },
        .session => {
            const id = current_session_id orelse return;
            var arena = std.heap.ArenaAllocator.init(allocator);
            defer arena.deinit();
            const a = arena.allocator();
            const sess = sp.getSession(a, id) catch null orelse return;
            const projects = sp.listProjects(a) catch &.{};
            const result = session_screen.handlePaste(a, ss, text, sess, projects) catch return;
            if (result.attached_images > 0) {
                const msg = if (result.attached_images == 1) "Attached image" else "Attached images";
                setToast(toast_text, toast_until_ms, toast_ms, msg);
            }
        },
        .dashboard => {},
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
    until_ms.* = milliTimestamp() + duration_ms;
}

fn milliTimestamp() i64 {
    var ts: std.c.timespec = undefined;
    if (std.c.clock_gettime(.REALTIME, &ts) != 0) return 0;
    return @as(i64, @intCast(ts.sec)) * 1000 + @divTrunc(@as(i64, @intCast(ts.nsec)), 1_000_000);
}

const EscCancelAction = enum { none, arm, cancel };

fn escCancelAction(last_ms: *?i64, now_ms: i64, window_ms: u32, busy: bool, insert_mode: bool) EscCancelAction {
    if (!busy) {
        last_ms.* = null;
        return .none;
    }

    if (last_ms.*) |last| {
        const elapsed = now_ms - last;
        if (elapsed >= 0 and elapsed <= @as(i64, @intCast(window_ms))) {
            last_ms.* = null;
            return .cancel;
        }
        last_ms.* = null;
    }

    if (insert_mode) {
        last_ms.* = now_ms;
        return .arm;
    }
    return .none;
}

fn confirmCancelEsc(last_ms: *?i64, now_ms: i64, window_ms: u32) bool {
    return escCancelAction(last_ms, now_ms, window_ms, true, true) == .cancel;
}

fn fsDeleteTree(path: []const u8) void {
    var threaded = std.Io.Threaded.init(std.heap.page_allocator, .{});
    defer threaded.deinit();
    std.Io.Dir.cwd().deleteTree(threaded.io(), path) catch {};
}

fn screenOwnsKeyBeforeGlobal(route: Route, ns: *const new_session.State, ss: *const session_screen.State, key: vaxis.Key) bool {
    return switch (route) {
        .dashboard => false,
        .new_session => new_session.ownsKeyBeforeGlobal(ns, key),
        .session => session_screen.ownsKeyBeforeGlobal(ss, key),
    };
}

fn nextSessionAfterDelete(sessions: []const state.Session, deleted: ?state.Session, deleted_id: []const u8) ?[]const u8 {
    if (deleted) |d| {
        for (sessions) |s| {
            if (std.mem.eql(u8, s.id, deleted_id)) continue;
            if (std.mem.eql(u8, s.project_id, d.project_id)) return s.id;
        }
    }
    for (sessions) |s| {
        if (!std.mem.eql(u8, s.id, deleted_id)) return s.id;
    }
    return null;
}

fn clearSessionLog(gpa: std.mem.Allocator, sp: state.StateProvider, session_id: []const u8) !void {
    var arena = std.heap.ArenaAllocator.init(gpa);
    defer arena.deinit();
    const a = arena.allocator();
    var session = (try sp.getSession(a, session_id)) orelse return error.SessionNotFound;
    session.log = &.{};
    session.tokens = 0;
    session.status_text = "";
    session.progress = 0;
    session.updated_at_ms = milliTimestamp();
    try sp.createSession(session);
}

const ClearCommandResult = enum { not_clear, busy, cleared };

fn handleClearCommandSubmission(
    gpa: std.mem.Allocator,
    sp: state.StateProvider,
    ss: *session_screen.State,
    session_id: []const u8,
    display_prompt: []const u8,
    pending_turn: ?PendingTurn,
) !ClearCommandResult {
    if (!runner.clearCommand(display_prompt)) return .not_clear;
    if (currentSessionBusy(gpa, sp, session_id, pending_turn)) return .busy;
    try clearSessionLog(gpa, sp, session_id);
    ss.resetForSessionSwitch();
    return .cleared;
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

/// Resolve the appropriate backend for the current session. The session's
/// `backend` field is set by the new-session model/agent picker. Unknown
/// backend names fall back to the scripted mock adapter.
fn pickBackendForName(
    backend_name: []const u8,
    mock_a: *mock.Adapter,
    claude_a: *cli_adapter.Adapter,
    codex_a: *cli_adapter.Adapter,
    opencode_a: *cli_adapter.Adapter,
    pi_a: *cli_adapter.Adapter,
) runner.Backend {
    if (std.mem.eql(u8, backend_name, "claude")) return claude_a.backend();
    if (std.mem.eql(u8, backend_name, "codex")) return codex_a.backend();
    if (std.mem.eql(u8, backend_name, "opencode")) return opencode_a.backend();
    if (std.mem.eql(u8, backend_name, "pi")) return pi_a.backend();
    return mock_a.backend();
}

const PendingTurn = struct {
    session_id: []u8,
    backend_name: []u8,
    prompt: []u8,
};

const DispatchTurn = struct {
    gpa: std.mem.Allocator,
    backend: runner.Backend,
    sp: state.StateProvider,
    session_id: []u8,
    display_prompt: []u8,
    backend_prompt: []u8,
    attachments: []state.LogAttachment,

    fn deinit(self: *DispatchTurn) void {
        self.gpa.free(self.session_id);
        self.gpa.free(self.display_prompt);
        self.gpa.free(self.backend_prompt);
        for (self.attachments) |*attachment| attachment.deinit(self.gpa);
        self.gpa.free(self.attachments);
        self.gpa.destroy(self);
    }
};

const PreparedSessionLaunch = struct {
    launched_id: []u8,
    pending_turn: ?PendingTurn,
};

const TickThreadCtx = struct {
    loop: *vaxis.Loop(Event),
    stop: *std.atomic.Value(bool),
    interval_ns: u64,
};

fn tickThreadMain(ctx: *TickThreadCtx) void {
    while (!ctx.stop.load(.acquire)) {
        sleepNs(ctx.interval_ns);
        if (ctx.stop.load(.acquire)) break;
        _ = ctx.loop.tryPostEvent(.tick) catch false;
    }
}

fn sleepNs(ns: u64) void {
    var ts: std.c.timespec = .{
        .sec = @intCast(ns / std.time.ns_per_s),
        .nsec = @intCast(ns % std.time.ns_per_s),
    };
    while (std.c.nanosleep(&ts, &ts) != 0) {}
}

fn clearOwnedPendingTurn(a: std.mem.Allocator, turn: PendingTurn) void {
    a.free(turn.session_id);
    a.free(turn.backend_name);
    a.free(turn.prompt);
}

fn clearPendingTurn(a: std.mem.Allocator, pending: *?PendingTurn) void {
    if (pending.*) |turn| {
        clearOwnedPendingTurn(a, turn);
        pending.* = null;
    }
}

fn prepareNewSessionLaunch(
    gpa: std.mem.Allocator,
    sp: state.StateProvider,
    submission: new_session.BuildSubmission,
) !PreparedSessionLaunch {
    try sp.createSession(submission.session);
    return .{
        .launched_id = try gpa.dupe(u8, submission.session.id),
        .pending_turn = if (submission.initial_task.len > 0) .{
            .session_id = try gpa.dupe(u8, submission.session.id),
            .backend_name = try gpa.dupe(u8, submission.session.backend),
            .prompt = try gpa.dupe(u8, submission.initial_task),
        } else null,
    };
}

fn dupeLogAttachments(a: std.mem.Allocator, attachments: []const state.LogAttachment) ![]state.LogAttachment {
    const out = try a.alloc(state.LogAttachment, attachments.len);
    var written: usize = 0;
    errdefer {
        for (out[0..written]) |*attachment| attachment.deinit(a);
        a.free(out);
    }

    for (attachments, 0..) |attachment, idx| {
        out[idx] = .{
            .kind = attachment.kind,
            .label = try a.dupe(u8, attachment.label),
        };
        written = idx + 1;
    }
    return out;
}

fn spawnTurnDispatch(
    gpa: std.mem.Allocator,
    backend: runner.Backend,
    sp: state.StateProvider,
    session_id: []const u8,
    display_prompt: []const u8,
    attachments: []const state.LogAttachment,
    backend_prompt: []const u8,
) !void {
    var ctx = try gpa.create(DispatchTurn);
    errdefer gpa.destroy(ctx);
    ctx.* = .{
        .gpa = gpa,
        .backend = backend,
        .sp = sp,
        .session_id = try gpa.dupe(u8, session_id),
        .display_prompt = try gpa.dupe(u8, display_prompt),
        .backend_prompt = try gpa.dupe(u8, backend_prompt),
        .attachments = try dupeLogAttachments(gpa, attachments),
    };
    errdefer ctx.deinit();

    const thread = try std.Thread.spawn(.{}, dispatchTurnMain, .{ctx});
    thread.detach();
}

fn dispatchTurnMain(ctx: *DispatchTurn) void {
    defer ctx.deinit();

    runner.appendUserTurn(ctx.sp, ctx.session_id, ctx.display_prompt, ctx.attachments) catch |err| {
        std.log.warn("user log append failed: {s}", .{@errorName(err)});
    };

    const cwd = resolveSessionWorkingDir(ctx.gpa, ctx.sp, ctx.session_id) catch |err| {
        std.log.warn("session cwd resolution failed: {s}", .{@errorName(err)});
        runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "(failed to resolve project directory)", @errorName(err));
        return;
    };
    defer ctx.gpa.free(cwd);

    ctx.backend.runTurn(ctx.sp, ctx.session_id, ctx.backend_prompt, cwd) catch |err| {
        std.log.warn("agent run failed: {s}", .{@errorName(err)});
        runner.appendAgentLine(ctx.sp, ctx.session_id, .agent, "(failed to start backend)", @errorName(err));
    };
}

fn resolveSessionWorkingDir(gpa: std.mem.Allocator, sp: state.StateProvider, session_id: []const u8) ![]u8 {
    var arena = std.heap.ArenaAllocator.init(gpa);
    defer arena.deinit();
    const session = (try sp.getSession(arena.allocator(), session_id)) orelse return error.SessionNotFound;

    var threaded = std.Io.Threaded.init(gpa, .{});
    defer threaded.deinit();
    return try project_paths.resolveProjectWorkingDir(gpa, threaded.io(), session.project_id);
}

fn currentSessionBusy(
    gpa: std.mem.Allocator,
    sp: state.StateProvider,
    current_session_id: ?[]const u8,
    pending_turn: ?PendingTurn,
) bool {
    const id = current_session_id orelse return false;
    if (pending_turn) |turn| {
        if (std.mem.eql(u8, turn.session_id, id)) return true;
    }

    var arena = std.heap.ArenaAllocator.init(gpa);
    defer arena.deinit();
    const sess = sp.getSession(arena.allocator(), id) catch null orelse return false;
    return session_screen.sessionBusy(sess.log);
}

fn cancelActiveTurn(
    sp: state.StateProvider,
    current_session_id: ?[]const u8,
    gpa: std.mem.Allocator,
    pending_turn: *?PendingTurn,
    claude_a: *cli_adapter.Adapter,
    codex_a: *cli_adapter.Adapter,
    opencode_a: *cli_adapter.Adapter,
    pi_a: *cli_adapter.Adapter,
) bool {
    const id = current_session_id orelse return false;
    if (pending_turn.*) |turn| {
        if (std.mem.eql(u8, turn.session_id, id)) {
            clearPendingTurn(gpa, pending_turn);
            runner.appendAgentLine(sp, id, .complete, "Turn canceled.", "canceled");
            return true;
        }
    }

    var canceled = false;
    canceled = claude_a.cancelSession(id) or canceled;
    canceled = codex_a.cancelSession(id) or canceled;
    canceled = opencode_a.cancelSession(id) or canceled;
    canceled = pi_a.cancelSession(id) or canceled;
    return canceled;
}

fn startPendingTurn(
    gpa: std.mem.Allocator,
    sp: state.StateProvider,
    mock_a: *mock.Adapter,
    claude_a: *cli_adapter.Adapter,
    codex_a: *cli_adapter.Adapter,
    opencode_a: *cli_adapter.Adapter,
    pi_a: *cli_adapter.Adapter,
    turn: PendingTurn,
) !void {
    const backend = pickBackendForName(turn.backend_name, mock_a, claude_a, codex_a, opencode_a, pi_a);
    if (runner.clearCommand(turn.prompt)) {
        if (!currentSessionBusy(gpa, sp, turn.session_id, null)) try clearSessionLog(gpa, sp, turn.session_id);
        return;
    }
    const plan_body = runner.planCommandBody(turn.prompt);
    const display_prompt = plan_body orelse turn.prompt;
    if (std.mem.trim(u8, display_prompt, " \t\r\n").len == 0) return;

    if (plan_body != null) {
        const backend_prompt = try runner.composePlanningPrompt(gpa, display_prompt);
        defer gpa.free(backend_prompt);
        try spawnTurnDispatch(gpa, backend, sp, turn.session_id, display_prompt, &.{}, backend_prompt);
    } else {
        try spawnTurnDispatch(gpa, backend, sp, turn.session_id, display_prompt, &.{}, display_prompt);
    }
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

test "cancel confirmation requires two escapes within window" {
    var last: ?i64 = null;
    try std.testing.expect(!confirmCancelEsc(&last, 1_000, 200));
    try std.testing.expectEqual(@as(?i64, 1_000), last);
    try std.testing.expect(confirmCancelEsc(&last, 1_150, 200));
    try std.testing.expect(last == null);

    try std.testing.expect(!confirmCancelEsc(&last, 2_000, 200));
    try std.testing.expect(!confirmCancelEsc(&last, 2_250, 200));
    try std.testing.expectEqual(@as(?i64, 2_250), last);
}

test "busy insert escape arms cancellation but still reaches normal mode handler" {
    var last: ?i64 = null;
    try std.testing.expectEqual(EscCancelAction.arm, escCancelAction(&last, 1_000, 200, true, true));
    try std.testing.expectEqual(@as(?i64, 1_000), last);
    try std.testing.expectEqual(EscCancelAction.cancel, escCancelAction(&last, 1_150, 200, true, false));
    try std.testing.expect(last == null);

    try std.testing.expectEqual(EscCancelAction.arm, escCancelAction(&last, 2_000, 200, true, true));
    try std.testing.expectEqual(EscCancelAction.none, escCancelAction(&last, 2_250, 200, true, false));
    try std.testing.expect(last == null);
}

test "session insert mode keeps prompt keys ahead of global shortcuts" {
    var ns = new_session.State.init(std.testing.allocator);
    defer ns.deinit();
    var ss = session_screen.State.init(std.testing.allocator);
    defer ss.deinit();

    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'q', .text = "q" }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = '?', .text = "?" }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = vaxis.Key.escape }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'c', .mods = .{ .ctrl = true } }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'j', .mods = .{ .ctrl = true, .shift = true } }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'J', .mods = .{ .ctrl = true, .shift = true } }));
    try std.testing.expect(!screenOwnsKeyBeforeGlobal(.dashboard, &ns, &ss, .{ .codepoint = 'q', .text = "q" }));
    try std.testing.expect(!screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'n', .text = "n", .mods = .{ .ctrl = true } }));

    ss.mode = .normal;
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = '/', .text = "/" }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'j', .text = "j" }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'a', .text = "a" }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'd', .text = "d" }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'c', .text = "c" }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = vaxis.Key.enter }));
    try std.testing.expect(!screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'q', .text = "q" }));
    try std.testing.expect(!screenOwnsKeyBeforeGlobal(.session, &ns, &ss, .{ .codepoint = 'c', .mods = .{ .ctrl = true } }));
}

test "new session text fields keep typing keys ahead of global shortcuts" {
    var ns = new_session.State.init(std.testing.allocator);
    defer ns.deinit();
    var ss = session_screen.State.init(std.testing.allocator);
    defer ss.deinit();

    try std.testing.expect(screenOwnsKeyBeforeGlobal(.new_session, &ns, &ss, .{ .codepoint = 'q', .text = "q" }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.new_session, &ns, &ss, .{ .codepoint = '?', .text = "?" }));
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.new_session, &ns, &ss, .{ .codepoint = vaxis.Key.tab }));
    try std.testing.expect(!screenOwnsKeyBeforeGlobal(.new_session, &ns, &ss, .{ .codepoint = 'n', .mods = .{ .ctrl = true } }));

    ns.focused = .model;
    try std.testing.expect(screenOwnsKeyBeforeGlobal(.new_session, &ns, &ss, .{ .codepoint = vaxis.Key.right }));
    try std.testing.expect(!screenOwnsKeyBeforeGlobal(.new_session, &ns, &ss, .{ .codepoint = 'q', .text = "q" }));
}

test "prepareNewSessionLaunch defers initial task dispatch" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-launch-new-session" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try state.JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();

    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const submission: new_session.BuildSubmission = .{
        .session = .{
            .id = "s-new-1",
            .project_id = "dojo",
            .title = "dojo — new session",
            .model = "opus-4.6",
            .backend = "mock",
            .branch = "main",
            .status = .running,
            .status_text = "starting up…",
            .progress = 0,
            .started_at_ms = 1,
            .updated_at_ms = 1,
            .tokens = 0,
            .log = &.{},
        },
        .initial_task = "explain the project layout",
    };

    const launch = try prepareNewSessionLaunch(a, sp, submission);
    try std.testing.expectEqualStrings("s-new-1", launch.launched_id);
    try std.testing.expect(launch.pending_turn != null);

    var read_arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer read_arena.deinit();
    const session = (try sp.getSession(read_arena.allocator(), "s-new-1")) orelse return error.TestUnexpectedResult;
    try std.testing.expectEqual(@as(usize, 0), session.log.len);
}

test "resolveSessionWorkingDir uses session project path" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-session-cwd" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try state.JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();

    try sp.createSession(.{
        .id = "s-cwd-1",
        .project_id = tmp_base,
        .title = "cwd test",
        .model = "opus-4.6",
        .backend = "mock",
        .branch = "main",
        .status = .running,
        .status_text = "",
        .progress = 0,
        .started_at_ms = 1,
        .updated_at_ms = 1,
        .tokens = 0,
        .log = &.{},
    });

    const cwd = try resolveSessionWorkingDir(std.testing.allocator, sp, "s-cwd-1");
    defer std.testing.allocator.free(cwd);
    const expected_z = try std.Io.Dir.cwd().realPathFileAlloc(std.testing.io, tmp_base, std.testing.allocator);
    defer std.testing.allocator.free(expected_z);
    try std.testing.expectEqualStrings(expected_z, cwd);
}

test "resolveSessionWorkingDir rejects missing path-like session project" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-session-cwd-missing" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try state.JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();

    try sp.createSession(.{
        .id = "s-cwd-missing",
        .project_id = "./.atelier-definitely-missing-session-cwd",
        .title = "cwd missing test",
        .model = "opus-4.6",
        .backend = "mock",
        .branch = "main",
        .status = .running,
        .status_text = "",
        .progress = 0,
        .started_at_ms = 1,
        .updated_at_ms = 1,
        .tokens = 0,
        .log = &.{},
    });

    if (resolveSessionWorkingDir(std.testing.allocator, sp, "s-cwd-missing")) |cwd| {
        defer std.testing.allocator.free(cwd);
        return error.ExpectedMissingDirectoryError;
    } else |err| switch (err) {
        error.FileNotFound => {},
        else => return err,
    }
}

test "startPendingTurn sends initial task through backend once" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-start-pending-turn" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try state.JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();

    try sp.createSession(.{
        .id = "s-new-1",
        .project_id = "dojo",
        .title = "dojo — new session",
        .model = "opus-4.6",
        .backend = "mock",
        .branch = "main",
        .status = .running,
        .status_text = "starting up…",
        .progress = 0,
        .started_at_ms = 1,
        .updated_at_ms = 1,
        .tokens = 0,
        .log = &.{},
    });

    var mock_adapter = mock.Adapter.init(std.testing.allocator);
    var claude_a = cli_adapter.Adapter.init(std.testing.allocator, .claude, "definitely-not-a-real-claude-bin", &.{});
    var codex_a = cli_adapter.Adapter.init(std.testing.allocator, .codex, "definitely-not-a-real-codex-bin", &.{});
    var opencode_a = cli_adapter.Adapter.init(std.testing.allocator, .opencode, "definitely-not-a-real-opencode-bin", &.{});
    var pi_a = cli_adapter.Adapter.init(std.testing.allocator, .pi, "definitely-not-a-real-pi-bin", &.{});

    const turn: PendingTurn = .{
        .session_id = try std.testing.allocator.dupe(u8, "s-new-1"),
        .backend_name = try std.testing.allocator.dupe(u8, "mock"),
        .prompt = try std.testing.allocator.dupe(u8, "explain the project layout"),
    };
    defer clearOwnedPendingTurn(std.testing.allocator, turn);

    try startPendingTurn(std.testing.allocator, sp, &mock_adapter, &claude_a, &codex_a, &opencode_a, &pi_a, turn);

    const deadline_ns = nanoTimestamp() + (2 * std.time.ns_per_s);
    var saw_expected_log = false;
    while (nanoTimestamp() < deadline_ns) {
        var read_arena = std.heap.ArenaAllocator.init(std.testing.allocator);
        const maybe_loaded = try sp.getSession(read_arena.allocator(), "s-new-1");
        if (maybe_loaded) |loaded| {
            if (loaded.log.len >= 5) {
                saw_expected_log = true;
                read_arena.deinit();
                break;
            }
        }
        read_arena.deinit();
        try std.Io.sleep(std.testing.io, .fromNanoseconds(10 * std.time.ns_per_ms), .awake);
    }

    var read_arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer read_arena.deinit();
    const loaded = (try sp.getSession(read_arena.allocator(), "s-new-1")) orelse return error.TestUnexpectedResult;
    try std.testing.expect(saw_expected_log);
    try std.testing.expectEqual(@as(usize, 5), loaded.log.len);
    try std.testing.expectEqual(state.LogKind.user, loaded.log[0].kind);
    try std.testing.expectEqualStrings("explain the project layout", loaded.log[0].content);
    try std.testing.expectEqual(state.LogKind.reasoning, loaded.log[1].kind);

    var user_count: usize = 0;
    for (loaded.log) |entry| {
        if (entry.kind == .user and std.mem.eql(u8, entry.content, "explain the project layout")) user_count += 1;
    }
    try std.testing.expectEqual(@as(usize, 1), user_count);
}

test "clearSessionLog empties persisted session history" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-clear-session" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try state.JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();

    try sp.createSession(.{
        .id = "s-clear",
        .project_id = "dojo",
        .title = "clear me",
        .model = "opus-4.6",
        .backend = "mock",
        .branch = "main",
        .status = .running,
        .status_text = "has history",
        .progress = 0.7,
        .started_at_ms = 1,
        .updated_at_ms = 2,
        .tokens = 123,
        .log = &.{.{ .timestamp_ms = 2, .kind = .user, .content = "hello", .meta = "" }},
    });

    try clearSessionLog(std.testing.allocator, sp, "s-clear");

    var read_arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer read_arena.deinit();
    const loaded = (try sp.getSession(read_arena.allocator(), "s-clear")) orelse return error.TestUnexpectedResult;
    try std.testing.expectEqual(@as(usize, 0), loaded.log.len);
    try std.testing.expectEqual(@as(u64, 0), loaded.tokens);
    try std.testing.expectEqualStrings("", loaded.status_text);
    try std.testing.expectEqual(@as(f32, 0), loaded.progress);
    try std.testing.expect(loaded.updated_at_ms >= 2);
}

test "slash clear submission clears current session without backend dispatch" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-slash-clear-session" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try state.JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();

    const session: state.Session = .{
        .id = "s-clear-command",
        .project_id = "dojo",
        .title = "clear command",
        .model = "opus-4.6",
        .backend = "mock",
        .branch = "main",
        .status = .running,
        .status_text = "has history",
        .progress = 0.7,
        .started_at_ms = 1,
        .updated_at_ms = 2,
        .tokens = 123,
        .log = &.{
            .{ .timestamp_ms = 1, .kind = .user, .content = "hello", .meta = "" },
            .{ .timestamp_ms = 2, .kind = .complete, .content = "Turn complete.", .meta = "task complete" },
        },
    };
    try sp.createSession(session);

    var ss = session_screen.State.init(std.testing.allocator);
    defer ss.deinit();
    try ss.prompt.insertSliceAtCursor("  /clear\n");
    var submission = try session_screen.takeSubmission(std.testing.allocator, &ss, sp, session, &.{});
    defer submission.deinit(std.testing.allocator);

    try std.testing.expectEqual(ClearCommandResult.cleared, try handleClearCommandSubmission(std.testing.allocator, sp, &ss, session.id, submission.display_prompt, null));

    var read_arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer read_arena.deinit();
    const loaded = (try sp.getSession(read_arena.allocator(), session.id)) orelse return error.TestUnexpectedResult;
    try std.testing.expectEqual(@as(usize, 0), loaded.log.len);
    try std.testing.expectEqual(@as(u64, 0), loaded.tokens);
}

test "prepareNewSessionLaunch with blank initial task only creates session" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-launch-new-session-blank" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try state.JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();
    const sp = jp.provider();

    const submission: new_session.BuildSubmission = .{
        .session = .{
            .id = "s-new-blank",
            .project_id = "dojo",
            .title = "dojo — new session",
            .model = "opus-4.6",
            .backend = "mock",
            .branch = "main",
            .status = .running,
            .status_text = "",
            .progress = 0,
            .started_at_ms = 1,
            .updated_at_ms = 1,
            .tokens = 0,
            .log = &.{},
        },
        .initial_task = "",
    };

    const launch = try prepareNewSessionLaunch(std.testing.allocator, sp, submission);
    defer std.testing.allocator.free(launch.launched_id);
    try std.testing.expectEqualStrings("s-new-blank", launch.launched_id);
    try std.testing.expect(launch.pending_turn == null);

    var read_arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer read_arena.deinit();
    const session = (try sp.getSession(read_arena.allocator(), "s-new-blank")) orelse return error.TestUnexpectedResult;
    try std.testing.expectEqual(@as(usize, 0), session.log.len);
}

fn nanoTimestamp() i128 {
    var ts: std.c.timespec = undefined;
    if (std.c.clock_gettime(.REALTIME, &ts) != 0) return 0;
    return @as(i128, @intCast(ts.sec)) * std.time.ns_per_s + @as(i128, @intCast(ts.nsec));
}
