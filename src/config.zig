const std = @import("std");
const vaxis = @import("vaxis");
const yaml = @import("yaml");

pub const Action = enum {
    // global
    quit,
    new_session,
    command_palette,
    open_settings,
    help,
    // dashboard
    next_item,
    prev_item,
    open_item,
    // new_session
    next_block,
    prev_block,
    cycle_model,
    cycle_model_back,
    submit,
    cancel,
    // session
    enter_insert,
    search_sessions,
    create_sub_session,
    delete_session,
    clear_session,
    next_session,
    prev_session,
    toggle_inspector,
    focus_prompt,
    focus_timeline,
    focus_sidebar,
    scroll_down,
    scroll_up,
    pause_agent,
    stop_agent,
    send_prompt,
    toggle_prompt_mode,

    pub fn fromString(name: []const u8) ?Action {
        inline for (@typeInfo(Action).@"enum".fields) |f| {
            if (std.mem.eql(u8, name, f.name)) return @enumFromInt(f.value);
        }
        return null;
    }
};

pub const Scope = enum { global, dashboard, new_session, session };

pub const Binding = struct {
    codepoint: u21,
    mods: vaxis.Key.Modifiers,
    action: Action,
    /// Original text from YAML, kept for diagnostics and for rendering
    /// contextual key hints in the UI.
    display: []const u8,
};

pub const Terminal = struct {
    min_cols: u16 = 120,
    min_rows: u16 = 40,
    fps: u16 = 30,
};

pub const UserInfo = struct {
    display_name: []const u8 = "",
    initials: []const u8 = "",
};

pub const Defaults = struct {
    model: []const u8 = "opus-4.6",
    project_dir: []const u8 = "~/code",
    user: UserInfo = .{},
};

pub const AgentRuntime = struct {
    bin: []const u8,
    args: []const []const u8 = &.{},
};

pub const Agents = struct {
    default: []const u8 = "claude",
    cancel_double_press_ms: u32 = 200,
    claude: AgentRuntime = .{ .bin = "claude" },
    codex: AgentRuntime = .{ .bin = "codex" },
    opencode: AgentRuntime = .{ .bin = "opencode" },
    pi: AgentRuntime = .{ .bin = "pi" },
};

pub const Config = struct {
    arena: std.heap.ArenaAllocator,
    defaults: Defaults,
    terminal: Terminal,
    agents: Agents,
    global: []Binding,
    dashboard: []Binding,
    new_session: []Binding,
    session: []Binding,

    pub fn deinit(self: *Config) void {
        self.arena.deinit();
    }

    /// Returns the first Action bound to this key in `scope`, falling back to
    /// `global`, then built-in dashboard essentials. Returns null if no
    /// binding matches.
    pub fn lookup(self: *const Config, scope: Scope, key: vaxis.Key) ?Action {
        if (matchIn(scopeBindings(self, scope), key)) |a| return a;
        if (scope != .global) {
            if (matchIn(self.global, key)) |a| return a;
        }
        if (matchIn(fallbackBindings(scope), key)) |a| return a;
        return null;
    }

    fn scopeBindings(self: *const Config, scope: Scope) []const Binding {
        return switch (scope) {
            .global => self.global,
            .dashboard => self.dashboard,
            .new_session => self.new_session,
            .session => self.session,
        };
    }

    fn matchIn(bindings: []const Binding, key: vaxis.Key) ?Action {
        for (bindings) |b| {
            if (key.matches(b.codepoint, b.mods)) return b.action;
        }
        return null;
    }
};

const dashboard_fallback_bindings = [_]Binding{
    .{ .codepoint = 'j', .mods = .{}, .action = .next_item, .display = "j" },
    .{ .codepoint = vaxis.Key.down, .mods = .{}, .action = .next_item, .display = "down" },
    .{ .codepoint = 'k', .mods = .{}, .action = .prev_item, .display = "k" },
    .{ .codepoint = vaxis.Key.up, .mods = .{}, .action = .prev_item, .display = "up" },
    .{ .codepoint = vaxis.Key.enter, .mods = .{}, .action = .open_item, .display = "enter" },
    .{ .codepoint = 'n', .mods = .{}, .action = .new_session, .display = "n" },
    .{ .codepoint = '/', .mods = .{}, .action = .command_palette, .display = "/" },
    .{ .codepoint = 's', .mods = .{}, .action = .open_settings, .display = "s" },
    .{ .codepoint = '?', .mods = .{}, .action = .help, .display = "?" },
};

