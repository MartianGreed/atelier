//! Port of the "Dashboard Dark" frame (V8R26). Stateless render function
//! — the caller owns the `DashboardData` lifetime (typically a per-frame
//! arena).

const std = @import("std");
const vaxis = @import("vaxis");
const theme = @import("../theme.zig");
const state = @import("../state.zig");
const widgets = @import("../widgets.zig");

pub const DashboardData = struct {
    greeting: []const u8,        // "afternoon" → becomes "Good afternoon, Valentin"
    user_display: []const u8,    // "Valentin"
    user_initials: []const u8,   // "VD"
    active_agents: u32,
    sessions_today: u32,
    sessions_today_delta: i32,
    tokens_total: u64,
    avg_cost_text: []const u8,   // free-form label e.g. "8m"
    projects: []const state.Project,
    sessions: []const state.Session,
    connection_host: []const u8, // "anthropic.com"
    spend_today_text: []const u8, // "$2.40 today"
};

/// Compute a DashboardData snapshot from StateProvider + current time.
/// All string allocations land in `a` (typically a per-frame arena).
pub fn compute(a: std.mem.Allocator, sp: state.StateProvider, user_display: []const u8) !DashboardData {
    const projects = try sp.listProjects(a);
    const sessions = try sp.listSessions(a, null);

    var active: u32 = 0;
    var today: u32 = 0;
    var tokens: u64 = 0;
    const now_ms = std.time.milliTimestamp();
    const day_ms: i64 = 24 * 60 * 60 * 1000;
    for (sessions) |s| {
        if (s.status == .running) active += 1;
        if (now_ms - s.started_at_ms < day_ms) today += 1;
        tokens +|= s.tokens;
    }

    const initials = try initialsOf(a, user_display);

    return .{
        .greeting = greetingFor(std.time.timestamp()),
        .user_display = user_display,
        .user_initials = initials,
        .active_agents = active,
        .sessions_today = today,
        .sessions_today_delta = @intCast(@min(@as(i32, @intCast(today)), 3)), // placeholder
        .tokens_total = tokens,
        .avg_cost_text = "8m",
        .projects = projects,
        .sessions = sessions,
        .connection_host = "anthropic.com",
        .spend_today_text = "$2.40 today",
    };
}

fn greetingFor(epoch_s: i64) []const u8 {
    const secs_in_day: i64 = 24 * 60 * 60;
    const tod: i64 = @mod(epoch_s, secs_in_day);
    const hour: i64 = @divFloor(tod, 60 * 60);
    if (hour < 5) return "night";
    if (hour < 12) return "morning";
    if (hour < 18) return "afternoon";
    return "evening";
}

fn initialsOf(a: std.mem.Allocator, name: []const u8) ![]const u8 {
    var out: [4]u8 = undefined;
    var i: usize = 0;
    var take_next = true;
    for (name) |c| {
        if (c == ' ' or c == '-' or c == '_') {
            take_next = true;
            continue;
        }
        if (take_next and i < out.len) {
            out[i] = std.ascii.toUpper(c);
            i += 1;
            take_next = false;
        }
    }
    if (i == 0) return a.dupe(u8, "?");
    return a.dupe(u8, out[0..i]);
}

/// Draw the dashboard into `root`. Expects `root` to cover the full screen.
pub fn render(
    allocator: std.mem.Allocator,
    root: vaxis.Window,
    cfg: anytype, // duck-typed — needs .global with []Binding so we can pull key labels
    p: theme.Palette,
    d: DashboardData,
) !void {
    widgets.fillBg(root, p.bg);

    // Top bar: 2 rows (content + border).
    const topbar = root.child(.{ .height = 2 });
    drawTopbar(topbar, p, d);

    // Footer: 1 row at the bottom.
    const foot_y: i17 = if (root.height > 0) @intCast(root.height - 1) else 0;
    const footer = root.child(.{ .y_off = foot_y, .height = 1 });
    drawFooter(allocator, footer, p, cfg, d);

    // Body: everything in between.
    const body_h: u16 = if (root.height > 3) root.height - 3 else 0;
    const body = root.child(.{ .y_off = 2, .height = body_h });
    try drawBody(allocator, body, p, d);
}

// ─── topbar ───────────────────────────────────────────────────────────────

