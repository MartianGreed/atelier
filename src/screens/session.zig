//! Port of the "Proposition 3 Dark" frame (gMmoi): live session view with
//! a 3-pane layout (sidebar · timeline · inspector) and a prompt at the
//! bottom. Inspector collapses when the terminal is narrower than 140 cols.

const std = @import("std");
const vaxis = @import("vaxis");
const theme = @import("../theme.zig");
const state = @import("../state.zig");
const widgets = @import("../widgets.zig");
const config = @import("../config.zig");

pub const Focus = enum { prompt, timeline, sidebar };

pub const State = struct {
    allocator: std.mem.Allocator,
    focus: Focus,
    scroll: u16,
    inspector_open: bool,
    prompt: vaxis.widgets.TextInput,

    pub fn init(allocator: std.mem.Allocator) State {
        return .{
            .allocator = allocator,
            .focus = .prompt,
            .scroll = 0,
            .inspector_open = true,
            .prompt = .init(allocator),
        };
    }

    pub fn deinit(self: *State) void {
        self.prompt.deinit();
    }

    pub fn reset(self: *State) void {
        self.prompt.clearAndFree();
        self.focus = .prompt;
        self.scroll = 0;
    }
};

pub const Outcome = enum { none, back, submit };

pub fn handleKey(s: *State, key: vaxis.Key, cfg: *const config.Config) !Outcome {
    if (key.matches(vaxis.Key.escape, .{})) return .back;

    if (cfg.lookup(.session, key)) |action| switch (action) {
        .send_prompt => return .submit,
        .toggle_inspector => {
            s.inspector_open = !s.inspector_open;
            return .none;
        },
        .focus_prompt => {
            s.focus = .prompt;
            return .none;
        },
        .focus_timeline => {
            s.focus = .timeline;
            return .none;
        },
        .focus_sidebar => {
            s.focus = .sidebar;
            return .none;
        },
        .scroll_down => {
            s.scroll +|= 1;
            return .none;
        },
        .scroll_up => {
            s.scroll -|= 1;
            return .none;
        },
        else => {},
    };

    if (s.focus == .prompt) try s.prompt.update(.{ .key_press = key });
    return .none;
}

/// Drain the prompt input into an owned string (caller frees via `allocator`).
pub fn takePrompt(s: *State) ![]const u8 {
    return s.prompt.toOwnedSlice();
}

// ─── render ───────────────────────────────────────────────────────────────

pub fn render(
    root: vaxis.Window,
    cfg: *const config.Config,
    p: theme.Palette,
    s: *State,
    session: state.Session,
    projects: []const state.Project,
) void {
    widgets.fillBg(root, p.bg);

    drawTopbar(root, p, session);

    const foot_y: i17 = if (root.height > 0) @intCast(root.height - 1) else 0;
    const footer = root.child(.{ .y_off = foot_y, .height = 1 });
    drawFooter(footer, p, cfg);

    // Prompt area: 4 rows above footer.
    const prompt_h: u16 = 4;
    const prompt_y: i17 = if (root.height > prompt_h + 1) @intCast(root.height - prompt_h - 1) else 0;
    const prompt_win = root.child(.{ .y_off = prompt_y, .height = prompt_h });
    drawPrompt(prompt_win, p, s);

    // Content area: between topbar and prompt_area.
    const top_off: u16 = 2;
    const bot_off: u16 = prompt_h + 1;
    const content_h: u16 = if (root.height > top_off + bot_off) root.height - top_off - bot_off else 0;
    const content = root.child(.{ .y_off = top_off, .height = content_h });
    drawContent(content, p, s, session, projects);
}

