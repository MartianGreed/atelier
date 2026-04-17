//! Port of the "New Session Dark" frame (4GsOu). Interactive form with
//! Tab-cycled focus between Project, Model picker, and Initial task.
//! Ctrl+Enter submits and creates a Session via the StateProvider.

const std = @import("std");
const vaxis = @import("vaxis");
const theme = @import("../theme.zig");
const state = @import("../state.zig");
const widgets = @import("../widgets.zig");
const config = @import("../config.zig");

pub const Model = struct {
    id: []const u8,
    label: []const u8,
    backend: []const u8,
    description: []const u8,
};

pub const models: [3]Model = .{
    .{
        .id = "opus-4.6",
        .label = "opus-4.6",
        .backend = "claude",
        .description = "Deep reasoning for complex rewrites and architecture.",
    },
    .{
        .id = "sonnet-4.6",
        .label = "sonnet-4.6",
        .backend = "claude",
        .description = "Balanced speed and quality for most coding tasks.",
    },
    .{
        .id = "haiku-4.5",
        .label = "haiku-4.5",
        .backend = "claude",
        .description = "Fast and affordable for small tasks and refactors.",
    },
};

pub const Block = enum(u2) { project, model, task };

pub const State = struct {
    allocator: std.mem.Allocator,
    focused: Block,
    selected_model: u8,
    project: vaxis.widgets.TextInput,
    task: vaxis.widgets.TextInput,

    pub fn init(allocator: std.mem.Allocator) State {
        return .{
            .allocator = allocator,
            .focused = .project,
            .selected_model = 0,
            .project = .init(allocator),
            .task = .init(allocator),
        };
    }

    pub fn deinit(self: *State) void {
        self.project.deinit();
        self.task.deinit();
    }

    pub fn reset(self: *State) void {
        self.project.clearAndFree();
        self.task.clearAndFree();
        self.focused = .project;
        self.selected_model = 0;
    }
};

pub const SubmitOutcome = enum { none, cancel, submit };

pub const KeyResult = struct {
    outcome: SubmitOutcome = .none,
};

/// Route key events to the form. Returns `.submit` on Enter or Ctrl+Enter
/// (caller should create the session), `.cancel` on Esc. Plain Enter is
/// accepted as a submit key because most terminals (incl. macOS
/// Terminal.app) don't deliver Ctrl+Enter as a distinct event — relying
/// only on Ctrl+Enter would leave users unable to launch at all.
pub fn handleKey(s: *State, key: vaxis.Key) !KeyResult {
    // Global-form keys (take precedence over focused block).
    if (key.matches(vaxis.Key.escape, .{})) return .{ .outcome = .cancel };
    if (key.matches(vaxis.Key.enter, .{})) return .{ .outcome = .submit };
    if (key.matches(vaxis.Key.enter, .{ .ctrl = true })) return .{ .outcome = .submit };
    if (key.matches(vaxis.Key.tab, .{})) {
        s.focused = switch (s.focused) {
            .project => .model,
            .model => .task,
            .task => .project,
        };
        return .{};
    }
    if (key.matches(vaxis.Key.tab, .{ .shift = true })) {
        s.focused = switch (s.focused) {
            .project => .task,
            .model => .project,
            .task => .model,
        };
        return .{};
    }

    switch (s.focused) {
        .project => try s.project.update(.{ .key_press = key }),
        .model => {
            if (key.matches(vaxis.Key.right, .{}) or key.matches('l', .{})) {
                s.selected_model = @intCast((@as(u16, s.selected_model) + 1) % models.len);
            } else if (key.matches(vaxis.Key.left, .{}) or key.matches('h', .{})) {
                s.selected_model = @intCast((@as(u16, s.selected_model) + models.len - 1) % models.len);
            }
        },
        .task => try s.task.update(.{ .key_press = key }),
    }
    return .{};
}