const session_fallback_bindings = [_]Binding{
    .{ .codepoint = 'i', .mods = .{}, .action = .enter_insert, .display = "i" },
    .{ .codepoint = vaxis.Key.tab, .mods = .{ .shift = true }, .action = .toggle_prompt_mode, .display = "shift+tab" },
    .{ .codepoint = '/', .mods = .{}, .action = .search_sessions, .display = "/" },
    .{ .codepoint = 'a', .mods = .{}, .action = .create_sub_session, .display = "a" },
    .{ .codepoint = 'd', .mods = .{}, .action = .delete_session, .display = "d" },
    .{ .codepoint = 'c', .mods = .{}, .action = .clear_session, .display = "c" },
    .{ .codepoint = 'j', .mods = .{}, .action = .next_session, .display = "j" },
    .{ .codepoint = vaxis.Key.down, .mods = .{}, .action = .next_session, .display = "down" },
    .{ .codepoint = 'd', .mods = .{ .ctrl = true }, .action = .scroll_down, .display = "ctrl+d" },
    .{ .codepoint = 'k', .mods = .{}, .action = .prev_session, .display = "k" },
    .{ .codepoint = vaxis.Key.up, .mods = .{}, .action = .prev_session, .display = "up" },
    .{ .codepoint = 'u', .mods = .{ .ctrl = true }, .action = .scroll_up, .display = "ctrl+u" },
    .{ .codepoint = vaxis.Key.enter, .mods = .{}, .action = .open_item, .display = "enter" },
};

fn fallbackBindings(scope: Scope) []const Binding {
    return switch (scope) {
        .dashboard => &dashboard_fallback_bindings,
        .session => &session_fallback_bindings,
        else => &.{},
    };
}

pub const LoadError = error{
    ParseFailure,
    InvalidKeyBinding,
    DuplicateBinding,
    UnknownAction,
} || std.mem.Allocator.Error || anyerror;

/// The default config that ships inside the binary. Kept in sync with
/// `config.example.yaml` — copied verbatim to `~/.atelier/config.yaml` on
/// first run.
pub const example_yaml = @embedFile("config.example.yaml");

/// Resolve `~/.atelier/config.yaml`, writing the default on first run, then
/// parse and validate. The returned `Config` owns its arena — caller must
/// call `deinit`.
pub fn load(gpa: std.mem.Allocator) !Config {
    const path = try resolveConfigPath(gpa);
    defer gpa.free(path.full);
    defer gpa.free(path.dir);

    var threaded = std.Io.Threaded.init(gpa, .{});
    defer threaded.deinit();
    const io = threaded.io();
    const cwd = std.Io.Dir.cwd();

    // First run: create the dir and write defaults.
    cwd.access(io, path.full, .{}) catch {
        try cwd.createDirPath(io, path.dir);
        var f = try cwd.createFile(io, path.full, .{});
        defer f.close(io);
        try f.writeStreamingAll(io, example_yaml);
    };

    const source = try cwd.readFileAlloc(io, path.full, gpa, .limited(1 * 1024 * 1024));
    defer gpa.free(source);

    return try parse(gpa, source);
}