fn drawTopbar(bar: vaxis.Window, p: theme.Palette, d: DashboardData) void {
    widgets.fillBg(bar, p.bg);

    const left = [_]vaxis.Segment{
        widgets.dotSegment(p.text, p.bg),
        .{ .text = "atelier", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
        .{ .text = "  ·  ", .style = .{ .fg = p.border, .bg = p.bg } },
        .{ .text = "agents", .style = .{ .fg = p.muted, .bg = p.bg } },
        .{ .text = "   ", .style = .{ .bg = p.bg } },
        .{ .text = "Workspace", .style = .{ .fg = p.muted, .bg = p.bg } },
        .{ .text = "   ", .style = .{ .bg = p.bg } },
        .{ .text = "All projects", .style = .{ .fg = p.dim, .bg = p.bg } },
    };
    widgets.printLeft(bar, 0, 2, &left);

    var active_buf: [32]u8 = undefined;
    const active_text = std.fmt.bufPrint(&active_buf, "{d} active", .{d.active_agents}) catch "n/a";

    const right = [_]vaxis.Segment{
        widgets.dotSegment(p.live, p.bg),
        .{ .text = active_text, .style = .{ .fg = p.text, .bg = p.bg } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = d.spend_today_text, .style = .{ .fg = p.muted, .bg = p.bg } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = d.user_initials, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
    };
    const right_w: u16 = @intCast(2 + active_text.len + 2 + d.spend_today_text.len + 2 + d.user_initials.len);
    widgets.printRight(bar, 0, right_w + 2, &right);

    widgets.hline(bar, 1, p.border, p.bg);
}

// ─── footer ───────────────────────────────────────────────────────────────

fn drawFooter(
    allocator: std.mem.Allocator,
    foot: vaxis.Window,
    p: theme.Palette,
    cfg: anytype,
    d: DashboardData,
) void {
    _ = allocator;
    widgets.fillBg(foot, p.bg);

    const quit = firstDisplay(cfg.global, "quit") orelse "q";
    const ns = firstDisplay(cfg.global, "new_session") orelse "ctrl+n";
    const cp = firstDisplay(cfg.global, "command_palette") orelse "ctrl+k";
    const st = firstDisplay(cfg.global, "open_settings") orelse "ctrl+,";
    const help = firstDisplay(cfg.global, "help") orelse "?";

    var buf: [256]u8 = undefined;
    const left_text = std.fmt.bufPrint(
        &buf,
        "{s} new session · {s} palette · {s} settings · {s} help · {s} quit",
        .{ ns, cp, st, help, quit },
    ) catch "";
    const left = [_]vaxis.Segment{.{ .text = left_text, .style = .{ .fg = p.dim, .bg = p.bg } }};
    widgets.printLeft(foot, 0, 2, &left);

    const right = [_]vaxis.Segment{
        widgets.dotSegment(p.live, p.bg),
        .{ .text = "connected · ", .style = .{ .fg = p.dim, .bg = p.bg } },
        .{ .text = d.connection_host, .style = .{ .fg = p.label, .bg = p.bg } },
    };
    const right_w: u16 = @intCast(2 + "connected · ".len + d.connection_host.len);
    widgets.printRight(foot, 0, right_w + 2, &right);
}

fn firstDisplay(bindings: anytype, name: []const u8) ?[]const u8 {
    for (bindings) |b| {
        if (std.mem.eql(u8, @tagName(b.action), name)) return b.display;
    }
    return null;
}

// ─── body ─────────────────────────────────────────────────────────────────

fn drawBody(a: std.mem.Allocator, body: vaxis.Window, p: theme.Palette, d: DashboardData) !void {
    widgets.fillBg(body, p.bg);

    const pad_x: u16 = 4;
    const inner_x: u16 = pad_x;
    const inner_w: u16 = if (body.width > pad_x * 2) body.width - pad_x * 2 else body.width;

    var y: u16 = 1;

    // OVERVIEW overline
    const overview = [_]vaxis.Segment{
        .{ .text = "OVERVIEW", .style = .{ .fg = p.label, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, y, inner_x, &overview);
    y += 1;

    // Greeting headline
    var greet_buf: [128]u8 = undefined;
    const greet_text = std.fmt.bufPrint(&greet_buf, "Good {s}, {s}", .{ d.greeting, d.user_display }) catch "Welcome";
    const greet = [_]vaxis.Segment{
        .{ .text = greet_text, .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, y, inner_x, &greet);
    y += 1;

    var sub_buf: [128]u8 = undefined;
    const running = countRunning(d.sessions);
    const proj_count = countActiveProjects(d.sessions);
    const sub_text = std.fmt.bufPrint(&sub_buf, "You have {d} agent{s} running across {d} project{s}.", .{
        running, pluralS(running), proj_count, pluralS(proj_count),
    }) catch "";
    const sub = [_]vaxis.Segment{
        .{ .text = sub_text, .style = .{ .fg = p.muted, .bg = p.bg } },
    };
    widgets.printLeft(body, y, inner_x, &sub);
    y += 2;

    // Stats row: 4 cards, gap 2, each 5 rows tall.
    const stat_w: u16 = if (inner_w >= 4 * 16 + 3 * 2) (inner_w - 3 * 2) / 4 else inner_w / 4;
    drawStatCards(body, inner_x, y, stat_w, p, d);
    y += 6;

    // Active sessions section.
    y = try drawActiveSessions(body, inner_x, y, inner_w, p, d);
    y += 1;

    // Lower 2-column: Recent projects | Suggested actions.
    if (y < body.height) {
        try drawLowerRow(a, body, inner_x, y, inner_w, p, d);
    }
}

fn countRunning(sessions: []const state.Session) u32 {
    var n: u32 = 0;
    for (sessions) |s| if (s.status == .running) {
        n += 1;
    };
    return n;
}

fn countActiveProjects(sessions: []const state.Session) u32 {
    var seen: [16][]const u8 = undefined;
    var n: u32 = 0;
    for (sessions) |s| {
        if (s.status != .running) continue;
        var dup = false;
        for (seen[0..n]) |x| if (std.mem.eql(u8, x, s.project_id)) {
            dup = true;
        };
        if (!dup and n < seen.len) {
            seen[n] = s.project_id;
            n += 1;
        }
    }
    return n;
}

fn pluralS(n: u32) []const u8 {
    return if (n == 1) "" else "s";
}

// ─── stat cards ───────────────────────────────────────────────────────────

fn drawStatCards(
    body: vaxis.Window,
    x: u16,
    y: u16,
    card_w: u16,
    p: theme.Palette,
    d: DashboardData,
) void {
    drawStatCard(body, x + 0 * (card_w + 2), y, card_w, p, "Active agents", d.active_agents, null);
    drawStatCard(body, x + 1 * (card_w + 2), y, card_w, p, "Sessions today", d.sessions_today, d.sessions_today_delta);
    drawStatCardText(body, x + 2 * (card_w + 2), y, card_w, p, "Tokens", tokensFormat(d.tokens_total));
    drawStatCardText(body, x + 3 * (card_w + 2), y, card_w, p, "Avg cost", d.avg_cost_text);
}

fn drawStatCard(body: vaxis.Window, x: u16, y: u16, w: u16, p: theme.Palette, label: []const u8, value: u32, delta: ?i32) void {
    const h: u16 = 5;
    if (x + w > body.width or y + h > body.height) return;
    const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(y), .width = w, .height = h });
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, p.border, p.surface);

    const lbl = [_]vaxis.Segment{
        .{ .text = label, .style = .{ .fg = p.dim, .bg = p.surface } },
    };
    widgets.printLeft(card, 1, 2, &lbl);

    var buf: [32]u8 = undefined;
    const val = std.fmt.bufPrint(&buf, "{d}", .{value}) catch "?";
    const val_seg = [_]vaxis.Segment{
        .{ .text = val, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(card, 2, 2, &val_seg);

    if (delta) |dv| {
        var dbuf: [16]u8 = undefined;
        const txt = if (dv >= 0)
            std.fmt.bufPrint(&dbuf, "+{d}", .{dv}) catch "+?"
        else
            std.fmt.bufPrint(&dbuf, "{d}", .{dv}) catch "?";
        const col: u16 = @intCast(2 + val.len + 1);
        const seg = [_]vaxis.Segment{
            .{ .text = txt, .style = .{ .fg = p.diff_add, .bg = p.surface } },
        };
        widgets.printLeft(card, 2, col, &seg);
    }
}

fn drawStatCardText(body: vaxis.Window, x: u16, y: u16, w: u16, p: theme.Palette, label: []const u8, value: []const u8) void {
    const h: u16 = 5;
    if (x + w > body.width or y + h > body.height) return;
    const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(y), .width = w, .height = h });
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, p.border, p.surface);

    const lbl = [_]vaxis.Segment{
        .{ .text = label, .style = .{ .fg = p.dim, .bg = p.surface } },
    };
    widgets.printLeft(card, 1, 2, &lbl);
    const val = [_]vaxis.Segment{
        .{ .text = value, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(card, 2, 2, &val);
}

fn tokensFormat(n: u64) []const u8 {
    // Static buffer is ok here — called during draw only, and we pass the
    // returned slice straight to vaxis.print without crossing frames.
    const S = struct {
        var buf: [16]u8 = undefined;
    };
    if (n >= 1_000_000) {
        return std.fmt.bufPrint(&S.buf, "{d:.1}M", .{@as(f64, @floatFromInt(n)) / 1_000_000.0}) catch "?";
    }
    if (n >= 1_000) {
        return std.fmt.bufPrint(&S.buf, "{d}k", .{n / 1_000}) catch "?";
    }
    return std.fmt.bufPrint(&S.buf, "{d}", .{n}) catch "?";
}

// ─── active sessions ──────────────────────────────────────────────────────

fn drawActiveSessions(body: vaxis.Window, x: u16, y_in: u16, w: u16, p: theme.Palette, d: DashboardData) !u16 {
    var y = y_in;

    // Header row: "Active sessions" … "View all →"
    const title = [_]vaxis.Segment{
        .{ .text = "Active sessions", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, y, x, &title);
    const view = [_]vaxis.Segment{
        .{ .text = "View all → ", .style = .{ .fg = p.muted, .bg = p.bg } },
    };
    const view_w: u16 = @intCast("View all → ".len);
    const vx: u16 = if (w > view_w) x + w - view_w else x;
    widgets.printLeft(body, y, vx, &view);
    y += 2;

    // Card: list of rows.
    var running: std.ArrayList(state.Session) = .empty;
    defer running.deinit(std.heap.page_allocator);
    for (d.sessions) |s| {
        if (s.status == .running) try running.append(std.heap.page_allocator, s);
    }

    const list_h: u16 = @intCast(@min(@as(usize, 6), running.items.len * 2 + 1));
    if (list_h == 0) return y;

    const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(y), .width = w, .height = list_h });
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, p.border, p.surface);

    var row: u16 = 1;
    for (running.items) |s| {
        if (row >= list_h - 1) break;
        drawSessionRow(card, row, w, p, s);
        row += 2;
    }

    return y + list_h;
}

fn drawSessionRow(card: vaxis.Window, row: u16, w: u16, p: theme.Palette, s: state.Session) void {
    // Project · model · status text ........... progress bar  runtime
    const dot_color = if (s.status == .running) p.live else p.warn;

    const segs = [_]vaxis.Segment{
        .{ .text = "● ", .style = .{ .fg = dot_color, .bg = p.surface } },
        .{ .text = s.project_id, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
        .{ .text = "  ", .style = .{ .bg = p.surface } },
        .{ .text = s.model, .style = .{ .fg = p.muted, .bg = p.surface } },
        .{ .text = "  ", .style = .{ .bg = p.surface } },
        .{ .text = s.status_text, .style = .{ .fg = p.dim, .bg = p.surface } },
    };
    widgets.printLeft(card, row, 2, &segs);

    // Runtime text + progress bar on the right.
    var rbuf: [16]u8 = undefined;
    const run_text = runtimeLabel(&rbuf, s);
    const run_w: u16 = @intCast(run_text.len);
    const bar_w: u16 = 10;
    const right_pad: u16 = 2;
    const total_right: u16 = bar_w + 2 + run_w + right_pad;
    if (w > total_right) {
        const bar_col: u16 = w - total_right;
        widgets.progressBar(card, bar_col, row, bar_w, s.progress, p.live, p.border, p.surface);
        const run_seg = [_]vaxis.Segment{
            .{ .text = run_text, .style = .{ .fg = p.dim, .bg = p.surface } },
        };
        widgets.printLeft(card, row, bar_col + bar_w + 2, &run_seg);
    }
}

fn runtimeLabel(buf: []u8, s: state.Session) []const u8 {
    const now = std.time.milliTimestamp();
    const ms_elapsed = @max(now - s.started_at_ms, 0);
    const min_ms: i64 = 60 * 1000;
    const hour_ms: i64 = 60 * min_ms;
    if (ms_elapsed < hour_ms) {
        return std.fmt.bufPrint(buf, "{d}m", .{@divFloor(ms_elapsed, min_ms)}) catch "?";
    }
    const hours = @divFloor(ms_elapsed, hour_ms);
    const mins = @divFloor(@rem(ms_elapsed, hour_ms), min_ms);
    return std.fmt.bufPrint(buf, "{d}h {d}m", .{ hours, mins }) catch "?";
}

// ─── lower row ────────────────────────────────────────────────────────────

fn drawLowerRow(a: std.mem.Allocator, body: vaxis.Window, x: u16, y_in: u16, w: u16, p: theme.Palette, d: DashboardData) !void {
    _ = a;
    const col_w: u16 = (w - 2) / 2;

    // Left column: Recent projects
    const left_title = [_]vaxis.Segment{
        .{ .text = "Recent projects", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, y_in, x, &left_title);

    // Right column: Suggested actions
    const right_x: u16 = x + col_w + 2;
    const right_title = [_]vaxis.Segment{
        .{ .text = "Suggested actions", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, y_in, right_x, &right_title);

    const start_y: u16 = y_in + 2;
    drawProjectCards(body, x, start_y, col_w, p, d);
    drawSuggestedActions(body, right_x, start_y, col_w, p);
}

fn drawProjectCards(body: vaxis.Window, x: u16, y: u16, w: u16, p: theme.Palette, d: DashboardData) void {
    // 2x2 grid, each ~4 rows tall with a 1-cell gap.
    const card_w: u16 = if (w >= 2) (w - 2) / 2 else w;
    const card_h: u16 = 4;
    const limit: usize = @min(@as(usize, 4), d.projects.len);
    for (d.projects[0..limit], 0..) |proj, i| {
        const ci: u16 = @intCast(i % 2);
        const ri: u16 = @intCast(i / 2);
        const cx = x + ci * (card_w + 2);
        const cy = y + ri * (card_h + 1);
        if (cx + card_w > body.width or cy + card_h > body.height) continue;
        drawProjectCard(body, cx, cy, card_w, card_h, p, proj);
    }
}

fn drawProjectCard(body: vaxis.Window, x: u16, y: u16, w: u16, h: u16, p: theme.Palette, proj: state.Project) void {
    const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(y), .width = w, .height = h });
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, p.border, p.surface);

    const dot_color = switch (proj.status) {
        .active => p.live,
        .idle => p.inactive,
        .archived => p.inactive,
    };
    const title = [_]vaxis.Segment{
        .{ .text = "● ", .style = .{ .fg = dot_color, .bg = p.surface } },
        .{ .text = proj.name, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(card, 1, 2, &title);

    var buf: [32]u8 = undefined;
    const status_text = switch (proj.status) {
        .active => std.fmt.bufPrint(&buf, "{d} active", .{proj.active_sessions}) catch "active",
        .idle => "idle",
        .archived => "archived",
    };
    const status = [_]vaxis.Segment{
        .{ .text = status_text, .style = .{ .fg = p.dim, .bg = p.surface } },
    };
    widgets.printLeft(card, 2, 2, &status);
}

// ─── tests ────────────────────────────────────────────────────────────────

test "greetingFor returns expected labels" {
    try std.testing.expect(std.mem.eql(u8, greetingFor(3 * 3600), "night"));
    try std.testing.expect(std.mem.eql(u8, greetingFor(9 * 3600), "morning"));
    try std.testing.expect(std.mem.eql(u8, greetingFor(14 * 3600), "afternoon"));
    try std.testing.expect(std.mem.eql(u8, greetingFor(20 * 3600), "evening"));
}

test "initialsOf picks letters per word boundary" {
    const a = std.testing.allocator;
    {
        const v = try initialsOf(a, "valentin");
        defer a.free(v);
        try std.testing.expect(std.mem.eql(u8, v, "V"));
    }
    {
        const v = try initialsOf(a, "valentin dosimont");
        defer a.free(v);
        try std.testing.expect(std.mem.eql(u8, v, "VD"));
    }
    {
        const v = try initialsOf(a, "");
        defer a.free(v);
        try std.testing.expect(std.mem.eql(u8, v, "?"));
    }
}

fn drawSuggestedActions(body: vaxis.Window, x: u16, y: u16, w: u16, p: theme.Palette) void {
    const actions = [_]struct { icon: []const u8, title: []const u8, sub: []const u8 }{
        .{ .icon = "↺", .title = "Resume archived: pencil", .sub = "Continue last session from 2d ago" },
        .{ .icon = "◐", .title = "Start daily review", .sub = "Summarize today across 3 agents" },
        .{ .icon = "↗", .title = "Open Linear backlog", .sub = "7 tickets waiting in triage" },
    };
    const row_h: u16 = 3;
    for (actions, 0..) |act, i| {
        const ay: u16 = y + @as(u16, @intCast(i)) * row_h;
        if (ay + row_h > body.height) break;
        const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(ay), .width = w, .height = row_h - 1 });
        widgets.fillBg(card, p.surface);
        widgets.roundedBorder(card, p.border, p.surface);

        const icon = [_]vaxis.Segment{
            .{ .text = act.icon, .style = .{ .fg = p.muted, .bg = p.surface } },
            .{ .text = "  ", .style = .{ .bg = p.surface } },
            .{ .text = act.title, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
        };
        widgets.printLeft(card, 0, 2, &icon);
        if (card.height > 1) {
            const sub = [_]vaxis.Segment{
                .{ .text = act.sub, .style = .{ .fg = p.dim, .bg = p.surface } },
            };
            widgets.printLeft(card, 1, 5, &sub);
        }
    }
}