/// Build a Session from the current form state. Caller owns all nested
/// strings via `a` (typically the same arena that's used for the screen).
pub fn buildSession(a: std.mem.Allocator, s: *State) !state.Session {
    const project_text = try s.project.toOwnedSlice();
    defer s.allocator.free(project_text);
    const task_text = try s.task.toOwnedSlice();
    defer s.allocator.free(task_text);

    const trimmed_project = std.mem.trim(u8, project_text, " \t\n");
    const project_id = if (trimmed_project.len > 0) trimmed_project else "scratch";

    const m = models[s.selected_model];
    const now = std.time.milliTimestamp();

    var id_buf: [32]u8 = undefined;
    const id = try std.fmt.bufPrint(&id_buf, "s-{x}", .{std.crypto.random.int(u32)});

    const log_entry = state.LogEntry{
        .timestamp_ms = now,
        .kind = .user,
        .content = try a.dupe(u8, if (task_text.len > 0) task_text else "(no initial task)"),
        .meta = "",
    };
    const log_slice = try a.alloc(state.LogEntry, 1);
    log_slice[0] = log_entry;

    return .{
        .id = try a.dupe(u8, id),
        .project_id = try a.dupe(u8, project_id),
        .title = try std.fmt.allocPrint(a, "{s} — new session", .{project_id}),
        .model = try a.dupe(u8, m.id),
        .backend = try a.dupe(u8, m.backend),
        .branch = try a.dupe(u8, "main"),
        .status = .running,
        .status_text = try a.dupe(u8, "starting up…"),
        .progress = 0.0,
        .started_at_ms = now,
        .updated_at_ms = now,
        .tokens = 0,
        .log = log_slice,
    };
}

// ─── render ───────────────────────────────────────────────────────────────

pub fn render(a: std.mem.Allocator, root: vaxis.Window, cfg: *const config.Config, p: theme.Palette, s: *State) !void {
    widgets.fillBg(root, p.bg);

    drawTopbar(root, p);

    const bar_h: u16 = 3;
    const bar_y: i17 = if (root.height > bar_h + 1) @intCast(root.height - bar_h - 1) else 0;
    const bar = root.child(.{ .y_off = bar_y, .height = bar_h });
    drawActionBar(bar, p);

    const foot_y: i17 = if (root.height > 0) @intCast(root.height - 1) else 0;
    const footer = root.child(.{ .y_off = foot_y, .height = 1 });
    try drawFooter(a, footer, p, cfg);

    const top_off: u16 = 2;
    const bot_off: u16 = bar_h + 1;
    const body_h: u16 = if (root.height > top_off + bot_off) root.height - top_off - bot_off else 0;
    const body = root.child(.{ .y_off = top_off, .height = body_h });
    drawForm(body, p, s);
}

