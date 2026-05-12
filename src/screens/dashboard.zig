//! Port of the "Dashboard Dark" frame (V8R26). Stateless render function
//! — the caller owns the `DashboardData` lifetime (typically a per-frame
//! arena). Every string formatted for display goes on that arena too,
//! because vaxis cells store their grapheme as a *slice reference* into
//! the original `Segment.text`, not a copy. Stack-local `bufPrint`
//! buffers would be freed before `vx.render` paints and the terminal
//! would show garbage bytes. Don't reintroduce `bufPrint` here.

const std = @import("std");
const vaxis = @import("vaxis");
const theme = @import("../theme.zig");
const state = @import("../state.zig");
const widgets = @import("../widgets.zig");

pub const DashboardData = struct {
    greeting: []const u8,
    user_display: []const u8,
    user_initials: []const u8,
    active_agents: u32,
    sessions_today: u32,
    sessions_today_delta: i32,
    tokens_total: u64,
    avg_cost_text: []const u8,
    projects: []const state.Project,
    sessions: []const state.Session,
    connection_host: []const u8,
    spend_today_text: []const u8,
    uptime_text: []const u8,
};

pub fn compute(
    a: std.mem.Allocator,
    sp: state.StateProvider,
    user_display: []const u8,
    user_initials: []const u8,
) !DashboardData {
    const projects = try sp.listProjects(a);
    const sessions = try sp.listSessions(a, null);

    var active: u32 = 0;
    var today: u32 = 0;
    var tokens: u64 = 0;
    const now_ms = milliTimestamp();
    const day_ms: i64 = 24 * 60 * 60 * 1000;
    for (sessions) |s| {
        if (s.status == .running) active += 1;
        if (now_ms - s.started_at_ms < day_ms) today += 1;
        tokens +|= s.tokens;
    }

    return .{
        .greeting = greetingFor(@divTrunc(milliTimestamp(), 1000)),
        .user_display = user_display,
        .user_initials = user_initials,
        .active_agents = active,
        .sessions_today = today,
        .sessions_today_delta = @intCast(@min(@as(i32, @intCast(today)), 3)),
        .tokens_total = tokens,
        .avg_cost_text = "8m",
        .projects = projects,
        .sessions = sessions,
        .connection_host = "anthropic.com",
        .spend_today_text = "$2.40 today",
        .uptime_text = "uptime 4d 12h",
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

pub fn initialsOf(a: std.mem.Allocator, name: []const u8) ![]const u8 {
    if (name.len == 0) return a.dupe(u8, "?");

    // Prefer first letter of each whitespace/hyphen/underscore-separated word.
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

    // If the name is a single word, fall back to the first two characters
    // so "valentin" → "VA" instead of a lonely "V".
    if (i < 2 and name.len >= 2) {
        out[0] = std.ascii.toUpper(name[0]);
        out[1] = std.ascii.toUpper(name[1]);
        return a.dupe(u8, out[0..2]);
    }

    return a.dupe(u8, out[0..i]);
}

pub fn render(
    allocator: std.mem.Allocator,
    root: vaxis.Window,
    cfg: anytype,
    p: theme.Palette,
    d: DashboardData,
    selected_idx: u32,
) !void {
    widgets.fillBg(root, p.bg);

    const top_h: u16 = if (root.height >= 16) 3 else 2;
    const foot_h: u16 = if (root.height >= 18) 2 else 1;

    const topbar = root.child(.{ .height = top_h });
    try drawTopbar(allocator, topbar, p, d);

    const foot_y: i17 = if (root.height > foot_h) @intCast(root.height - foot_h) else 0;
    const footer = root.child(.{ .y_off = foot_y, .height = foot_h });
    try drawFooter(allocator, footer, p, cfg, d);

    const reserved = top_h + foot_h;
    const body_h: u16 = if (root.height > reserved) root.height - reserved else 0;
    const body = root.child(.{ .y_off = @intCast(top_h), .height = body_h });
    try drawBody(allocator, body, p, d, selected_idx);
}

// ─── topbar ───────────────────────────────────────────────────────────────

fn drawTopbar(a: std.mem.Allocator, bar: vaxis.Window, p: theme.Palette, d: DashboardData) !void {
    widgets.fillBg(bar, p.bg);
    if (bar.height == 0) return;

    const row: u16 = if (bar.height > 1) 1 else 0;

    const left = [_]vaxis.Segment{
        widgets.dotSegment(p.text, p.bg),
        .{ .text = "atelier", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
        .{ .text = " / agents", .style = .{ .fg = p.label, .bg = p.bg } },
        .{ .text = "   │   ", .style = .{ .fg = p.border, .bg = p.bg } },
        .{ .text = "Workspace", .style = .{ .fg = p.muted, .bg = p.bg } },
        .{ .text = " / ", .style = .{ .fg = p.inactive, .bg = p.bg } },
        .{ .text = "All projects", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(bar, row, 3, &left);

    const active_text = try std.fmt.allocPrint(a, "{d} active", .{d.active_agents});
    const spend = try splitSpendText(a, d.spend_today_text);

    const right = [_]vaxis.Segment{
        .{ .text = " ", .style = .{ .bg = p.surface } },
        widgets.dotSegment(p.live, p.surface),
        .{ .text = active_text, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = spend.amount, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
        .{ .text = " ", .style = .{ .bg = p.surface } },
        .{ .text = spend.label, .style = .{ .fg = p.muted, .bg = p.surface } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = d.uptime_text, .style = .{ .fg = p.muted, .bg = p.surface } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = " ", .style = .{ .bg = p.text } },
        .{ .text = d.user_initials, .style = .{ .fg = p.bg, .bg = p.text, .bold = true } },
        .{ .text = " ", .style = .{ .bg = p.text } },
    };
    var right_w: u16 = 0;
    for (right) |seg| right_w +|= @intCast(seg.text.len);
    widgets.printRight(bar, row, right_w + 3, &right);

    widgets.hline(bar, bar.height - 1, p.border, p.bg);
}

const SpendParts = struct { amount: []const u8, label: []const u8 };

fn splitSpendText(a: std.mem.Allocator, text: []const u8) !SpendParts {
    if (std.mem.indexOfScalar(u8, text, ' ')) |idx| {
        return .{
            .amount = try a.dupe(u8, text[0..idx]),
            .label = try a.dupe(u8, text[idx + 1 ..]),
        };
    }
    return .{ .amount = text, .label = "" };
}

// ─── footer ───────────────────────────────────────────────────────────────

fn drawFooter(
    _: std.mem.Allocator,
    foot: vaxis.Window,
    p: theme.Palette,
    cfg: anytype,
    d: DashboardData,
) !void {
    widgets.fillBg(foot, p.bg);
    if (foot.height == 0) return;
    widgets.hline(foot, 0, p.border, p.bg);

    // Prefer dashboard-scope bindings (e.g. single-key "n") over the
    // global ones (e.g. "ctrl+n") so the footer advertises what actually
    // works on this screen.
    const ns = firstDisplayScoped(cfg, "new_session") orelse "n";
    const cp = firstDisplayScoped(cfg, "command_palette") orelse "/";
    const st = firstDisplayScoped(cfg, "open_settings") orelse "s";
    const help = firstDisplay(cfg.global, "help") orelse "?";
    const row: u16 = if (foot.height > 1) 1 else 0;

    var x: u16 = 3;
    x = drawKeyHint(foot, row, x, p, ns, "new session");
    x = drawKeyHint(foot, row, x + 2, p, cp, "command palette");
    x = drawKeyHint(foot, row, x + 2, p, st, "settings");
    _ = drawKeyHint(foot, row, x + 2, p, help, "help");

    const right = [_]vaxis.Segment{
        widgets.dotSegment(p.live, p.bg),
        .{ .text = "connected  ", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
        .{ .text = d.connection_host, .style = .{ .fg = p.label, .bg = p.bg } },
    };
    const right_w: u16 = @intCast(2 + "connected  ".len + d.connection_host.len);
    widgets.printRight(foot, row, right_w + 3, &right);
}

fn drawKeyHint(win: vaxis.Window, row: u16, x: u16, p: theme.Palette, key: []const u8, label: []const u8) u16 {
    if (x >= win.width) return x;
    const segs = [_]vaxis.Segment{
        .{ .text = " ", .style = .{ .bg = p.surface_select } },
        .{ .text = key, .style = .{ .fg = p.text, .bg = p.surface_select, .bold = true } },
        .{ .text = " ", .style = .{ .bg = p.surface_select } },
        .{ .text = " ", .style = .{ .bg = p.bg } },
        .{ .text = label, .style = .{ .fg = p.muted, .bg = p.bg } },
    };
    widgets.printLeft(win, row, x, &segs);
    return x + @as(u16, @intCast(key.len + label.len + 4));
}

fn firstDisplay(bindings: anytype, name: []const u8) ?[]const u8 {
    for (bindings) |b| {
        if (std.mem.eql(u8, @tagName(b.action), name)) return b.display;
    }
    return null;
}

fn firstDisplayScoped(cfg: anytype, name: []const u8) ?[]const u8 {
    if (firstDisplay(cfg.dashboard, name)) |s| return s;
    return firstDisplay(cfg.global, name);
}

// ─── body ─────────────────────────────────────────────────────────────────

fn drawBody(a: std.mem.Allocator, body: vaxis.Window, p: theme.Palette, d: DashboardData, selected_idx: u32) !void {
    widgets.fillBg(body, p.bg);

    const layout = computeBodyLayout(body.width, body.height);
    if (layout.inner_w == 0 or body.height == 0) return;

    const overview = [_]vaxis.Segment{
        .{ .text = "OVERVIEW", .style = .{ .fg = p.label, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, layout.hero_y, layout.inner_x, &overview);

    const greet_text = try std.fmt.allocPrint(a, "Good {s}, {s}", .{ d.greeting, d.user_display });
    const greet = [_]vaxis.Segment{
        .{ .text = greet_text, .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, layout.hero_y + 2, layout.inner_x, &greet);

    const running = countRunning(d.sessions);
    const proj_count = countActiveProjects(d.sessions);
    const sub_text = try std.fmt.allocPrint(a, "You have {d} agent{s} running across {d} project{s}.", .{
        running, pluralS(running), proj_count, pluralS(proj_count),
    });
    const sub = [_]vaxis.Segment{
        .{ .text = sub_text, .style = .{ .fg = p.muted, .bg = p.bg } },
    };
    widgets.printLeft(body, layout.hero_y + 4, layout.inner_x, &sub);

    if (layout.stats_h > 0) {
        try drawStatCards(a, body, layout.inner_x, layout.stats_y, layout.stat_w, layout.stats_h, p, d);
    }

    if (layout.active_h > 0) {
        try drawActiveSessions(a, body, layout.inner_x, layout.active_y, layout.inner_w, layout.active_h, p, d, selected_idx);
    }

    if (layout.lower_h > 0) {
        try drawLowerRow(a, body, layout.inner_x, layout.lower_y, layout.inner_w, layout.lower_h, p, d);
    }
}

const BodyLayout = struct {
    inner_x: u16,
    inner_w: u16,
    hero_y: u16,
    hero_h: u16,
    stats_y: u16,
    stats_h: u16,
    stat_w: u16,
    active_y: u16,
    active_h: u16,
    lower_y: u16,
    lower_h: u16,
};

fn computeBodyLayout(width: u16, height: u16) BodyLayout {
    const pad_x: u16 = if (width >= 120) 5 else 3;
    const inner_x: u16 = if (width > pad_x) pad_x else 0;
    const inner_w: u16 = if (width > pad_x * 2) width - pad_x * 2 else width;
    const top_pad: u16 = if (height >= 32) 3 else 1;
    const gap: u16 = if (height >= 36) 2 else 1;
    const hero_h: u16 = if (height >= 34) 6 else 5;
    const stats_h: u16 = if (height >= 30) 7 else 5;
    const min_active_h: u16 = if (height >= 32) 9 else 7;
    const desired_active_h: u16 = if (height >= 42) 14 else if (height >= 34) 12 else min_active_h;
    const reserved_before_active = top_pad + hero_h + gap + stats_h + gap;
    const min_lower_h: u16 = if (height >= 34) 9 else 6;
    const active_h: u16 = blk: {
        if (height <= reserved_before_active + min_lower_h) break :blk min_active_h;
        const available = height - reserved_before_active - min_lower_h;
        break :blk @min(desired_active_h, @max(min_active_h, available));
    };
    const stats_y = top_pad + hero_h + gap;
    const active_y = stats_y + stats_h + gap;
    const lower_y = active_y + active_h + gap;
    const lower_h: u16 = if (height > lower_y) height - lower_y else 0;
    const stat_w: u16 = if (inner_w >= 4 * 18 + 3 * 2) (inner_w - 3 * 2) / 4 else inner_w / 4;

    return .{
        .inner_x = inner_x,
        .inner_w = inner_w,
        .hero_y = top_pad,
        .hero_h = hero_h,
        .stats_y = stats_y,
        .stats_h = if (height > stats_y) @min(stats_h, height - stats_y) else 0,
        .stat_w = stat_w,
        .active_y = active_y,
        .active_h = if (height > active_y) @min(active_h, height - active_y) else 0,
        .lower_y = lower_y,
        .lower_h = lower_h,
    };
}

pub fn countRunning(sessions: []const state.Session) u32 {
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
    a: std.mem.Allocator,
    body: vaxis.Window,
    x: u16,
    y: u16,
    card_w: u16,
    card_h: u16,
    p: theme.Palette,
    d: DashboardData,
) !void {
    const val_active = try std.fmt.allocPrint(a, "{d}", .{d.active_agents});
    try drawStatCard(a, body, x + 0 * (card_w + 2), y, card_w, card_h, p, "Active agents", val_active, null);

    const val_today = try std.fmt.allocPrint(a, "{d}", .{d.sessions_today});
    try drawStatCard(a, body, x + 1 * (card_w + 2), y, card_w, card_h, p, "Sessions today", val_today, d.sessions_today_delta);

    const val_tokens = try tokensFormat(a, d.tokens_total);
    try drawStatCard(a, body, x + 2 * (card_w + 2), y, card_w, card_h, p, "Tokens", val_tokens, null);

    try drawStatCard(a, body, x + 3 * (card_w + 2), y, card_w, card_h, p, "Avg task", d.avg_cost_text, -12);
}

fn drawStatCard(
    a: std.mem.Allocator,
    body: vaxis.Window,
    x: u16,
    y: u16,
    w: u16,
    h_in: u16,
    p: theme.Palette,
    label: []const u8,
    value: []const u8,
    delta: ?i32,
) !void {
    const max_h: u16 = if (body.height >= y + 7) 7 else 5;
    const h: u16 = @min(h_in, max_h);
    if (x + w > body.width or y + h > body.height) return;
    const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(y), .width = w, .height = h });
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, p.border, p.surface);

    const lbl = [_]vaxis.Segment{
        .{ .text = label, .style = .{ .fg = p.dim, .bg = p.surface } },
    };
    widgets.printLeft(card, 1, 2, &lbl);

    // Delta in top-right, aligned with the label row.
    if (delta) |dv| {
        const txt = if (dv >= 0)
            try std.fmt.allocPrint(a, "+{d}", .{dv})
        else
            try std.fmt.allocPrint(a, "{d}", .{dv});
        const fg = if (dv >= 0) p.diff_add else p.warn;
        const seg = [_]vaxis.Segment{
            .{ .text = txt, .style = .{ .fg = fg, .bg = p.surface, .bold = true } },
        };
        const tw: u16 = @intCast(txt.len);
        if (card.width > tw + 2) {
            widgets.printLeft(card, 1, card.width - 2 - tw, &seg);
        }
    }

    const val_seg = [_]vaxis.Segment{
        .{ .text = value, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(card, 2, 2, &val_seg);

    if (card.height >= 6 and card.width >= 14) {
        drawSparkline(card, 2, card.height - 2, card.width -| 4, p);
    }
}

fn drawSparkline(card: vaxis.Window, x: u16, y: u16, w: u16, p: theme.Palette) void {
    const heights = [_]u16{ 1, 1, 2, 1, 2, 2, 3, 2, 3 };
    var i: u16 = 0;
    const max_bars: u16 = @min(@as(u16, @intCast(heights.len)), w / 2);
    while (i < max_bars) : (i += 1) {
        const h = heights[i];
        const color = if (i + 2 >= max_bars) p.text else if (i + 4 >= max_bars) p.muted else p.label;
        var j: u16 = 0;
        while (j < h and y >= j and y - j > 2) : (j += 1) {
            card.writeCell(x + i * 2, y - j, .{
                .char = .{ .grapheme = "│", .width = 1 },
                .style = .{ .fg = color, .bg = p.surface },
            });
        }
    }
}

fn tokensFormat(a: std.mem.Allocator, n: u64) ![]const u8 {
    if (n >= 1_000_000) {
        return std.fmt.allocPrint(a, "{d:.1}M", .{@as(f64, @floatFromInt(n)) / 1_000_000.0});
    }
    if (n >= 1_000) {
        return std.fmt.allocPrint(a, "{d}k", .{n / 1_000});
    }
    return std.fmt.allocPrint(a, "{d}", .{n});
}

// ─── active sessions ──────────────────────────────────────────────────────

fn drawActiveSessions(a: std.mem.Allocator, body: vaxis.Window, x: u16, y: u16, w: u16, h: u16, p: theme.Palette, d: DashboardData, selected_idx: u32) !void {
    if (h < 4 or y >= body.height) return;
    const title = [_]vaxis.Segment{
        .{ .text = "Active sessions", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = try std.fmt.allocPrint(a, "{d}", .{countRunning(d.sessions)}), .style = .{ .fg = p.label, .bg = p.bg } },
    };
    widgets.printLeft(body, y, x, &title);
    const view = [_]vaxis.Segment{
        .{ .text = "View all → ", .style = .{ .fg = p.muted, .bg = p.bg } },
    };
    const view_w: u16 = @intCast("View all → ".len);
    const vx: u16 = if (w > view_w) x + w - view_w else x;
    widgets.printLeft(body, y, vx, &view);

    // Filter running sessions onto the arena (no page_allocator leak).
    var running: std.ArrayList(state.Session) = .empty;
    for (d.sessions) |s| {
        if (s.status == .running) try running.append(a, s);
    }
    if (running.items.len == 0) return;

    const card_y = y + 2;
    const max_card_h: u16 = if (body.height > card_y) body.height - card_y else 0;
    const list_h: u16 = @min(h - 2, max_card_h);
    if (list_h < 4) return;

    const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(card_y), .width = w, .height = list_h });
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, p.border, p.surface);

    const visible_cap: usize = if (list_h > 3) (list_h - 2) / 2 else 0;
    if (visible_cap == 0) return;
    const selected_usize: usize = @min(@as(usize, @intCast(selected_idx)), running.items.len - 1);
    const start_idx: usize = if (selected_usize >= visible_cap) selected_usize + 1 - visible_cap else 0;

    var row: u16 = 1;
    var idx: usize = start_idx;
    while (idx < running.items.len and idx < start_idx + visible_cap) : (idx += 1) {
        if (row + 1 >= list_h) break;
        try drawSessionRow(a, card, row, p, running.items[idx], idx == selected_usize);
        row += 2;
    }
}

fn drawSessionRow(a: std.mem.Allocator, card: vaxis.Window, row: u16, p: theme.Palette, s: state.Session, selected: bool) !void {
    const dot_color = if (s.status == .running) p.live else p.warn;
    const bg = if (selected) p.surface_select else p.surface;

    // Repaint the row with the selection background so the highlight runs edge
    // to edge, not just behind the text.
    if (selected and row < card.height) {
        fillRowInterior(card, row, bg);
        if (row + 1 < card.height) fillRowInterior(card, row + 1, bg);
    }

    // A subtle left gutter marker on the selected row.
    const marker: []const u8 = if (selected) "›" else " ";
    const marker_seg = [_]vaxis.Segment{
        .{ .text = marker, .style = .{ .fg = p.text, .bg = bg, .bold = true } },
    };
    widgets.printLeft(card, row, 1, &marker_seg);

    const run_text = try runtimeLabel(a, s);
    const right_status = if (s.progress >= 0.75) "running" else if (s.progress < 0.3) "starting" else "running";

    const right_w: u16 = @min(@as(u16, 12), card.width -| 4);
    const right_x: u16 = if (card.width > right_w + 2) card.width - right_w - 2 else card.width;
    const content_x: u16 = 3;
    const content_w: u16 = if (right_x > content_x + 2) right_x - content_x - 2 else 0;
    const summary = try sessionSummary(a, s, content_w);
    const segs = [_]vaxis.Segment{
        .{ .text = "● ", .style = .{ .fg = dot_color, .bg = bg } },
        .{ .text = summary, .style = .{ .fg = p.text, .bg = bg, .bold = true } },
    };
    widgets.printLeft(card, row, content_x, &segs);

    const track_x: u16 = content_x + 4;
    const available_track = if (right_x > track_x + 3) right_x - track_x - 3 else 0;
    if (available_track > 0 and row + 1 < card.height) {
        drawSessionTrack(card, track_x, row + 1, available_track, s.progress, p, bg);
    }

    if (right_x < card.width) {
        const runtime = try clippedText(a, run_text, right_w);
        const status = try clippedText(a, right_status, right_w);
        const run_seg = [_]vaxis.Segment{
            .{ .text = runtime, .style = .{ .fg = p.text, .bg = bg, .bold = true } },
        };
        widgets.printLeft(card, row, right_x, &run_seg);
        if (row + 1 < card.height) {
            const status_seg = [_]vaxis.Segment{
                .{ .text = status, .style = .{ .fg = if (std.mem.eql(u8, right_status, "starting")) p.muted else p.label, .bg = bg } },
            };
            widgets.printLeft(card, row + 1, right_x, &status_seg);
        }
    }
}

fn fillRowInterior(win: vaxis.Window, row: u16, bg: theme.Color) void {
    if (row >= win.height) return;
    var cx: u16 = 1;
    while (cx + 1 < win.width) : (cx += 1) {
        win.writeCell(cx, row, .{
            .char = .{ .grapheme = " ", .width = 1 },
            .style = .{ .bg = bg },
        });
    }
}

fn sessionSummary(a: std.mem.Allocator, s: state.Session, max_width: u16) ![]const u8 {
    if (max_width == 0) return "";
    const text = try std.fmt.allocPrint(a, "{s}   {s}   {s}", .{ s.project_id, s.model, s.status_text });
    return clippedText(a, text, max_width);
}

fn clippedText(_: std.mem.Allocator, text: []const u8, max_width: u16) ![]const u8 {
    if (text.len <= max_width) return text;
    return text[0..max_width];
}

fn drawSessionTrack(card: vaxis.Window, x: u16, y: u16, w: u16, ratio: f32, p: theme.Palette, bg: theme.Color) void {
    if (w == 0 or y >= card.height) return;
    const clamped = @max(0.0, @min(1.0, ratio));
    const filled: u16 = @intFromFloat(@as(f32, @floatFromInt(w)) * clamped);
    var i: u16 = 0;
    while (i < w) : (i += 1) {
        const fg = if (i < filled) p.text else p.border;
        card.writeCell(x + i, y, .{
            .char = .{ .grapheme = "─", .width = 1 },
            .style = .{ .fg = fg, .bg = bg },
        });
    }
}

fn runtimeLabel(a: std.mem.Allocator, s: state.Session) ![]const u8 {
    const now = milliTimestamp();
    const ms_elapsed = @max(now - s.started_at_ms, 0);
    const min_ms: i64 = 60 * 1000;
    const hour_ms: i64 = 60 * min_ms;
    if (ms_elapsed < hour_ms) {
        return std.fmt.allocPrint(a, "{d}m", .{@divFloor(ms_elapsed, min_ms)});
    }
    const hours = @divFloor(ms_elapsed, hour_ms);
    const mins = @divFloor(@rem(ms_elapsed, hour_ms), min_ms);
    if (mins < 10) {
        return std.fmt.allocPrint(a, "{d}h0{d}", .{ hours, mins });
    }
    return std.fmt.allocPrint(a, "{d}h{d}", .{ hours, mins });
}

// ─── lower row ────────────────────────────────────────────────────────────

fn drawLowerRow(a: std.mem.Allocator, body: vaxis.Window, x: u16, y_in: u16, w: u16, h: u16, p: theme.Palette, d: DashboardData) !void {
    if (h < 4 or y_in >= body.height) return;
    const col_w: u16 = (w - 2) / 2;

    const left_title = [_]vaxis.Segment{
        .{ .text = "Recent projects", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, y_in, x, &left_title);

    const right_x: u16 = x + col_w + 2;
    const right_title = [_]vaxis.Segment{
        .{ .text = "Suggested actions", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, y_in, right_x, &right_title);
    const action_count = [_]vaxis.Segment{
        .{ .text = "3", .style = .{ .fg = p.label, .bg = p.bg } },
    };
    if (col_w > 3) widgets.printLeft(body, y_in, right_x + col_w - 2, &action_count);

    const start_y: u16 = y_in + 2;
    const content_h: u16 = h -| 2;
    try drawProjectCards(a, body, x, start_y, col_w, content_h, p, d);
    drawSuggestedActions(body, right_x, start_y, col_w, content_h, p);
}

fn drawProjectCards(a: std.mem.Allocator, body: vaxis.Window, x: u16, y: u16, w: u16, h: u16, p: theme.Palette, d: DashboardData) !void {
    const cols: u16 = if (w >= 56) 4 else 2;
    const gap: u16 = 1;
    const card_w: u16 = if (w > (cols - 1) * gap) (w - (cols - 1) * gap) / cols else w / cols;
    const card_h: u16 = if (h >= 5 and body.height >= y + 5) 5 else 4;
    const limit: usize = @min(@as(usize, 4), d.projects.len);
    for (d.projects[0..limit], 0..) |proj, i| {
        const ci: u16 = @intCast(i % cols);
        const ri: u16 = @intCast(i / cols);
        const cx = x + ci * (card_w + gap);
        const cy = y + ri * (card_h + 1);
        if (cx + card_w > body.width or cy + card_h > body.height) continue;
        try drawProjectCard(a, body, cx, cy, card_w, card_h, p, proj);
    }
}

fn drawProjectCard(a: std.mem.Allocator, body: vaxis.Window, x: u16, y: u16, w: u16, h: u16, p: theme.Palette, proj: state.Project) !void {
    const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(y), .width = w, .height = h });
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, p.border, p.surface);

    const dot_color = switch (proj.status) {
        .active => p.live,
        .idle => p.inactive,
        .archived => p.inactive,
    };
    const title = [_]vaxis.Segment{
        .{ .text = proj.name, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(card, 1, 2, &title);
    // Dot in the top-right corner of the card.
    if (card.width >= 3) {
        card.writeCell(card.width - 3, 1, .{
            .char = .{ .grapheme = "●", .width = 1 },
            .style = .{ .fg = dot_color, .bg = p.surface },
        });
    }

    const status_text = switch (proj.status) {
        .active => try std.fmt.allocPrint(a, "{d} active", .{proj.active_sessions}),
        .idle => "idle",
        .archived => "archived",
    };
    const status = [_]vaxis.Segment{
        .{ .text = status_text, .style = .{ .fg = p.dim, .bg = p.surface } },
    };
    widgets.printLeft(card, 2, 2, &status);

    if (h > 4) {
        const touched_text = try relativeTouchedLabel(a, proj.touched_at_ms);
        const touched = [_]vaxis.Segment{
            .{ .text = touched_text, .style = .{ .fg = p.label, .bg = p.surface } },
        };
        widgets.printLeft(card, 3, 2, &touched);
    }
}

fn relativeTouchedLabel(a: std.mem.Allocator, touched_at_ms: i64) ![]const u8 {
    const delta_ms = @max(milliTimestamp() - touched_at_ms, 0);
    const min_ms: i64 = 60 * 1000;
    const hour_ms: i64 = 60 * min_ms;
    const day_ms: i64 = 24 * hour_ms;
    if (delta_ms < hour_ms) {
        return std.fmt.allocPrint(a, "touched {d}m ago", .{@max(@divFloor(delta_ms, min_ms), 1)});
    }
    if (delta_ms < day_ms) {
        return std.fmt.allocPrint(a, "touched {d}h ago", .{@divFloor(delta_ms, hour_ms)});
    }
    return std.fmt.allocPrint(a, "touched {d}d ago", .{@divFloor(delta_ms, day_ms)});
}

fn drawSuggestedActions(body: vaxis.Window, x: u16, y: u16, w: u16, h: u16, p: theme.Palette) void {
    const actions = [_]struct { icon: []const u8, title: []const u8, sub: []const u8 }{
        .{ .icon = "↺", .title = "Resume archived: pencil", .sub = "Continue last session from 2d ago" },
        .{ .icon = "◐", .title = "Start daily review", .sub = "Summarize today across 3 agents" },
        .{ .icon = "↗", .title = "Open Linear backlog", .sub = "7 tickets waiting in triage" },
    };
    const row_h: u16 = if (h >= 11 and body.height >= y + 11) 4 else 3;
    for (actions, 0..) |act, i| {
        const ay: u16 = y + @as(u16, @intCast(i)) * row_h;
        if (ay + row_h > body.height or ay + row_h > y + h) break;
        const card_h: u16 = if (row_h > 3) row_h - 1 else row_h;
        const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(ay), .width = w, .height = card_h });
        widgets.fillBg(card, p.surface);
        widgets.roundedBorder(card, p.border, p.surface);

        const icon_w: u16 = 4;
        if (card.width > icon_w + 2 and card.height > 1) {
            const icon_box = card.child(.{ .x_off = 2, .y_off = 1, .width = icon_w, .height = 1 });
            widgets.fillBg(icon_box, p.surface_select);
            const icon_seg = [_]vaxis.Segment{
                .{ .text = act.icon, .style = .{ .fg = p.muted, .bg = p.surface_select } },
            };
            widgets.printLeft(icon_box, 0, 1, &icon_seg);
        }

        const icon = [_]vaxis.Segment{
            .{ .text = act.title, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
        };
        widgets.printLeft(card, 1, 8, &icon);
        if (card.height > 1) {
            const sub = [_]vaxis.Segment{
                .{ .text = act.sub, .style = .{ .fg = p.dim, .bg = p.surface } },
            };
            widgets.printLeft(card, 2, 8, &sub);
        }
        if (card.width > 4) {
            const arrow = [_]vaxis.Segment{
                .{ .text = "→", .style = .{ .fg = p.label, .bg = p.surface } },
            };
            widgets.printLeft(card, 1, card.width - 3, &arrow);
        }
    }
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

test "initialsOf falls back to first two chars when single word" {
    const a = std.testing.allocator;
    const v = try initialsOf(a, "valentindosimont");
    defer a.free(v);
    try std.testing.expect(std.mem.eql(u8, v, "VA"));
}

test "splitSpendText separates amount and label" {
    const a = std.testing.allocator;
    const parts = try splitSpendText(a, "$2.40 today");
    defer a.free(parts.amount);
    defer a.free(parts.label);
    try std.testing.expectEqualStrings("$2.40", parts.amount);
    try std.testing.expectEqualStrings("today", parts.label);
}

test "computeBodyLayout keeps dashboard sections ordered on tall terminals" {
    const layout = computeBodyLayout(240, 43);
    try std.testing.expect(layout.hero_y + layout.hero_h <= layout.stats_y);
    try std.testing.expect(layout.stats_y + layout.stats_h <= layout.active_y);
    try std.testing.expect(layout.active_y + layout.active_h <= layout.lower_y);
    try std.testing.expect(layout.lower_y + layout.lower_h <= 43);
    try std.testing.expect(layout.active_h >= 14);
    try std.testing.expect(layout.lower_h >= 7);
}

test "computeBodyLayout stays bounded on short terminals" {
    const layout = computeBodyLayout(100, 24);
    try std.testing.expect(layout.stats_y + layout.stats_h <= 24);
    try std.testing.expect(layout.active_y <= 24);
    try std.testing.expect(layout.lower_y >= layout.active_y);
    try std.testing.expect(layout.lower_y + layout.lower_h <= 24);
}

test "clippedText truncates without exceeding target width" {
    const clipped = try clippedText(std.testing.allocator, "abcdef", 3);
    try std.testing.expectEqualStrings("abc", clipped);
    const whole = try clippedText(std.testing.allocator, "abc", 8);
    try std.testing.expectEqualStrings("abc", whole);
}

test "runtimeLabel uses compact hour format" {
    const a = std.testing.allocator;
    const now = milliTimestamp();
    const s: state.Session = .{
        .id = "s",
        .project_id = "sqlv",
        .title = "session",
        .model = "opus-4.6",
        .backend = "claude",
        .branch = "main",
        .status = .running,
        .status_text = "running",
        .progress = 0.5,
        .started_at_ms = now - (2 * 60 * 60 * 1000) - (9 * 60 * 1000) - (30 * 1000),
        .updated_at_ms = now,
        .tokens = 0,
        .log = &.{},
    };
    const label = try runtimeLabel(a, s);
    defer a.free(label);
    try std.testing.expectEqualStrings("2h09", label);
}

test "relativeTouchedLabel uses compact units" {
    const a = std.testing.allocator;
    const now = milliTimestamp();

    const minutes = try relativeTouchedLabel(a, now - 5 * 60 * 1000);
    defer a.free(minutes);
    try std.testing.expectEqualStrings("touched 5m ago", minutes);

    const hours = try relativeTouchedLabel(a, now - 3 * 60 * 60 * 1000);
    defer a.free(hours);
    try std.testing.expectEqualStrings("touched 3h ago", hours);
}

fn milliTimestamp() i64 {
    var ts: std.c.timespec = undefined;
    if (std.c.clock_gettime(.REALTIME, &ts) != 0) return 0;
    return @as(i64, @intCast(ts.sec)) * 1000 + @divTrunc(@as(i64, @intCast(ts.nsec)), 1_000_000);
}