pub fn parse(gpa: std.mem.Allocator, source: []const u8) !Config {
    var cfg: Config = .{
        .arena = std.heap.ArenaAllocator.init(gpa),
        .defaults = .{},
        .terminal = .{},
        .agents = .{},
        .global = &.{},
        .dashboard = &.{},
        .new_session = &.{},
        .session = &.{},
    };
    errdefer cfg.arena.deinit();
    const a = cfg.arena.allocator();

    // zig-yaml's Yaml struct holds its own arenas; keep it alive only long
    // enough to copy out what we need into our arena.
    var parsed: yaml.Yaml = .{ .source = source };
    defer parsed.deinit(gpa);
    parsed.load(gpa) catch |err| {
        if (err == error.ParseFailure) {
            std.log.err("config: YAML parse failure", .{});
        }
        return err;
    };

    if (parsed.docs.items.len == 0) return cfg;
    const root = parsed.docs.items[0];
    const root_map = root.asMap() orelse return cfg;

    if (root_map.get("defaults")) |v| try applyDefaults(a, &cfg.defaults, v);
    if (root_map.get("terminal")) |v| try applyTerminal(&cfg.terminal, v);
    if (root_map.get("agents")) |v| try applyAgents(a, &cfg.agents, v);

    if (root_map.get("keymap")) |km_v| {
        const km = km_v.asMap() orelse return cfg;
        if (km.get("global")) |v| cfg.global = try parseScope(a, v);
        if (km.get("dashboard")) |v| cfg.dashboard = try parseScope(a, v);
        if (km.get("new_session")) |v| cfg.new_session = try parseScope(a, v);
        if (km.get("session")) |v| cfg.session = try parseScope(a, v);
    }

    // Reject duplicate key bindings within a single scope.
    try checkDupes(cfg.global);
    try checkDupes(cfg.dashboard);
    try checkDupes(cfg.new_session);
    try checkDupes(cfg.session);

    return cfg;
}

fn applyDefaults(a: std.mem.Allocator, d: *Defaults, v: yaml.Yaml.Value) !void {
    const m = v.asMap() orelse return;
    if (m.get("model")) |x| if (x.asScalar()) |s| {
        d.model = try a.dupe(u8, s);
    };
    if (m.get("project_dir")) |x| if (x.asScalar()) |s| {
        d.project_dir = try a.dupe(u8, s);
    };
    if (m.get("user")) |v_user| {
        const um = v_user.asMap() orelse return;
        if (um.get("display_name")) |x| if (x.asScalar()) |s| {
            d.user.display_name = try a.dupe(u8, s);
        };
        if (um.get("initials")) |x| if (x.asScalar()) |s| {
            d.user.initials = try a.dupe(u8, s);
        };
    }
}

fn applyTerminal(t: *Terminal, v: yaml.Yaml.Value) !void {
    const m = v.asMap() orelse return;
    if (m.get("min_cols")) |x| if (x.asScalar()) |s| {
        t.min_cols = std.fmt.parseInt(u16, s, 10) catch t.min_cols;
    };
    if (m.get("min_rows")) |x| if (x.asScalar()) |s| {
        t.min_rows = std.fmt.parseInt(u16, s, 10) catch t.min_rows;
    };
    if (m.get("fps")) |x| if (x.asScalar()) |s| {
        t.fps = std.fmt.parseInt(u16, s, 10) catch t.fps;
    };
}

fn applyAgents(a: std.mem.Allocator, agents: *Agents, v: yaml.Yaml.Value) !void {
    const m = v.asMap() orelse return;
    if (m.get("default")) |x| if (x.asScalar()) |s| {
        agents.default = try a.dupe(u8, s);
    };
    if (m.get("cancel_double_press_ms")) |x| if (x.asScalar()) |s| {
        agents.cancel_double_press_ms = std.fmt.parseInt(u32, s, 10) catch agents.cancel_double_press_ms;
    };
    if (m.get("claude")) |x| try applyAgentRuntime(a, &agents.claude, x);
    if (m.get("codex")) |x| try applyAgentRuntime(a, &agents.codex, x);
    if (m.get("opencode")) |x| try applyAgentRuntime(a, &agents.opencode, x);
    if (m.get("pi")) |x| try applyAgentRuntime(a, &agents.pi, x);
}

fn applyAgentRuntime(a: std.mem.Allocator, runtime: *AgentRuntime, v: yaml.Yaml.Value) !void {
    if (v.asScalar()) |s| {
        runtime.bin = try dupeMaybeExpandHome(a, s);
        return;
    }
    const m = v.asMap() orelse return;
    if (m.get("bin")) |x| if (x.asScalar()) |s| {
        runtime.bin = try dupeMaybeExpandHome(a, s);
    };
    if (m.get("args")) |x| runtime.args = try parseStringList(a, x);
}