fn drawTopbar(root: vaxis.Window, p: theme.Palette) void {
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
        .{ .text = "New session", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(bar, 0, 2, &left);
    widgets.hline(bar, 1, p.border, p.bg);
}

fn drawActionBar(bar: vaxis.Window, p: theme.Palette) void {
    widgets.fillBg(bar, p.bg);
    widgets.hline(bar, 0, p.border, p.bg);

    const status = [_]vaxis.Segment{
        widgets.dotSegment(p.live, p.bg),
        .{ .text = "Ready to launch", .style = .{ .fg = p.muted, .bg = p.bg } },
        .{ .text = "  ·  ", .style = .{ .fg = p.border, .bg = p.bg } },
        .{ .text = "a new worktree will be created", .style = .{ .fg = p.label, .bg = p.bg } },
    };
    widgets.printLeft(bar, 1, 4, &status);

    // Buttons on the right
    const buttons = [_]vaxis.Segment{
        .{ .text = "[Cancel esc]", .style = .{ .fg = p.muted, .bg = p.bg } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = " Launch ↵ ", .style = .{ .fg = p.bg, .bg = p.text, .bold = true } },
    };
    const w: u16 = @intCast("[Cancel esc]".len + 2 + " Launch ⌃↵ ".len);
    widgets.printRight(bar, 1, w + 4, &buttons);
}

fn drawFooter(a: std.mem.Allocator, foot: vaxis.Window, p: theme.Palette, cfg: *const config.Config) !void {
    widgets.fillBg(foot, p.bg);

    // Hardcode "enter" as the advertised submit key; the handler accepts
    // both plain and Ctrl+Enter regardless of config.
    const submit = "enter";
    const cancel = firstDisplay(cfg.new_session, "cancel") orelse "esc";
    const tab_next = firstDisplay(cfg.new_session, "next_block") orelse "tab";
    const text = try std.fmt.allocPrint(a, "{s} launch · {s} cancel · {s} next field", .{
        submit, cancel, tab_next,
    });
    const segs = [_]vaxis.Segment{.{ .text = text, .style = .{ .fg = p.dim, .bg = p.bg } }};
    widgets.printLeft(foot, 0, 2, &segs);
}

fn firstDisplay(bindings: []const config.Binding, name: []const u8) ?[]const u8 {
    for (bindings) |b| {
        if (std.mem.eql(u8, @tagName(b.action), name)) return b.display;
    }
    return null;
}

fn drawForm(body: vaxis.Window, p: theme.Palette, s: *State) void {
    widgets.fillBg(body, p.bg);

    const form_w: u16 = @min(body.width -| 4, @as(u16, 92));
    const form_x: u16 = if (body.width > form_w) (body.width - form_w) / 2 else 0;

    var y: u16 = 1;

    // Header: "NEW SESSION" overline + title + sub
    const overline = [_]vaxis.Segment{
        .{ .text = "NEW SESSION", .style = .{ .fg = p.label, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, y, form_x, &overline);
    y += 1;

    const title = [_]vaxis.Segment{
        .{ .text = "Spawn a coding agent", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, y, form_x, &title);
    y += 1;

    const sub = [_]vaxis.Segment{
        .{ .text = "Pick a project, choose a model, and describe what you need done.", .style = .{ .fg = p.muted, .bg = p.bg } },
    };
    widgets.printLeft(body, y, form_x, &sub);
    y += 2;

    // Block 01: Project
    y = drawBlock(body, form_x, form_w, y, p, "01", "Project", "required", s.focused == .project);
    drawProjectInput(body, form_x, form_w, y, p, s);
    y += 3;

    // Block 02: Model
    y = drawBlock(body, form_x, form_w, y, p, "02", "Model", "default: opus-4.6", s.focused == .model);
    drawModelCards(body, form_x, form_w, y, p, s);
    y += 6;

    // Block 03: Initial task
    y = drawBlock(body, form_x, form_w, y, p, "03", "Initial task", "markdown supported", s.focused == .task);
    drawTaskInput(body, form_x, form_w, y, p, s);
}

fn drawBlock(
    body: vaxis.Window,
    x: u16,
    w: u16,
    y: u16,
    p: theme.Palette,
    number: []const u8,
    label: []const u8,
    hint: []const u8,
    focused: bool,
) u16 {
    const label_fg = if (focused) p.text else p.muted;
    const segs = [_]vaxis.Segment{
        .{ .text = number, .style = .{ .fg = p.label, .bg = p.bg, .bold = true } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = label, .style = .{ .fg = label_fg, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(body, y, x, &segs);

    const hint_segs = [_]vaxis.Segment{
        .{ .text = hint, .style = .{ .fg = p.label, .bg = p.bg } },
    };
    const hint_w: u16 = @intCast(hint.len);
    const hint_x: u16 = if (w > hint_w) x + w - hint_w else x;
    widgets.printLeft(body, y, hint_x, &hint_segs);

    return y + 1;
}

fn drawProjectInput(body: vaxis.Window, x: u16, w: u16, y: u16, p: theme.Palette, s: *State) void {
    const h: u16 = 2;
    if (y + h > body.height) return;
    const border_fg = if (s.focused == .project) p.text else p.border;
    const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(y), .width = w, .height = h });
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, border_fg, p.surface);

    const prompt = [_]vaxis.Segment{
        .{ .text = "› ", .style = .{ .fg = p.muted, .bg = p.surface } },
    };
    widgets.printLeft(card, 0, 2, &prompt);

    const inner_x: u16 = 4;
    const inner_w: u16 = if (card.width > inner_x + 2) card.width - inner_x - 2 else 1;
    const input_win = card.child(.{
        .x_off = @intCast(inner_x),
        .y_off = 0,
        .width = inner_w,
        .height = 1,
    });
    if (s.focused == .project) {
        s.project.drawWithStyle(input_win, .{ .fg = p.text, .bg = p.surface });
    } else {
        // Render static content when unfocused (cursor hidden).
        const first = s.project.buf.firstHalf();
        const second = s.project.buf.secondHalf();
        if (first.len == 0 and second.len == 0) {
            const ph = [_]vaxis.Segment{
                .{ .text = "Choose or create a project…", .style = .{ .fg = p.label, .bg = p.surface } },
            };
            widgets.printLeft(input_win, 0, 0, &ph);
        } else {
            const seg1 = [_]vaxis.Segment{
                .{ .text = first, .style = .{ .fg = p.text, .bg = p.surface } },
            };
            widgets.printLeft(input_win, 0, 0, &seg1);
            const seg2 = [_]vaxis.Segment{
                .{ .text = second, .style = .{ .fg = p.text, .bg = p.surface } },
            };
            widgets.printLeft(input_win, 0, @intCast(first.len), &seg2);
        }
    }
}

fn drawModelCards(body: vaxis.Window, x: u16, w: u16, y: u16, p: theme.Palette, s: *State) void {
    const h: u16 = 5;
    if (y + h > body.height) return;
    const gap: u16 = 2;
    const card_w: u16 = if (w >= 3 * 12 + 2 * gap) (w - 2 * gap) / 3 else w / 3;

    for (models, 0..) |m, i| {
        const cx: u16 = x + @as(u16, @intCast(i)) * (card_w + gap);
        if (cx + card_w > body.width) continue;
        const selected = s.selected_model == i;
        const focused_sel = selected and s.focused == .model;

        const card = body.child(.{ .x_off = @intCast(cx), .y_off = @intCast(y), .width = card_w, .height = h });
        widgets.fillBg(card, if (selected) p.surface_select else p.surface);
        const border_fg = if (focused_sel) p.text else if (selected) p.muted else p.border;
        widgets.roundedBorder(card, border_fg, if (selected) p.surface_select else p.surface);

        const label = [_]vaxis.Segment{
            .{ .text = m.label, .style = .{ .fg = p.text, .bg = if (selected) p.surface_select else p.surface, .bold = true } },
        };
        widgets.printLeft(card, 1, 2, &label);

        const backend = [_]vaxis.Segment{
            .{ .text = m.backend, .style = .{ .fg = p.dim, .bg = if (selected) p.surface_select else p.surface } },
        };
        widgets.printLeft(card, 2, 2, &backend);

        // Description wrapped within the card width (truncate for now).
        const desc_w: u16 = if (card.width > 4) card.width - 4 else 0;
        const desc_text = if (m.description.len <= desc_w) m.description else m.description[0..desc_w];
        const desc = [_]vaxis.Segment{
            .{ .text = desc_text, .style = .{ .fg = p.label, .bg = if (selected) p.surface_select else p.surface } },
        };
        widgets.printLeft(card, 3, 2, &desc);
    }
}

fn drawTaskInput(body: vaxis.Window, x: u16, w: u16, y: u16, p: theme.Palette, s: *State) void {
    const h: u16 = if (body.height > y + 4) 4 else body.height -| y;
    if (h < 2) return;
    const border_fg = if (s.focused == .task) p.text else p.border;
    const card = body.child(.{ .x_off = @intCast(x), .y_off = @intCast(y), .width = w, .height = h });
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, border_fg, p.surface);

    const inner_x: u16 = 2;
    const inner_y: u16 = 1;
    const inner_w: u16 = if (card.width > inner_x + 2) card.width - inner_x - 2 else 1;
    const input_win = card.child(.{
        .x_off = @intCast(inner_x),
        .y_off = @intCast(inner_y),
        .width = inner_w,
        .height = 1,
    });

    if (s.focused == .task) {
        s.task.drawWithStyle(input_win, .{ .fg = p.text, .bg = p.surface });
    } else {
        const first = s.task.buf.firstHalf();
        const second = s.task.buf.secondHalf();
        if (first.len == 0 and second.len == 0) {
            const ph = [_]vaxis.Segment{
                .{ .text = "Describe what the agent should do…", .style = .{ .fg = p.label, .bg = p.surface } },
            };
            widgets.printLeft(input_win, 0, 0, &ph);
        } else {
            const seg1 = [_]vaxis.Segment{
                .{ .text = first, .style = .{ .fg = p.text, .bg = p.surface } },
            };
            widgets.printLeft(input_win, 0, 0, &seg1);
            const seg2 = [_]vaxis.Segment{
                .{ .text = second, .style = .{ .fg = p.text, .bg = p.surface } },
            };
            widgets.printLeft(input_win, 0, @intCast(first.len), &seg2);
        }
    }
}