fn drawTopbar(root: vaxis.Window, p: theme.Palette, session: state.Session) void {
    const bar = root.child(.{ .height = 2 });
    widgets.fillBg(bar, p.bg);

    const left = [_]vaxis.Segment{
        widgets.dotSegment(p.text, p.bg),
        .{ .text = "atelier", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
        .{ .text = "  ·  ", .style = .{ .fg = p.border, .bg = p.bg } },
        .{ .text = "agents", .style = .{ .fg = p.muted, .bg = p.bg } },
        .{ .text = "   ", .style = .{ .bg = p.bg } },
        .{ .text = "Workspace", .style = .{ .fg = p.muted, .bg = p.bg } },
        .{ .text = "   ", .style = .{ .bg = p.bg } },
        .{ .text = session.project_id, .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(bar, 0, 2, &left);

    const right = [_]vaxis.Segment{
        widgets.dotSegment(p.live, p.bg),
        .{ .text = "running", .style = .{ .fg = p.text, .bg = p.bg } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = session.model, .style = .{ .fg = p.muted, .bg = p.bg } },
    };
    const right_w: u16 = @intCast(2 + "running".len + 2 + session.model.len);
    widgets.printRight(bar, 0, right_w + 2, &right);

    widgets.hline(bar, 1, p.border, p.bg);
}

fn drawFooter(foot: vaxis.Window, p: theme.Palette, cfg: *const config.Config) void {
    widgets.fillBg(foot, p.bg);

    const submit = firstDisplay(cfg.session, "send_prompt") orelse "ctrl+enter";
    const toggle = firstDisplay(cfg.session, "toggle_inspector") orelse "i";
    const stop = firstDisplay(cfg.session, "stop_agent") orelse "ctrl+x";
    var buf: [256]u8 = undefined;
    const text = std.fmt.bufPrint(&buf, "{s} run · {s} inspector · {s} stop · esc back", .{
        submit, toggle, stop,
    }) catch "";
    const segs = [_]vaxis.Segment{.{ .text = text, .style = .{ .fg = p.dim, .bg = p.bg } }};
    widgets.printLeft(foot, 0, 2, &segs);
}

fn firstDisplay(bindings: []const config.Binding, name: []const u8) ?[]const u8 {
    for (bindings) |b| {
        if (std.mem.eql(u8, @tagName(b.action), name)) return b.display;
    }
    return null;
}

// ─── content: sidebar + main + inspector ──────────────────────────────────

fn drawContent(
    content: vaxis.Window,
    p: theme.Palette,
    s: *State,
    session: state.Session,
    projects: []const state.Project,
) void {
    widgets.fillBg(content, p.bg);

    const sidebar_w: u16 = 32;
    const inspector_w: u16 = if (s.inspector_open and content.width >= 140) 34 else 0;
    const main_w: u16 = content.width -| (sidebar_w + inspector_w);

    // Sidebar (left)
    if (content.width > sidebar_w) {
        const sb = content.child(.{ .x_off = 0, .width = sidebar_w });
        drawSidebar(sb, p, projects, session.project_id);
        // Right border of sidebar
        var y: u16 = 0;
        while (y < sb.height) : (y += 1) {
            sb.writeCell(sidebar_w - 1, y, .{
                .char = .{ .grapheme = "│", .width = 1 },
                .style = .{ .fg = p.border, .bg = p.bg },
            });
        }
    }

    // Main (center)
    const main = content.child(.{ .x_off = @intCast(sidebar_w), .width = main_w });
    drawMain(main, p, s, session);

    // Inspector (right)
    if (inspector_w > 0) {
        const insp = content.child(.{
            .x_off = @intCast(sidebar_w + main_w),
            .width = inspector_w,
        });
        drawInspector(insp, p, session);
        // Left border
        var y: u16 = 0;
        while (y < insp.height) : (y += 1) {
            insp.writeCell(0, y, .{
                .char = .{ .grapheme = "│", .width = 1 },
                .style = .{ .fg = p.border, .bg = p.bg },
            });
        }
    }
}

// ─── sidebar ──────────────────────────────────────────────────────────────

fn drawSidebar(sb: vaxis.Window, p: theme.Palette, projects: []const state.Project, current_project: []const u8) void {
    widgets.fillBg(sb, p.bg);

    var y: u16 = 1;
    const header = [_]vaxis.Segment{
        .{ .text = "PROJECTS", .style = .{ .fg = p.label, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(sb, y, 2, &header);
    y += 1;

    // Search placeholder
    const search_win = sb.child(.{ .x_off = 2, .y_off = @intCast(y), .width = sb.width -| 4, .height = 1 });
    widgets.fillBg(search_win, p.surface);
    const search = [_]vaxis.Segment{
        .{ .text = "⌕ Search sessions…", .style = .{ .fg = p.dim, .bg = p.surface } },
    };
    widgets.printLeft(search_win, 0, 1, &search);
    y += 2;

    // Section: ACTIVE
    const active = [_]vaxis.Segment{
        .{ .text = "ACTIVE", .style = .{ .fg = p.label, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(sb, y, 2, &active);
    y += 1;

    for (projects) |proj| {
        if (proj.status != .active) continue;
        if (y >= sb.height -| 1) break;
        const is_current = std.mem.eql(u8, proj.id, current_project);
        const chevron = if (is_current) "▾ " else "› ";
        const color = if (is_current) p.text else p.muted;
        const row = [_]vaxis.Segment{
            .{ .text = chevron, .style = .{ .fg = p.dim, .bg = p.bg } },
            .{ .text = proj.name, .style = .{ .fg = color, .bg = p.bg, .bold = is_current } },
        };
        widgets.printLeft(sb, y, 2, &row);
        y += 1;
        const path = [_]vaxis.Segment{
            .{ .text = proj.path, .style = .{ .fg = p.label, .bg = p.bg } },
        };
        widgets.printLeft(sb, y, 4, &path);
        y += 2;
    }

    // Section: ARCHIVED
    if (y < sb.height -| 1) {
        const arch = [_]vaxis.Segment{
            .{ .text = "ARCHIVED", .style = .{ .fg = p.label, .bg = p.bg, .bold = true } },
        };
        widgets.printLeft(sb, y, 2, &arch);
        y += 1;
        for (projects) |proj| {
            if (proj.status == .active) continue;
            if (y >= sb.height -| 1) break;
            const row = [_]vaxis.Segment{
                .{ .text = "› ", .style = .{ .fg = p.dim, .bg = p.bg } },
                .{ .text = proj.name, .style = .{ .fg = p.dim, .bg = p.bg } },
            };
            widgets.printLeft(sb, y, 2, &row);
            y += 1;
        }
    }
}

// ─── main pane ────────────────────────────────────────────────────────────

fn drawMain(main: vaxis.Window, p: theme.Palette, s: *State, session: state.Session) void {
    widgets.fillBg(main, p.bg);

    // Header area (5 rows): SESSION overline, title, meta row.
    const header_h: u16 = 5;
    const header = main.child(.{ .height = header_h });
    drawMainHeader(header, p, session);

    // Timeline
    const timeline_y: u16 = header_h + 1;
    const timeline_h: u16 = main.height -| timeline_y;
    if (timeline_h == 0) return;
    const timeline = main.child(.{ .y_off = @intCast(timeline_y), .height = timeline_h });
    drawTimeline(timeline, p, s, session);
}

fn drawMainHeader(h: vaxis.Window, p: theme.Palette, session: state.Session) void {
    const overline = [_]vaxis.Segment{
        .{ .text = "SESSION", .style = .{ .fg = p.label, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(h, 1, 4, &overline);

    const title = [_]vaxis.Segment{
        .{ .text = session.title, .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(h, 2, 4, &title);

    const pause_btn = [_]vaxis.Segment{
        .{ .text = " Pause ", .style = .{ .fg = p.text, .bg = p.surface } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = " Send task ↵ ", .style = .{ .fg = p.bg, .bg = p.text, .bold = true } },
    };
    const btn_w: u16 = @intCast(" Pause ".len + 2 + " Send task ↵ ".len);
    widgets.printRight(h, 2, btn_w + 4, &pause_btn);

    var tokens_buf: [32]u8 = undefined;
    const tokens_text = std.fmt.bufPrint(&tokens_buf, "tokens {d}", .{session.tokens}) catch "tokens ?";
    const meta = [_]vaxis.Segment{
        .{ .text = "model ", .style = .{ .fg = p.dim, .bg = p.bg } },
        .{ .text = session.model, .style = .{ .fg = p.text, .bg = p.bg } },
        .{ .text = "    branch ", .style = .{ .fg = p.dim, .bg = p.bg } },
        .{ .text = session.branch, .style = .{ .fg = p.text, .bg = p.bg } },
        .{ .text = "    ", .style = .{ .bg = p.bg } },
        .{ .text = tokens_text, .style = .{ .fg = p.text, .bg = p.bg } },
    };
    widgets.printLeft(h, 4, 4, &meta);
}

fn drawTimeline(tl: vaxis.Window, p: theme.Palette, s: *State, session: state.Session) void {
    widgets.fillBg(tl, p.bg);

    const gutter_w: u16 = 8;
    const content_x: u16 = gutter_w + 1;
    const content_w: u16 = tl.width -| (content_x + 2);
    if (content_w < 10) return;

    var y: u16 = 0;
    const start_idx: usize = @min(s.scroll, session.log.len);
    for (session.log[start_idx..]) |entry| {
        if (y >= tl.height) break;
        const block_h: u16 = heightOf(entry, content_w);
        drawTimelineEntry(tl, p, y, gutter_w, content_w, entry);
        y += block_h + 1;
    }
}

fn heightOf(entry: state.LogEntry, w: u16) u16 {
    // 1 line label + wrapped content lines
    const estimate: u16 = @intCast(@max(1, (entry.content.len + w - 1) / @max(@as(u16, 1), w)));
    return 1 + estimate;
}

fn drawTimelineEntry(tl: vaxis.Window, p: theme.Palette, y: u16, gutter_w: u16, content_w: u16, entry: state.LogEntry) void {
    if (y >= tl.height) return;
    var time_buf: [8]u8 = undefined;
    const time_text = formatTimeOfDay(&time_buf, entry.timestamp_ms);
    const time_seg = [_]vaxis.Segment{
        .{ .text = time_text, .style = .{ .fg = p.dim, .bg = p.bg } },
    };
    widgets.printLeft(tl, y, 2, &time_seg);

    // Dot
    const dot_color = switch (entry.kind) {
        .user => p.text,
        .agent => p.live,
        .reasoning => p.muted,
        .tool => p.accent_purple,
        .complete => p.live,
    };
    tl.writeCell(gutter_w, y, .{
        .char = .{ .grapheme = "●", .width = 1 },
        .style = .{ .fg = dot_color, .bg = p.bg },
    });

    // Label
    const label = switch (entry.kind) {
        .user => "YOU",
        .agent => "agent",
        .reasoning => "REASONING",
        .tool => "TOOL",
        .complete => "complete",
    };
    const label_seg = [_]vaxis.Segment{
        .{ .text = label, .style = .{ .fg = p.dim, .bg = p.bg } },
    };
    const content_x: u16 = gutter_w + 2;
    widgets.printLeft(tl, y, content_x, &label_seg);

    if (entry.meta.len > 0) {
        const meta_seg = [_]vaxis.Segment{
            .{ .text = "  · ", .style = .{ .fg = p.border, .bg = p.bg } },
            .{ .text = entry.meta, .style = .{ .fg = p.dim, .bg = p.bg } },
        };
        widgets.printLeft(tl, y, content_x + @as(u16, @intCast(label.len)), &meta_seg);
    }

    // Content (rendered on the next row, wrapped with vaxis's own wrap).
    if (y + 1 < tl.height) {
        const card_style_fg: theme.Color = switch (entry.kind) {
            .reasoning => p.muted,
            else => p.text,
        };
        const card_style: vaxis.Cell.Style = .{
            .fg = card_style_fg,
            .bg = p.bg,
            .italic = entry.kind == .reasoning,
        };
        const body_seg = [_]vaxis.Segment{
            .{ .text = entry.content, .style = card_style },
        };
        const body_win = tl.child(.{
            .x_off = @intCast(content_x),
            .y_off = @intCast(y + 1),
            .width = content_w,
            .height = tl.height -| (y + 1),
        });
        _ = body_win.print(&body_seg, .{ .wrap = .grapheme });
    }
}

fn formatTimeOfDay(buf: []u8, ms: i64) []const u8 {
    const secs: i64 = @divFloor(ms, 1000);
    const minutes: i64 = @divFloor(secs, 60);
    const hours: i64 = @mod(@divFloor(minutes, 60), 24);
    const mins_of_hour: i64 = @mod(minutes, 60);
    return std.fmt.bufPrint(buf, "{d:0>2}:{d:0>2}", .{ hours, mins_of_hour }) catch "--:--";
}

// ─── inspector ────────────────────────────────────────────────────────────

fn drawInspector(insp: vaxis.Window, p: theme.Palette, session: state.Session) void {
    widgets.fillBg(insp, p.surface);

    var y: u16 = 1;
    const header = [_]vaxis.Segment{
        .{ .text = "Context", .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(insp, y, 3, &header);
    y += 2;

    // CURRENT TASK
    const task_ol = [_]vaxis.Segment{
        .{ .text = "CURRENT TASK", .style = .{ .fg = p.label, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(insp, y, 3, &task_ol);
    y += 1;
    const task_title = [_]vaxis.Segment{
        .{ .text = session.title, .style = .{ .fg = p.text, .bg = p.surface } },
    };
    widgets.printLeft(insp, y, 3, &task_title);
    y += 1;

    // Progress bar
    if (y + 1 < insp.height) {
        widgets.progressBar(insp, 3, y, insp.width -| 6, session.progress, p.live, p.border, p.surface);
        y += 2;
    }

    // STEPS (static placeholder derived from session.log for now)
    const steps_ol = [_]vaxis.Segment{
        .{ .text = "STEPS", .style = .{ .fg = p.label, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(insp, y, 3, &steps_ol);
    y += 1;
    const steps = [_]struct { mark: []const u8, text: []const u8, done: bool }{
        .{ .mark = "✓", .text = "Initialize jj repository", .done = true },
        .{ .mark = "✓", .text = "Add .gitignore and Cargo scaffolding", .done = true },
        .{ .mark = "✓", .text = "Commit readme and license", .done = true },
        .{ .mark = "◯", .text = "Push to origin with bookmark main", .done = false },
        .{ .mark = "○", .text = "Wire install.sh to symlink binary", .done = false },
    };
    for (steps) |st| {
        if (y >= insp.height -| 2) break;
        const mark_fg = if (st.done) p.text else p.muted;
        const text_fg = if (st.done) p.text else p.dim;
        const row = [_]vaxis.Segment{
            .{ .text = st.mark, .style = .{ .fg = mark_fg, .bg = p.surface } },
            .{ .text = "  ", .style = .{ .bg = p.surface } },
            .{ .text = st.text, .style = .{ .fg = text_fg, .bg = p.surface } },
        };
        widgets.printLeft(insp, y, 3, &row);
        y += 1;
    }
}

// ─── prompt ───────────────────────────────────────────────────────────────

fn drawPrompt(win: vaxis.Window, p: theme.Palette, s: *State) void {
    widgets.fillBg(win, p.bg);
    widgets.hline(win, 0, p.border, p.bg);

    const card_y: u16 = 1;
    const card_h: u16 = 2;
    if (card_y + card_h > win.height) return;
    const card = win.child(.{
        .x_off = 4,
        .y_off = @intCast(card_y),
        .width = win.width -| 8,
        .height = card_h,
    });
    widgets.fillBg(card, p.surface);
    const border_fg = if (s.focus == .prompt) p.text else p.border;
    widgets.roundedBorder(card, border_fg, p.surface);

    // Inner text region
    const inner = card.child(.{
        .x_off = 2,
        .y_off = 0,
        .width = card.width -| 4,
        .height = 1,
    });
    const prompt_glyph = [_]vaxis.Segment{
        .{ .text = "› ", .style = .{ .fg = p.muted, .bg = p.surface } },
    };
    widgets.printLeft(inner, 0, 0, &prompt_glyph);
    const input_win = inner.child(.{
        .x_off = 2,
        .y_off = 0,
        .width = inner.width -| 2,
        .height = 1,
    });
    if (s.focus == .prompt) {
        s.prompt.drawWithStyle(input_win, .{ .fg = p.text, .bg = p.surface });
    } else {
        const first = s.prompt.buf.firstHalf();
        const second = s.prompt.buf.secondHalf();
        if (first.len == 0 and second.len == 0) {
            const ph = [_]vaxis.Segment{
                .{ .text = "Describe the next turn…", .style = .{ .fg = p.label, .bg = p.surface } },
            };
            widgets.printLeft(input_win, 0, 0, &ph);
        } else {
            const seg = [_]vaxis.Segment{
                .{ .text = first, .style = .{ .fg = p.text, .bg = p.surface } },
                .{ .text = second, .style = .{ .fg = p.text, .bg = p.surface } },
            };
            widgets.printLeft(input_win, 0, 0, &seg);
        }
    }

    // Hint bar below
    if (card_y + card_h < win.height) {
        const hints = [_]vaxis.Segment{
            .{ .text = "[/]", .style = .{ .fg = p.accent_purple, .bg = p.bg, .bold = true } },
            .{ .text = " commands  ", .style = .{ .fg = p.dim, .bg = p.bg } },
            .{ .text = "[@]", .style = .{ .fg = p.accent_purple, .bg = p.bg, .bold = true } },
            .{ .text = " attach session  ", .style = .{ .fg = p.dim, .bg = p.bg } },
            .{ .text = "[#]", .style = .{ .fg = p.accent_purple, .bg = p.bg, .bold = true } },
            .{ .text = " reference file", .style = .{ .fg = p.dim, .bg = p.bg } },
        };
        widgets.printLeft(win, card_y + card_h, 4, &hints);
    }
}