fn dupeMaybeExpandHome(a: std.mem.Allocator, s: []const u8) ![]u8 {
    const is_home = std.mem.eql(u8, s, "~");
    const is_home_child = std.mem.startsWith(u8, s, "~/");
    if (!is_home and !is_home_child) return a.dupe(u8, s);

    const home = if (std.c.getenv("HOME")) |h| std.mem.span(h) else return a.dupe(u8, s);

    if (is_home) return a.dupe(u8, home);
    return std.fs.path.join(a, &.{ home, s[2..] });
}

fn parseStringList(a: std.mem.Allocator, v: yaml.Yaml.Value) ![]const []const u8 {
    if (v.asScalar()) |s| {
        const out = try a.alloc([]const u8, 1);
        out[0] = try a.dupe(u8, s);
        return out;
    }
    switch (v) {
        .list => |list| {
            const out = try a.alloc([]const u8, list.len);
            var written: usize = 0;
            errdefer {
                for (out[0..written]) |item| a.free(item);
                a.free(out);
            }
            for (list, 0..) |item, idx| {
                const scalar = item.asScalar() orelse return error.InvalidKeyBinding;
                out[idx] = try a.dupe(u8, scalar);
                written = idx + 1;
            }
            return out;
        },
        else => return error.InvalidKeyBinding,
    }
}

fn parseScope(a: std.mem.Allocator, v: yaml.Yaml.Value) ![]Binding {
    const m = v.asMap() orelse return &.{};
    var out: std.ArrayList(Binding) = .empty;
    defer out.deinit(a);

    for (m.keys(), m.values()) |key, value| {
        const action = Action.fromString(key) orelse {
            std.log.warn("config: unknown action '{s}' (ignored)", .{key});
            continue;
        };
        switch (value) {
            .scalar => |s| try pushBinding(a, &out, action, s),
            .list => |list| {
                for (list) |item| {
                    if (item.asScalar()) |s| try pushBinding(a, &out, action, s);
                }
            },
            else => return error.InvalidKeyBinding,
        }
    }

    return try out.toOwnedSlice(a);
}

fn pushBinding(
    a: std.mem.Allocator,
    out: *std.ArrayList(Binding),
    action: Action,
    text: []const u8,
) !void {
    const parsed = try parseKey(text);
    try out.append(a, .{
        .codepoint = parsed.codepoint,
        .mods = parsed.mods,
        .action = action,
        .display = try a.dupe(u8, text),
    });
}

const ParsedKey = struct { codepoint: u21, mods: vaxis.Key.Modifiers };

fn parseKey(text: []const u8) !ParsedKey {
    var mods: vaxis.Key.Modifiers = .{};
    var it = std.mem.splitScalar(u8, text, '+');
    var last: ?[]const u8 = null;
    while (it.next()) |part| {
        if (last) |l| {
            applyModifier(&mods, l) catch return error.InvalidKeyBinding;
        }
        last = part;
    }
    const token = last orelse return error.InvalidKeyBinding;
    return .{ .codepoint = try codepointFor(token), .mods = mods };
}

fn applyModifier(mods: *vaxis.Key.Modifiers, name: []const u8) !void {
    if (std.ascii.eqlIgnoreCase(name, "ctrl")) {
        mods.ctrl = true;
    } else if (std.ascii.eqlIgnoreCase(name, "alt")) {
        mods.alt = true;
    } else if (std.ascii.eqlIgnoreCase(name, "shift")) {
        mods.shift = true;
    } else if (std.ascii.eqlIgnoreCase(name, "cmd") or std.ascii.eqlIgnoreCase(name, "meta") or std.ascii.eqlIgnoreCase(name, "super")) {
        // On a TTY, cmd/meta/super all arrive as modifiers with no practical
        // distinction between them for our purposes; collapse to ctrl so that
        // terminals without kitty-keyboard still resolve the binding.
        mods.ctrl = true;
    } else {
        return error.InvalidKeyBinding;
    }
}

fn codepointFor(name: []const u8) !u21 {
    if (name.len == 0) return error.InvalidKeyBinding;

    // Named keys first
    if (std.ascii.eqlIgnoreCase(name, "enter") or std.ascii.eqlIgnoreCase(name, "return")) return vaxis.Key.enter;
    if (std.ascii.eqlIgnoreCase(name, "esc") or std.ascii.eqlIgnoreCase(name, "escape")) return vaxis.Key.escape;
    if (std.ascii.eqlIgnoreCase(name, "space")) return vaxis.Key.space;
    if (std.ascii.eqlIgnoreCase(name, "tab")) return vaxis.Key.tab;
    if (std.ascii.eqlIgnoreCase(name, "backspace")) return vaxis.Key.backspace;
    if (std.ascii.eqlIgnoreCase(name, "left")) return vaxis.Key.left;
    if (std.ascii.eqlIgnoreCase(name, "right")) return vaxis.Key.right;
    if (std.ascii.eqlIgnoreCase(name, "up")) return vaxis.Key.up;
    if (std.ascii.eqlIgnoreCase(name, "down")) return vaxis.Key.down;
    if (std.ascii.eqlIgnoreCase(name, "home")) return vaxis.Key.home;
    if (std.ascii.eqlIgnoreCase(name, "end")) return vaxis.Key.end;
    if (std.ascii.eqlIgnoreCase(name, "page_up") or std.ascii.eqlIgnoreCase(name, "pageup")) return vaxis.Key.page_up;
    if (std.ascii.eqlIgnoreCase(name, "page_down") or std.ascii.eqlIgnoreCase(name, "pagedown")) return vaxis.Key.page_down;
    if (std.ascii.eqlIgnoreCase(name, "delete") or std.ascii.eqlIgnoreCase(name, "del")) return vaxis.Key.delete;

    // Single-character literal (ascii or multibyte)
    const view = std.unicode.Utf8View.init(name) catch return error.InvalidKeyBinding;
    var iter = view.iterator();
    const first = iter.nextCodepoint() orelse return error.InvalidKeyBinding;
    if (iter.nextCodepoint() != null) return error.InvalidKeyBinding;
    return first;
}

fn checkDupes(bindings: []const Binding) !void {
    for (bindings, 0..) |a, i| {
        for (bindings[i + 1 ..]) |b| {
            if (a.codepoint == b.codepoint and
                a.mods.ctrl == b.mods.ctrl and
                a.mods.alt == b.mods.alt and
                a.mods.shift == b.mods.shift)
            {
                std.log.warn("config: duplicate binding '{s}' for actions {s} and {s}", .{ a.display, @tagName(a.action), @tagName(b.action) });
                return error.DuplicateBinding;
            }
        }
    }
}

pub const ResolvedPath = struct {
    full: []u8,
    dir: []u8,
};

pub fn resolveConfigPath(gpa: std.mem.Allocator) !ResolvedPath {
    const home = std.mem.span(std.c.getenv("HOME") orelse return error.AccessDenied);
    const dir = try std.fs.path.join(gpa, &.{ home, ".atelier" });
    errdefer gpa.free(dir);
    const full = try std.fs.path.join(gpa, &.{ dir, "config.yaml" });
    return .{ .full = full, .dir = dir };
}

// ─── tests ─────────────────────────────────────────────────────────────────

test "parses agent defaults and runtime overrides" {
    const src =
        \\agents:
        \\  default: pi
        \\  cancel_double_press_ms: 350
        \\  codex:
        \\    bin: codex-nightly
        \\    args: ["exec", "--skip-git-repo-check"]
        \\  opencode: oc
        \\
    ;
    var cfg = try parse(std.testing.allocator, src);
    defer cfg.deinit();
    try std.testing.expectEqualStrings("pi", cfg.agents.default);
    try std.testing.expectEqual(@as(u32, 350), cfg.agents.cancel_double_press_ms);
    try std.testing.expectEqualStrings("codex-nightly", cfg.agents.codex.bin);
    try std.testing.expectEqual(@as(usize, 2), cfg.agents.codex.args.len);
    try std.testing.expectEqualStrings("--skip-git-repo-check", cfg.agents.codex.args[1]);
    try std.testing.expectEqualStrings("oc", cfg.agents.opencode.bin);
}

test "parses minimal keymap" {
    const src =
        \\keymap:
        \\  global:
        \\    quit: "q"
        \\    new_session: "ctrl+n"
        \\  session:
        \\    toggle_inspector: "I"
        \\
    ;
    var cfg = try parse(std.testing.allocator, src);
    defer cfg.deinit();
    try std.testing.expectEqual(@as(usize, 2), cfg.global.len);
    try std.testing.expectEqual(@as(usize, 1), cfg.session.len);
}

test "parses multi-binding list" {
    const src =
        \\keymap:
        \\  global:
        \\    quit: ["ctrl+c", "q"]
        \\
    ;
    var cfg = try parse(std.testing.allocator, src);
    defer cfg.deinit();
    try std.testing.expectEqual(@as(usize, 2), cfg.global.len);
}

test "rejects duplicate binding in scope" {
    const prev_log_level = std.testing.log_level;
    std.testing.log_level = .err;
    defer std.testing.log_level = prev_log_level;

    const src =
        \\keymap:
        \\  global:
        \\    quit: "q"
        \\    help: "q"
        \\
    ;
    const r = parse(std.testing.allocator, src);
    try std.testing.expectError(error.DuplicateBinding, r);
}

test "lookup prefers scope over global" {
    const src =
        \\keymap:
        \\  global:
        \\    help: "?"
        \\  session:
        \\    focus_prompt: "p"
        \\
    ;
    var cfg = try parse(std.testing.allocator, src);
    defer cfg.deinit();

    const k_p: vaxis.Key = .{ .codepoint = 'p', .text = "p" };
    try std.testing.expectEqual(@as(?Action, .focus_prompt), cfg.lookup(.session, k_p));

    const k_q: vaxis.Key = .{ .codepoint = '?', .text = "?" };
    try std.testing.expectEqual(@as(?Action, .help), cfg.lookup(.dashboard, k_q));
}

test "dashboard supports vi and arrow navigation bindings" {
    const src =
        \\keymap:
        \\  dashboard:
        \\    next_item: ["j", "down"]
        \\    prev_item: ["k", "up"]
        \\
    ;
    var cfg = try parse(std.testing.allocator, src);
    defer cfg.deinit();

    try std.testing.expectEqual(@as(usize, 4), cfg.dashboard.len);

    const k_j: vaxis.Key = .{ .codepoint = 'j', .text = "j" };
    const k_down: vaxis.Key = .{ .codepoint = vaxis.Key.down };
    const k_k: vaxis.Key = .{ .codepoint = 'k', .text = "k" };
    const k_up: vaxis.Key = .{ .codepoint = vaxis.Key.up };

    try std.testing.expectEqual(@as(?Action, .next_item), cfg.lookup(.dashboard, k_j));
    try std.testing.expectEqual(@as(?Action, .next_item), cfg.lookup(.dashboard, k_down));
    try std.testing.expectEqual(@as(?Action, .prev_item), cfg.lookup(.dashboard, k_k));
    try std.testing.expectEqual(@as(?Action, .prev_item), cfg.lookup(.dashboard, k_up));
}

test "dashboard falls back to built-in essentials when omitted" {
    const src =
        \\keymap:
        \\  global:
        \\    quit: "q"
        \\
    ;
    var cfg = try parse(std.testing.allocator, src);
    defer cfg.deinit();

    const k_j: vaxis.Key = .{ .codepoint = 'j', .text = "j" };
    const k_down: vaxis.Key = .{ .codepoint = vaxis.Key.down };
    const k_k: vaxis.Key = .{ .codepoint = 'k', .text = "k" };
    const k_up: vaxis.Key = .{ .codepoint = vaxis.Key.up };
    const k_enter: vaxis.Key = .{ .codepoint = vaxis.Key.enter };
    const k_n: vaxis.Key = .{ .codepoint = 'n', .text = "n" };
    const k_slash: vaxis.Key = .{ .codepoint = '/', .text = "/" };
    const k_question: vaxis.Key = .{ .codepoint = '?', .text = "?" };

    try std.testing.expectEqual(@as(?Action, .next_item), cfg.lookup(.dashboard, k_j));
    try std.testing.expectEqual(@as(?Action, .next_item), cfg.lookup(.dashboard, k_down));
    try std.testing.expectEqual(@as(?Action, .prev_item), cfg.lookup(.dashboard, k_k));
    try std.testing.expectEqual(@as(?Action, .prev_item), cfg.lookup(.dashboard, k_up));
    try std.testing.expectEqual(@as(?Action, .open_item), cfg.lookup(.dashboard, k_enter));
    try std.testing.expectEqual(@as(?Action, .new_session), cfg.lookup(.dashboard, k_n));
    try std.testing.expectEqual(@as(?Action, .command_palette), cfg.lookup(.dashboard, k_slash));
    try std.testing.expectEqual(@as(?Action, .help), cfg.lookup(.dashboard, k_question));
}

test "session falls back to vi and arrow scrolling bindings" {
    const src =
        \\keymap:
        \\  global:
        \\    quit: "q"
        \\
    ;
    var cfg = try parse(std.testing.allocator, src);
    defer cfg.deinit();

    const k_j: vaxis.Key = .{ .codepoint = 'j', .text = "j" };
    const k_down: vaxis.Key = .{ .codepoint = vaxis.Key.down };
    const k_ctrl_d: vaxis.Key = .{ .codepoint = 'd', .mods = .{ .ctrl = true } };
    const k_k: vaxis.Key = .{ .codepoint = 'k', .text = "k" };
    const k_up: vaxis.Key = .{ .codepoint = vaxis.Key.up };
    const k_ctrl_u: vaxis.Key = .{ .codepoint = 'u', .mods = .{ .ctrl = true } };
    const k_enter: vaxis.Key = .{ .codepoint = vaxis.Key.enter };
    const k_i: vaxis.Key = .{ .codepoint = 'i', .text = "i" };
    const k_slash: vaxis.Key = .{ .codepoint = '/', .text = "/" };
    const k_a: vaxis.Key = .{ .codepoint = 'a', .text = "a" };
    const k_d: vaxis.Key = .{ .codepoint = 'd', .text = "d" };
    const k_c: vaxis.Key = .{ .codepoint = 'c', .text = "c" };

    try std.testing.expectEqual(@as(?Action, .enter_insert), cfg.lookup(.session, k_i));
    try std.testing.expectEqual(@as(?Action, .search_sessions), cfg.lookup(.session, k_slash));
    try std.testing.expectEqual(@as(?Action, .create_sub_session), cfg.lookup(.session, k_a));
    try std.testing.expectEqual(@as(?Action, .delete_session), cfg.lookup(.session, k_d));
    try std.testing.expectEqual(@as(?Action, .clear_session), cfg.lookup(.session, k_c));
    try std.testing.expectEqual(@as(?Action, .next_session), cfg.lookup(.session, k_j));
    try std.testing.expectEqual(@as(?Action, .next_session), cfg.lookup(.session, k_down));
    try std.testing.expectEqual(@as(?Action, .scroll_down), cfg.lookup(.session, k_ctrl_d));
    try std.testing.expectEqual(@as(?Action, .prev_session), cfg.lookup(.session, k_k));
    try std.testing.expectEqual(@as(?Action, .prev_session), cfg.lookup(.session, k_up));
    try std.testing.expectEqual(@as(?Action, .scroll_up), cfg.lookup(.session, k_ctrl_u));
    try std.testing.expectEqual(@as(?Action, .open_item), cfg.lookup(.session, k_enter));
}

test "dashboard user bindings override built-in essentials" {
    const src =
        \\keymap:
        \\  dashboard:
        \\    open_item: "n"
        \\
    ;
    var cfg = try parse(std.testing.allocator, src);
    defer cfg.deinit();

    const k_n: vaxis.Key = .{ .codepoint = 'n', .text = "n" };
    try std.testing.expectEqual(@as(?Action, .open_item), cfg.lookup(.dashboard, k_n));
}
