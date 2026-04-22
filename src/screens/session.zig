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
pub const Mode = enum { normal, insert };
pub const PromptMode = enum { build, plan };

const Attachment = union(enum) {
    file: FileAttachment,
    session: SessionAttachment,

    fn deinit(self: *Attachment, a: std.mem.Allocator) void {
        switch (self.*) {
            .file => |*file| {
                a.free(file.relative_path);
                a.free(file.label);
            },
            .session => |*sess| {
                a.free(sess.session_id);
                a.free(sess.label);
            },
        }
    }

    fn label(self: Attachment) []const u8 {
        return switch (self) {
            .file => |file| file.label,
            .session => |sess| sess.label,
        };
    }
};

const FileAttachment = struct {
    relative_path: []u8,
    label: []u8,
};

const SessionAttachment = struct {
    session_id: []u8,
    label: []u8,
};

const PromptOverlayKind = enum { session_picker, file_picker };

const PromptOverlay = struct {
    kind: PromptOverlayKind,
    query: vaxis.widgets.TextInput,
    selected: u32,

    fn init(a: std.mem.Allocator, kind: PromptOverlayKind) PromptOverlay {
        return .{
            .kind = kind,
            .query = .init(a),
            .selected = 0,
        };
    }

    fn deinit(self: *PromptOverlay) void {
        self.query.deinit();
    }
};

const OverlayItem = struct {
    label: []const u8,
    subtitle: []const u8 = "",
    attachment: AttachmentDraft,
};

const AttachmentDraft = union(enum) {
    file: struct {
        relative_path: []const u8,
        label: []const u8,
    },
    session: struct {
        session_id: []const u8,
        label: []const u8,
    },
};

pub const State = struct {
    allocator: std.mem.Allocator,
    focus: Focus,
    mode: Mode,
    prompt_mode: PromptMode,
    scroll: u16,
    sidebar_selected: u32,
    collapsed_projects: std.ArrayList([]u8),
    sidebar_search_active: bool,
    sidebar_query: vaxis.widgets.TextInput,
    pending_delete_session_id: ?[]u8,
    inspector_open: bool,
    prompt: vaxis.widgets.TextInput,
    attachments: std.ArrayList(Attachment),
    overlay: ?PromptOverlay,

    pub fn init(allocator: std.mem.Allocator) State {
        return .{
            .allocator = allocator,
            .focus = .prompt,
            .mode = .insert,
            .prompt_mode = .build,
            .scroll = 0,
            .sidebar_selected = 0,
            .collapsed_projects = .empty,
            .sidebar_search_active = false,
            .sidebar_query = .init(allocator),
            .pending_delete_session_id = null,
            .inspector_open = true,
            .prompt = .init(allocator),
            .attachments = .empty,
            .overlay = null,
        };
    }

    pub fn deinit(self: *State) void {
        self.clearCollapsedProjects();
        self.clearPendingDelete();
        self.clearPromptOverlay();
        self.clearAttachments();
        self.collapsed_projects.deinit(self.allocator);
        self.sidebar_query.deinit();
        self.prompt.deinit();
        self.attachments.deinit(self.allocator);
    }

    pub fn reset(self: *State) void {
        self.prompt.clearAndFree();
        self.focus = .prompt;
        self.mode = .insert;
        self.prompt_mode = .build;
        self.scroll = 0;
        self.sidebar_selected = 0;
        self.clearCollapsedProjects();
        self.sidebar_search_active = false;
        self.sidebar_query.clearAndFree();
        self.clearPendingDelete();
        self.clearPromptOverlay();
        self.clearAttachments();
    }

    pub fn resetForSessionSwitch(self: *State) void {
        self.prompt.clearAndFree();
        self.scroll = 0;
        self.mode = .insert;
        self.prompt_mode = .build;
        self.focus = .prompt;
        self.sidebar_search_active = false;
        self.sidebar_query.clearAndFree();
        self.clearPendingDelete();
        self.clearPromptOverlay();
        self.clearAttachments();
    }

    fn clearCollapsedProjects(self: *State) void {
        for (self.collapsed_projects.items) |id| self.allocator.free(id);
        self.collapsed_projects.clearRetainingCapacity();
    }

    pub fn clearPendingDelete(self: *State) void {
        if (self.pending_delete_session_id) |id| self.allocator.free(id);
        self.pending_delete_session_id = null;
    }

    fn clearPromptOverlay(self: *State) void {
        if (self.overlay) |*overlay| overlay.deinit();
        self.overlay = null;
    }

    fn clearAttachments(self: *State) void {
        for (self.attachments.items) |*attachment| attachment.deinit(self.allocator);
        self.attachments.clearRetainingCapacity();
    }
};

pub const Outcome = enum {
    none,
    back,
    submit,
    sidebar_activate,
    create_sub_session,
    delete_session_requested,
    overlay_attach_selected,
};

pub fn ownsKeyBeforeGlobal(s: *const State, key: vaxis.Key) bool {
    if (s.mode == .insert) {
        if (s.overlay != null) {
            if (key.matches(vaxis.Key.escape, .{}) or key.matches('c', .{ .ctrl = true })) return true;
            if (key.matches(vaxis.Key.enter, .{})) return true;
            if (key.matches(vaxis.Key.down, .{}) or key.matches(vaxis.Key.up, .{})) return true;
            if (key.matches(vaxis.Key.tab, .{ .shift = true })) return true;
            return widgets.textInputOwnsKey(key);
        }
        if (key.matches(vaxis.Key.escape, .{}) or key.matches('c', .{ .ctrl = true })) return true;
        if (key.matches(vaxis.Key.enter, .{}) or key.matches(vaxis.Key.enter, .{ .ctrl = true })) return true;
        if (key.matches(vaxis.Key.tab, .{ .shift = true })) return true;
        if (s.prompt_mode == .plan and (key.matches('@', .{}) or key.matches('#', .{}))) return true;
        if (s.focus != .prompt) return false;
        return widgets.textInputOwnsKey(key);
    }

    if (s.sidebar_search_active) {
        if (key.matches(vaxis.Key.escape, .{}) or key.matches(vaxis.Key.enter, .{})) return true;
        if (key.matches(vaxis.Key.down, .{}) or key.matches(vaxis.Key.up, .{})) return true;
        return widgets.textInputOwnsKey(key);
    }

    if (s.pending_delete_session_id != null) {
        if (key.matches(vaxis.Key.enter, .{}) or key.matches(vaxis.Key.escape, .{})) return true;
    }

    if (key.matches('/', .{}) or key.matches('j', .{}) or key.matches('k', .{})) return true;
    if (key.matches('a', .{}) or key.matches('d', .{}) or key.matches(vaxis.Key.enter, .{})) return true;
    if (key.matches(vaxis.Key.down, .{}) or key.matches(vaxis.Key.up, .{})) return true;
    return false;
}

pub fn handleKey(s: *State, key: vaxis.Key, cfg: *const config.Config) !Outcome {
    if (s.mode == .insert) {
        if (s.overlay != null) return handleOverlayKey(s, key, cfg);
        if (cfg.lookup(.session, key)) |action| {
            if (action == .toggle_prompt_mode) {
                togglePromptMode(s);
                return .none;
            }
        } else if (key.matches(vaxis.Key.tab, .{ .shift = true })) {
            togglePromptMode(s);
            return .none;
        }
        if (s.prompt_mode == .plan and key.matches('@', .{})) {
            try openPromptOverlay(s, .session_picker);
            return .none;
        }
        if (s.prompt_mode == .plan and key.matches('#', .{})) {
            try openPromptOverlay(s, .file_picker);
            return .none;
        }
        if (isInsertExitKey(key)) {
            leaveInsertMode(s);
            return .none;
        }
        if (promptScrollAction(cfg, key)) |action| {
            return handleSessionAction(s, action) orelse .none;
        }
        if (key.matches(vaxis.Key.backspace, .{}) and promptBufferLen(s) == 0 and s.attachments.items.len > 0) {
            removeLastAttachment(s);
            return .none;
        }

        // Plain/modified Enter on the prompt field always submits, regardless
        // of the configured `send_prompt` binding. Most terminals don't
        // deliver Ctrl+Enter distinctly, so relying only on that makes the
        // prompt feel broken.
        if (key.matches(vaxis.Key.enter, .{}) or key.matches(vaxis.Key.enter, .{ .ctrl = true })) {
            return .submit;
        }
        s.focus = .prompt;
        try s.prompt.update(.{ .key_press = key });
        return .none;
    }

    if (s.sidebar_search_active) {
        return handleSidebarSearchKey(s, key);
    }

    if (s.pending_delete_session_id != null and key.matches(vaxis.Key.enter, .{})) {
        return .delete_session_requested;
    }
    if (s.pending_delete_session_id != null and key.matches(vaxis.Key.escape, .{})) {
        s.clearPendingDelete();
        return .none;
    }
    if (key.matches(vaxis.Key.escape, .{})) return .back;
    if (key.matches('i', .{})) {
        enterInsertMode(s);
        return .none;
    }
    if (key.matches('/', .{})) {
        startSidebarSearch(s);
        return .none;
    }
    if (key.matches('j', .{}) or key.matches(vaxis.Key.down, .{})) {
        moveSidebarSelection(s, .next);
        return .none;
    }
    if (key.matches('k', .{}) or key.matches(vaxis.Key.up, .{})) {
        moveSidebarSelection(s, .prev);
        return .none;
    }
    if (key.matches('a', .{})) return .create_sub_session;
    if (key.matches('d', .{})) return .delete_session_requested;

    if (cfg.lookup(.session, key)) |action| {
        if (handleSessionAction(s, action)) |outcome| return outcome;
    }

    return .none;
}

fn handleSidebarSearchKey(s: *State, key: vaxis.Key) !Outcome {
    if (key.matches(vaxis.Key.escape, .{})) {
        s.sidebar_search_active = false;
        s.sidebar_query.clearAndFree();
        s.sidebar_selected = 0;
        return .none;
    }
    if (key.matches(vaxis.Key.enter, .{})) return .sidebar_activate;
    if (key.matches(vaxis.Key.down, .{})) {
        s.sidebar_selected +|= 1;
        return .none;
    }
    if (key.matches(vaxis.Key.up, .{})) {
        s.sidebar_selected -|= 1;
        return .none;
    }
    const before = s.sidebar_query.buf.realLength();
    try s.sidebar_query.update(.{ .key_press = key });
    const after = s.sidebar_query.buf.realLength();
    if (before != after) s.sidebar_selected = 0;
    return .none;
}

fn isInsertExitKey(key: vaxis.Key) bool {
    return key.matches(vaxis.Key.escape, .{}) or key.matches('c', .{ .ctrl = true });
}

fn enterInsertMode(s: *State) void {
    s.mode = .insert;
    s.focus = .prompt;
}

fn leaveInsertMode(s: *State) void {
    s.mode = .normal;
    if (s.focus == .prompt) s.focus = .timeline;
}

fn togglePromptMode(s: *State) void {
    s.prompt_mode = switch (s.prompt_mode) {
        .build => .plan,
        .plan => .build,
    };
    s.clearPromptOverlay();
    s.focus = .prompt;
}

const SidebarDirection = enum { next, prev };

fn startSidebarSearch(s: *State) void {
    s.sidebar_search_active = true;
    s.focus = .sidebar;
    s.sidebar_selected = 0;
    s.clearPendingDelete();
}

fn moveSidebarSelection(s: *State, direction: SidebarDirection) void {
    s.focus = .sidebar;
    s.clearPendingDelete();
    switch (direction) {
        .next => s.sidebar_selected +|= 1,
        .prev => s.sidebar_selected -|= 1,
    }
}

fn openPromptOverlay(s: *State, kind: PromptOverlayKind) !void {
    s.clearPromptOverlay();
    s.overlay = PromptOverlay.init(s.allocator, kind);
    s.focus = .prompt;
}

fn handleOverlayKey(s: *State, key: vaxis.Key, cfg: *const config.Config) !Outcome {
    if (cfg.lookup(.session, key)) |action| {
        if (action == .toggle_prompt_mode) {
            togglePromptMode(s);
            return .none;
        }
    } else if (key.matches(vaxis.Key.tab, .{ .shift = true })) {
        togglePromptMode(s);
        return .none;
    }

    if (key.matches(vaxis.Key.escape, .{}) or key.matches('c', .{ .ctrl = true })) {
        s.clearPromptOverlay();
        return .none;
    }
    if (key.matches(vaxis.Key.enter, .{})) return .overlay_attach_selected;

    if (key.matches(vaxis.Key.down, .{})) {
        if (s.overlay) |*overlay| overlay.selected +|= 1;
        return .none;
    }
    if (key.matches(vaxis.Key.up, .{})) {
        if (s.overlay) |*overlay| overlay.selected -|= 1;
        return .none;
    }

    if (s.overlay) |*overlay| {
        const before = overlay.query.buf.realLength();
        try overlay.query.update(.{ .key_press = key });
        const after = overlay.query.buf.realLength();
        if (before != after) overlay.selected = 0;
    }
    return .none;
}

fn promptBufferLen(s: *const State) usize {
    return s.prompt.buf.realLength();
}

fn removeLastAttachment(s: *State) void {
    if (s.attachments.items.len == 0) return;
    var attachment = s.attachments.pop() orelse return;
    attachment.deinit(s.allocator);
}

fn promptScrollAction(cfg: *const config.Config, key: vaxis.Key) ?config.Action {
    if (!key.mods.ctrl) return null;
    const action = cfg.lookup(.session, key) orelse return null;
    return switch (action) {
        .scroll_down, .scroll_up => action,
        else => null,
    };
}

fn handleSessionAction(s: *State, action: config.Action) ?Outcome {
    return switch (action) {
        .enter_insert => blk: {
            enterInsertMode(s);
            break :blk .none;
        },
        .toggle_prompt_mode => blk: {
            togglePromptMode(s);
            break :blk .none;
        },
        .send_prompt => if (s.mode == .insert) .submit else null,
        .open_item => if (s.focus == .sidebar) .sidebar_activate else null,
        .search_sessions => blk: {
            startSidebarSearch(s);
            break :blk .none;
        },
        .create_sub_session => .create_sub_session,
        .delete_session => .delete_session_requested,
        .next_session => blk: {
            moveSidebarSelection(s, .next);
            break :blk .none;
        },
        .prev_session => blk: {
            moveSidebarSelection(s, .prev);
            break :blk .none;
        },
        .toggle_inspector => blk: {
            s.inspector_open = !s.inspector_open;
            break :blk .none;
        },
        .focus_prompt => blk: {
            s.focus = .prompt;
            break :blk .none;
        },
        .focus_timeline => blk: {
            s.focus = .timeline;
            break :blk .none;
        },
        .focus_sidebar => blk: {
            s.focus = .sidebar;
            break :blk .none;
        },
        .scroll_down => blk: {
            s.scroll -|= timeline_scroll_step;
            break :blk .none;
        },
        .scroll_up => blk: {
            s.scroll +|= timeline_scroll_step;
            break :blk .none;
        },
        else => null,
    };
}

const timeline_scroll_step: u16 = 5;

/// Drain the prompt input into an owned string (caller frees via `allocator`).
pub fn takePrompt(s: *State) ![]const u8 {
    return s.prompt.toOwnedSlice();
}

// ─── render ───────────────────────────────────────────────────────────────

pub fn render(
    a: std.mem.Allocator,
    root: vaxis.Window,
    cfg: *const config.Config,
    p: theme.Palette,
    s: *State,
    session: state.Session,
    projects: []const state.Project,
    sessions: []const state.Session,
    busy: bool,
    tick_phase: u32,
) !void {
    widgets.fillBg(root, p.bg);

    const layout = computeSessionLayout(root.width, root.height, s.inspector_open);

    try drawTopbar(a, root.child(.{ .height = layout.top_h }), p, session);

    const footer = root.child(.{
        .y_off = @intCast(layout.footer_y),
        .height = layout.footer_h,
    });
    try drawFooter(a, footer, p, cfg, s.focus, s.mode);

    try drawContent(a, root, layout, p, s, session, projects, sessions, busy, tick_phase);

    if (layout.prompt_h > 0 and layout.main_w > 0) {
        if (s.overlay != null) {
            try drawPromptOverlay(a, root, layout, p, s, session, projects, sessions);
        }
        const prompt_win = root.child(.{
            .x_off = @intCast(layout.main_x),
            .y_off = @intCast(layout.prompt_y),
            .width = layout.main_w,
            .height = layout.prompt_h,
        });
        drawPrompt(prompt_win, p, s);
    }
}

const SessionLayout = struct {
    top_h: u16,
    footer_h: u16,
    footer_y: u16,
    workspace_y: u16,
    workspace_h: u16,
    sidebar_w: u16,
    main_x: u16,
    main_w: u16,
    inspector_x: u16,
    inspector_w: u16,
    main_content_h: u16,
    prompt_y: u16,
    prompt_h: u16,
};

fn computeSessionLayout(width: u16, height: u16, inspector_open: bool) SessionLayout {
    const top_h: u16 = if (height >= 16) 3 else 2;
    const footer_h: u16 = if (height >= 20) 2 else 1;
    const footer_y: u16 = if (height > footer_h) height - footer_h else 0;
    const workspace_y = top_h;
    const workspace_h: u16 = if (height > top_h + footer_h) height - top_h - footer_h else 0;
    const prompt_h: u16 = if (workspace_h >= 12) 5 else if (workspace_h >= 8) 4 else 0;

    const sidebar_w: u16 = if (width >= 150) 40 else if (width >= 116) 34 else if (width >= 84) 30 else 0;
    const inspector_w: u16 = if (!inspector_open or width < 116) 0 else if (width >= 150) 42 else 34;
    const used_side = sidebar_w + inspector_w;
    const main_w: u16 = if (width > used_side) width - used_side else 0;
    const main_x = sidebar_w;
    const inspector_x = sidebar_w + main_w;
    const main_content_h: u16 = workspace_h -| prompt_h;
    const prompt_y = workspace_y + main_content_h;

    return .{
        .top_h = top_h,
        .footer_h = footer_h,
        .footer_y = footer_y,
        .workspace_y = workspace_y,
        .workspace_h = workspace_h,
        .sidebar_w = sidebar_w,
        .main_x = main_x,
        .main_w = main_w,
        .inspector_x = inspector_x,
        .inspector_w = inspector_w,
        .main_content_h = main_content_h,
        .prompt_y = prompt_y,
        .prompt_h = prompt_h,
    };
}

fn busyStatusLabel(busy: bool, tick_phase: u32) []const u8 {
    if (!busy) return "running";
    return switch (tick_phase % 4) {
        0 => "working",
        1 => "working.",
        2 => "working..",
        else => "working...",
    };
}

fn drawTopbar(_: std.mem.Allocator, bar: vaxis.Window, p: theme.Palette, session: state.Session) !void {
    if (bar.height == 0) return;
    widgets.fillBg(bar, p.surface);

    const left = [_]vaxis.Segment{
        widgets.dotSegment(p.text, p.surface),
        .{ .text = "atelier", .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
        .{ .text = "  /agents", .style = .{ .fg = p.muted, .bg = p.surface } },
        .{ .text = "   Workspace / ", .style = .{ .fg = p.dim, .bg = p.surface } },
        .{ .text = session.project_id, .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
    };
    const row: u16 = if (bar.height > 1) 1 else 0;
    widgets.printLeft(bar, row, 2, &left);

    const right = [_]vaxis.Segment{
        .{ .text = session.model, .style = .{ .fg = p.muted, .bg = p.surface } },
    };
    const right_w: u16 = @intCast(session.model.len);
    widgets.printRight(bar, 0, right_w + 2, &right);

    widgets.hline(bar, bar.height - 1, p.border, p.surface);
}

fn drawFooter(a: std.mem.Allocator, foot: vaxis.Window, p: theme.Palette, cfg: *const config.Config, focus: Focus, mode: Mode) !void {
    widgets.fillBg(foot, p.surface);
    widgets.hline(foot, 0, p.border, p.surface);

    const row: u16 = if (foot.height > 1) 1 else 0;
    const left_text = if (mode == .normal and focus == .sidebar)
        try std.fmt.allocPrint(a, "[/] search    [j/k] agents    [enter] open    [a] new agent    [d] delete    [i] insert", .{})
    else switch (mode) {
        .insert => try std.fmt.allocPrint(a, "[esc] normal    [ctrl+c] normal    [enter] run    [ctrl+u/d] scroll", .{}),
        .normal => switch (focus) {
            .sidebar => try std.fmt.allocPrint(a, "[enter] open/toggle    [i] insert    [p] prompt    [t] timeline    [esc] back", .{}),
            else => blk: {
                const run = "enter";
                const new_session = firstDisplay(cfg.global, "new_session") orelse "ctrl+n";
                const cancel = "esc";
                break :blk try std.fmt.allocPrint(a, "[/] search    [j/k] agents    [i] insert    [{s}] open    [{s}] new session    [{s}] back", .{
                    run, new_session, cancel,
                });
            },
        },
    };
    const left = [_]vaxis.Segment{.{ .text = left_text, .style = .{ .fg = p.dim, .bg = p.surface } }};
    widgets.printLeft(foot, row, 2, &left);

    const right = [_]vaxis.Segment{
        .{ .text = "connected  ", .style = .{ .fg = p.dim, .bg = p.surface } },
        widgets.dotSegment(p.live, p.surface),
    };
    widgets.printRight(foot, row, @intCast("connected  ".len + 2 + 2), &right);
}

fn firstDisplay(bindings: []const config.Binding, name: []const u8) ?[]const u8 {
    for (bindings) |b| {
        if (std.mem.eql(u8, @tagName(b.action), name)) return b.display;
    }
    return null;
}

fn clippedText(text: []const u8, max_width: u16) []const u8 {
    if (max_width == 0) return "";
    var byte_end: usize = 0;
    var cols: u16 = 0;
    while (byte_end < text.len and cols < max_width) {
        const n = std.unicode.utf8ByteSequenceLength(text[byte_end]) catch 1;
        const step: usize = @intCast(n);
        if (byte_end + step > text.len) break;
        byte_end += step;
        cols += 1;
    }
    if (byte_end >= text.len) return text;
    return text[0..byte_end];
}

fn printClipped(
    win: vaxis.Window,
    row: u16,
    col: u16,
    max_width: u16,
    text: []const u8,
    style: vaxis.Cell.Style,
) void {
    if (row >= win.height or col >= win.width or max_width == 0) return;
    const available = @min(max_width, win.width - col);
    const seg = [_]vaxis.Segment{
        .{ .text = clippedText(text, available), .style = style },
    };
    widgets.printLeft(win, row, col, &seg);
}

// ─── content: sidebar + main + inspector ──────────────────────────────────

fn drawContent(
    a: std.mem.Allocator,
    root: vaxis.Window,
    layout: SessionLayout,
    p: theme.Palette,
    s: *State,
    session: state.Session,
    projects: []const state.Project,
    sessions: []const state.Session,
    busy: bool,
    tick_phase: u32,
) !void {
    if (layout.workspace_h == 0) return;

    if (layout.sidebar_w > 0) {
        const sb = root.child(.{
            .x_off = 0,
            .y_off = @intCast(layout.workspace_y),
            .width = layout.sidebar_w,
            .height = layout.workspace_h,
        });
        try drawSidebar(a, sb, p, s, projects, sessions, session);
    }

    if (layout.main_w > 0 and layout.main_content_h > 0) {
        const main = root.child(.{
            .x_off = @intCast(layout.main_x),
            .y_off = @intCast(layout.workspace_y),
            .width = layout.main_w,
            .height = layout.main_content_h,
        });
        try drawMain(a, main, p, s, session, busy, tick_phase);
    }

    if (layout.inspector_w > 0) {
        const insp = root.child(.{
            .x_off = @intCast(layout.inspector_x),
            .y_off = @intCast(layout.workspace_y),
            .width = layout.inspector_w,
            .height = layout.workspace_h,
        });
        drawInspector(insp, p, session);
    }
}

// ─── sidebar ──────────────────────────────────────────────────────────────

fn drawSidebar(
    a: std.mem.Allocator,
    sb: vaxis.Window,
    p: theme.Palette,
    s: *State,
    projects: []const state.Project,
    sessions: []const state.Session,
    current: state.Session,
) !void {
    widgets.fillBg(sb, p.bg);
    if (sb.width == 0) return;
    const rows = try buildSidebarRows(a, s, projects, sessions, current);
    clampSidebarSelection(s, rows);

    var y: u16 = 2;
    const header = [_]vaxis.Segment{
        .{ .text = "Projects", .style = .{ .fg = p.dim, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(sb, y, 2, &header);
    if (sb.width > 12) {
        const new_btn = [_]vaxis.Segment{
            .{ .text = " + new ", .style = .{ .fg = p.text, .bg = p.surface_select, .bold = true } },
        };
        widgets.printLeft(sb, y, sb.width - 9, &new_btn);
    }
    y += 2;

    const search_win = sb.child(.{ .x_off = 2, .y_off = @intCast(y), .width = sb.width -| 4, .height = 1 });
    widgets.fillBg(search_win, p.surface);
    if (s.sidebar_search_active) {
        const prefix = [_]vaxis.Segment{
            .{ .text = "⌕ ", .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
        };
        widgets.printLeft(search_win, 0, 1, &prefix);
        const input = search_win.child(.{ .x_off = 3, .width = search_win.width -| 4, .height = 1 });
        s.sidebar_query.drawWithStyle(input, .{ .fg = p.text, .bg = p.surface });
    } else {
        const search = [_]vaxis.Segment{
            .{ .text = "⌕ Search sessions…  /", .style = .{ .fg = p.label, .bg = p.surface } },
        };
        widgets.printLeft(search_win, 0, 1, &search);
    }
    y += 2;

    var selectable_seen: u32 = 0;
    for (rows) |row| {
        if (y >= sb.height -| 1) break;
        switch (row.kind) {
            .section => {
                const seg = [_]vaxis.Segment{
                    .{ .text = row.section, .style = .{ .fg = p.label, .bg = p.bg, .bold = true } },
                };
                widgets.printLeft(sb, y, 2, &seg);
            },
            .project => drawSidebarProjectRow(a, sb, p, s, row.project.?, sessions, current, row.expanded, false, y),
            .session => {
                drawSidebarSessionRow(a, sb, p, s, row.session.?, current, selectable_seen == s.sidebar_selected, y);
                selectable_seen += 1;
            },
        }
        y += 1;
    }

    var by: u16 = 0;
    while (by < sb.height) : (by += 1) {
        sb.writeCell(sb.width - 1, by, .{
            .char = .{ .grapheme = "│", .width = 1 },
            .style = .{ .fg = p.border, .bg = p.bg },
        });
    }
}

const SidebarRowKind = enum { section, project, session };

const SidebarRow = struct {
    kind: SidebarRowKind,
    section: []const u8 = "",
    project: ?state.Project = null,
    session: ?state.Session = null,
    expanded: bool = false,
};

fn buildSidebarRows(
    a: std.mem.Allocator,
    s: *const State,
    projects: []const state.Project,
    sessions: []const state.Session,
    current: state.Session,
) ![]SidebarRow {
    var rows: std.ArrayList(SidebarRow) = .empty;
    const raw_query = try sidebarSearchQuery(a, s);
    const query = std.mem.trim(u8, raw_query, " \t\r\n");
    var wrote_active = false;
    for (projects) |proj| {
        if (proj.status != .active) continue;
        const before = rows.items.len;
        const appended = try appendProjectSidebarRows(a, &rows, s, proj, sessions, current, true, query);
        if (appended and !wrote_active) {
            try rows.insert(a, before, .{ .kind = .section, .section = "ACTIVE" });
            wrote_active = true;
        }
    }

    var wrote_archived = false;
    for (projects) |proj| {
        if (proj.status == .active) continue;
        const before = rows.items.len;
        const appended = try appendProjectSidebarRows(a, &rows, s, proj, sessions, current, false, query);
        if (appended and !wrote_archived) {
            try rows.insert(a, before, .{ .kind = .section, .section = "ARCHIVED" });
            wrote_archived = true;
        }
    }

    return rows.toOwnedSlice(a);
}

fn sidebarSearchQuery(a: std.mem.Allocator, s: *const State) ![]const u8 {
    if (!s.sidebar_search_active) return "";
    return try std.fmt.allocPrint(a, "{s}{s}", .{ s.sidebar_query.buf.firstHalf(), s.sidebar_query.buf.secondHalf() });
}

fn appendProjectSidebarRows(
    a: std.mem.Allocator,
    rows: *std.ArrayList(SidebarRow),
    s: *const State,
    proj: state.Project,
    sessions: []const state.Session,
    current: state.Session,
    running_only: bool,
    query: []const u8,
) !bool {
    const expanded = query.len > 0 or !isProjectCollapsed(s, proj.id);
    const project_row_index = rows.items.len;
    try rows.append(a, .{ .kind = .project, .project = proj, .expanded = expanded });
    if (!expanded) return query.len == 0;

    var appended_session = false;
    for (sessions) |sess| {
        if (!std.mem.eql(u8, sess.project_id, proj.id)) continue;
        if (running_only and sess.status != .running) continue;
        if (!try sessionMatchesQuery(a, sess, proj, query)) continue;
        try rows.append(a, .{ .kind = .session, .session = sess });
        appended_session = true;
    }

    // If the current session is no longer running, still keep it visible under
    // its project so users can orient themselves after a status transition.
    if (running_only and std.mem.eql(u8, current.project_id, proj.id) and current.status != .running and try sessionMatchesQuery(a, current, proj, query)) {
        try rows.append(a, .{ .kind = .session, .session = current });
        appended_session = true;
    }

    if (query.len > 0 and !appended_session) {
        _ = rows.orderedRemove(project_row_index);
        return false;
    }
    return true;
}

fn sessionMatchesQuery(a: std.mem.Allocator, sess: state.Session, proj: state.Project, query: []const u8) !bool {
    if (query.len == 0) return true;
    const preview = try sidebarSessionPreview(a, sess);
    return fuzzyContains(sess.title, query) or
        fuzzyContains(sess.backend, query) or
        fuzzyContains(sess.model, query) or
        fuzzyContains(preview, query) or
        fuzzyContains(proj.name, query);
}

fn fuzzyContains(haystack: []const u8, needle: []const u8) bool {
    if (needle.len == 0) return true;
    var j: usize = 0;
    for (haystack) |c| {
        if (j >= needle.len) return true;
        if (std.ascii.toLower(c) == std.ascii.toLower(needle[j])) j += 1;
    }
    return j >= needle.len;
}

fn sidebarSessionPreview(a: std.mem.Allocator, sess: state.Session) ![]const u8 {
    if (firstUserMessage(sess)) |message| {
        const normalized = try normalizeSingleLine(a, message);
        if (normalized.len > 0) return normalized;
    }
    if (sess.title.len > 0) return try normalizeSingleLine(a, sess.title);
    if (sess.status_text.len > 0) return try normalizeSingleLine(a, sess.status_text);
    return try a.dupe(u8, "(no initial task)");
}

fn firstUserMessage(sess: state.Session) ?[]const u8 {
    for (sess.log) |entry| {
        if (entry.kind == .user) return entry.content;
    }
    return null;
}

fn normalizeSingleLine(a: std.mem.Allocator, text: []const u8) ![]const u8 {
    var out: std.ArrayList(u8) = .empty;
    defer out.deinit(a);

    var pending_space = false;
    for (text) |c| {
        if (std.ascii.isWhitespace(c)) {
            pending_space = out.items.len > 0;
            continue;
        }
        if (pending_space) {
            try out.append(a, ' ');
            pending_space = false;
        }
        try out.append(a, c);
    }
    return try out.toOwnedSlice(a);
}

fn drawSidebarProjectRow(
    a: std.mem.Allocator,
    sb: vaxis.Window,
    p: theme.Palette,
    s: *const State,
    proj: state.Project,
    sessions: []const state.Session,
    current: state.Session,
    expanded: bool,
    selected: bool,
    y: u16,
) void {
    const active_n = countProjectSessions(sessions, proj.id, .running);
    const active_text = std.fmt.allocPrint(a, "{d} agent{s}", .{ active_n, plural(active_n) }) catch "";
    const is_project_current = std.mem.eql(u8, proj.id, current.project_id);
    const row_bg = if (selected and s.focus == .sidebar) p.surface_select else p.bg;
    fillSidebarRow(sb, y, row_bg);
    const prefix = [_]vaxis.Segment{
        .{ .text = if (expanded) "▾ " else "› ", .style = .{ .fg = p.dim, .bg = row_bg } },
        .{ .text = proj.name, .style = .{ .fg = if (is_project_current or selected) p.text else p.muted, .bg = row_bg, .bold = is_project_current or selected } },
    };
    widgets.printLeft(sb, y, 2, &prefix);
    if (sb.width > active_text.len + 5) {
        const pill = [_]vaxis.Segment{
            .{ .text = active_text, .style = .{ .fg = p.text, .bg = p.surface_select } },
        };
        widgets.printLeft(sb, y, sb.width - @as(u16, @intCast(active_text.len)) - 3, &pill);
    }
    const path_x: u16 = @min(sb.width, 5 + @as(u16, @intCast(proj.name.len)));
    const right_limit: u16 = if (sb.width > active_text.len + 6) sb.width - @as(u16, @intCast(active_text.len)) - 5 else sb.width -| 2;
    const path_w: u16 = if (right_limit > path_x) right_limit - path_x else 0;
    printClipped(sb, y, path_x, path_w, proj.path, .{ .fg = p.label, .bg = row_bg });
}

fn drawSidebarSessionRow(
    a: std.mem.Allocator,
    sb: vaxis.Window,
    p: theme.Palette,
    s: *const State,
    sess: state.Session,
    current: state.Session,
    selected: bool,
    y: u16,
) void {
    const is_current = std.mem.eql(u8, sess.id, current.id);
    const row_bg = if ((selected and s.focus == .sidebar) or is_current) p.surface_select else p.bg;
    fillSidebarRow(sb, y, row_bg);
    const dot_fg = if (sess.status == .running) p.live else p.inactive;
    const label = if (sess.backend.len > 0) sess.backend else sess.model;
    const row = [_]vaxis.Segment{
        .{ .text = if (is_current) "  ● " else "    ● ", .style = .{ .fg = dot_fg, .bg = row_bg } },
        .{ .text = label, .style = .{ .fg = p.muted, .bg = row_bg, .bold = selected or is_current } },
        .{ .text = "  ", .style = .{ .bg = row_bg } },
    };
    widgets.printLeft(sb, y, 2, &row);

    const preview = sidebarSessionPreview(a, sess) catch sess.title;
    const preview_x: u16 = @min(sb.width, 8 + @as(u16, @intCast(label.len)));
    const preview_w: u16 = if (sb.width > preview_x + 2)
        sb.width - preview_x - 2
    else
        0;
    printClipped(sb, y, preview_x, preview_w, preview, .{ .fg = p.text, .bg = row_bg, .bold = selected or is_current });
}

fn fillSidebarRow(sb: vaxis.Window, y: u16, bg: theme.Color) void {
    if (y >= sb.height) return;
    var x: u16 = 1;
    while (x + 1 < sb.width) : (x += 1) {
        sb.writeCell(x, y, .{ .char = .{ .grapheme = " ", .width = 1 }, .style = .{ .bg = bg } });
    }
}

pub fn activateSidebarSelection(
    a: std.mem.Allocator,
    s: *State,
    projects: []const state.Project,
    sessions: []const state.Session,
    current: state.Session,
) !?[]const u8 {
    return selectedSidebarSessionId(a, s, projects, sessions, current);
}

pub fn selectedSidebarSessionId(
    a: std.mem.Allocator,
    s: *State,
    projects: []const state.Project,
    sessions: []const state.Session,
    current: state.Session,
) !?[]const u8 {
    const rows = try buildSidebarRows(a, s, projects, sessions, current);
    clampSidebarSelection(s, rows);
    const row = selectedSidebarRow(rows, s.sidebar_selected) orelse return null;
    return if (row.session) |sess| sess.id else null;
}

pub fn requestDelete(s: *State, session_id: []const u8) !bool {
    if (s.pending_delete_session_id) |pending| {
        if (std.mem.eql(u8, pending, session_id)) return true;
    }
    s.clearPendingDelete();
    s.pending_delete_session_id = try s.allocator.dupe(u8, session_id);
    return false;
}

fn selectedSidebarRow(rows: []const SidebarRow, selected: u32) ?SidebarRow {
    var seen: u32 = 0;
    for (rows) |row| {
        if (!isSelectableSidebarRow(row)) continue;
        if (seen == selected) return row;
        seen += 1;
    }
    return null;
}

fn clampSidebarSelection(s: *State, rows: []const SidebarRow) void {
    const count = sidebarSelectableCount(rows);
    if (count == 0) {
        s.sidebar_selected = 0;
    } else if (s.sidebar_selected >= count) {
        s.sidebar_selected = count - 1;
    }
}

fn sidebarSelectableCount(rows: []const SidebarRow) u32 {
    var count: u32 = 0;
    for (rows) |row| {
        if (isSelectableSidebarRow(row)) count += 1;
    }
    return count;
}

fn isSelectableSidebarRow(row: SidebarRow) bool {
    return row.kind == .session;
}

fn isProjectCollapsed(s: *const State, project_id: []const u8) bool {
    for (s.collapsed_projects.items) |id| {
        if (std.mem.eql(u8, id, project_id)) return true;
    }
    return false;
}

fn toggleCollapsedProject(s: *State, project_id: []const u8) !void {
    for (s.collapsed_projects.items, 0..) |id, idx| {
        if (std.mem.eql(u8, id, project_id)) {
            s.allocator.free(id);
            _ = s.collapsed_projects.orderedRemove(idx);
            return;
        }
    }
    try s.collapsed_projects.append(s.allocator, try s.allocator.dupe(u8, project_id));
}

fn countProjectSessions(sessions: []const state.Session, project_id: []const u8, status: state.SessionStatus) u32 {
    var n: u32 = 0;
    for (sessions) |s| {
        if (s.status == status and std.mem.eql(u8, s.project_id, project_id)) n += 1;
    }
    return n;
}

fn plural(n: u32) []const u8 {
    return if (n == 1) "" else "s";
}

// ─── main pane ────────────────────────────────────────────────────────────

fn drawMain(a: std.mem.Allocator, main: vaxis.Window, p: theme.Palette, s: *State, session: state.Session, busy: bool, tick_phase: u32) !void {
    widgets.fillBg(main, p.bg);

    const header_h: u16 = if (main.height >= 8) 6 else @min(@as(u16, 5), main.height);
    const header = main.child(.{ .height = header_h });
    try drawMainHeader(a, header, p, session);

    const timeline_y: u16 = header_h;
    const timeline_h: u16 = main.height -| timeline_y;
    if (timeline_h == 0) return;
    const timeline = main.child(.{ .y_off = @intCast(timeline_y), .height = timeline_h });
    try drawTimeline(a, timeline, p, s, session, busy, tick_phase);
}

fn drawMainHeader(a: std.mem.Allocator, h: vaxis.Window, p: theme.Palette, session: state.Session) !void {
    widgets.fillBg(h, p.bg);
    const overline = [_]vaxis.Segment{
        .{ .text = "SESSION", .style = .{ .fg = p.label, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(h, 1, 4, &overline);

    const pause_btn = [_]vaxis.Segment{
        .{ .text = " Pause ", .style = .{ .fg = p.text, .bg = p.surface_select } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = " Send task ↵ ", .style = .{ .fg = p.bg, .bg = p.text, .bold = true } },
    };
    const btn_w: u16 = @intCast(" Pause ".len + 2 + " Send task ↵ ".len);
    widgets.printRight(h, 2, btn_w + 4, &pause_btn);

    const title_w: u16 = if (h.width > btn_w + 10) h.width - btn_w - 10 else h.width -| 8;
    printClipped(h, 2, 4, title_w, session.title, .{ .fg = p.text, .bg = p.bg, .bold = true });

    const tokens_text = try std.fmt.allocPrint(a, "tokens {d}", .{session.tokens});
    const meta_text = try std.fmt.allocPrint(a, "model {s}    branch {s}    {s}", .{ session.model, session.branch, tokens_text });
    printClipped(h, 4, 4, h.width -| 8, meta_text, .{ .fg = p.dim, .bg = p.bg });
    if (h.height > 0) widgets.hline(h, h.height - 1, p.border, p.bg);
}

fn drawTimeline(a: std.mem.Allocator, tl: vaxis.Window, p: theme.Palette, s: *State, session: state.Session, busy: bool, tick_phase: u32) !void {
    widgets.fillBg(tl, p.bg);

    if (tl.height < 4) return;
    const entries = try timelineEntries(a, session.log);

    const activity = [_]vaxis.Segment{
        .{ .text = "Activity", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = try std.fmt.allocPrint(a, "{d}", .{entries.len}), .style = .{ .fg = p.label, .bg = p.bg } },
    };
    widgets.printLeft(tl, 1, 4, &activity);
    const tabs_w: u16 = @intCast(" Log  Diff  Files ".len + 4);
    const tabs = [_]vaxis.Segment{
        .{ .text = " Log ", .style = .{ .fg = p.text, .bg = p.surface_select, .bold = true } },
        .{ .text = " Diff ", .style = .{ .fg = p.dim, .bg = p.surface } },
        .{ .text = " Files ", .style = .{ .fg = p.dim, .bg = p.surface } },
    };
    widgets.printRight(tl, 1, tabs_w, &tabs);

    widgets.hline(tl, 2, p.border, p.bg);

    const gutter = timelineGutter();
    const content_w: u16 = tl.width -| (gutter.content_x + 4);
    if (content_w < 10) return;

    const viewport_h = tl.height -| 4;
    const loader_h: u16 = if (busy and viewport_h > 1) 2 else if (busy and viewport_h > 0) 1 else 0;
    const entries_viewport_h = viewport_h -| loader_h;
    const total_h = try timelineContentHeight(a, entries, content_w);
    clampTimelineScrollRows(&s.scroll, total_h, entries_viewport_h);
    const viewport = timelineViewport(total_h, entries_viewport_h, s.scroll);
    if (entries.len > 1 and tl.width > tabs_w + 16) {
        const pos = if (s.scroll == 0)
            try std.fmt.allocPrint(a, "latest", .{})
        else
            try std.fmt.allocPrint(a, "{d}/{d}", .{ viewport.bottom, total_h });
        const pos_w: u16 = @intCast(pos.len);
        const pos_x = tl.width - tabs_w - pos_w - 6;
        const pos_seg = [_]vaxis.Segment{
            .{ .text = pos, .style = .{ .fg = p.label, .bg = p.bg } },
        };
        widgets.printLeft(tl, 1, pos_x, &pos_seg);
    }

    const viewport_win = tl.child(.{ .y_off = 4, .height = entries_viewport_h });
    var row: u16 = 0;
    for (entries, 0..) |entry, i| {
        const block_h: u16 = try heightOf(a, entry, content_w);
        const block_start = row;
        if (timelineEntryVisibility(block_start, block_h, viewport)) |vis| {
            const entry_win = viewport_win.child(.{
                .y_off = @intCast(vis.draw_y),
                .height = vis.height,
            });
            try drawTimelineEntry(a, entry_win, p, vis.clip_top, gutter, content_w, session.backend, entry);
        }
        row +|= block_h;
        if (i + 1 < entries.len) row +|= 1;
    }

    if (loader_h > 0) {
        const loader_win = tl.child(.{ .y_off = @intCast(4 + entries_viewport_h), .height = loader_h });
        drawTimelineLoader(loader_win, p, gutter, session.backend, tick_phase);
    }
}

fn drawTimelineLoader(tl: vaxis.Window, p: theme.Palette, gutter: TimelineGutter, backend: []const u8, tick_phase: u32) void {
    if (tl.height == 0) return;
    widgets.fillBg(tl, p.bg);
    const row: u16 = if (tl.height > 1) 1 else 0;
    if (gutter.rail_col < tl.width) {
        var y: u16 = 0;
        while (y < tl.height) : (y += 1) {
            const glyph = if (y == row) "●" else "│";
            const fg = if (y == row) p.live else p.inactive;
            tl.writeCell(gutter.rail_col, y, .{
                .char = .{ .grapheme = glyph, .width = 1 },
                .style = .{ .fg = fg, .bg = p.bg },
            });
        }
    }

    const label = timelineLabel(.agent, backend);
    const status = busyStatusLabel(true, tick_phase);
    const segs = [_]vaxis.Segment{
        .{ .text = label, .style = .{ .fg = p.live, .bg = p.bg, .bold = true } },
        .{ .text = "  ", .style = .{ .bg = p.bg } },
        .{ .text = status, .style = .{ .fg = p.dim, .bg = p.bg } },
    };
    widgets.printLeft(tl, row, gutter.content_x, &segs);
}

fn visibleTimelineEntries(a: std.mem.Allocator, log: []const state.LogEntry) ![]state.LogEntry {
    var out: std.ArrayList(state.LogEntry) = .empty;
    for (log) |entry| {
        if (!isHiddenTimelineEntry(entry)) try out.append(a, entry);
    }
    return out.toOwnedSlice(a);
}

fn timelineEntries(a: std.mem.Allocator, log: []const state.LogEntry) ![]state.LogEntry {
    var out: std.ArrayList(state.LogEntry) = .empty;
    for (log) |entry| {
        if (isHiddenTimelineEntry(entry)) continue;
        if (entry.kind == .agent and out.items.len > 0 and out.items[out.items.len - 1].kind == .agent) {
            const last = &out.items[out.items.len - 1];
            last.content = try std.fmt.allocPrint(a, "{s}\n{s}", .{ last.content, entry.content });
            if (last.meta.len == 0 and entry.meta.len > 0) last.meta = entry.meta;
            continue;
        }
        try out.append(a, entry);
    }
    return out.toOwnedSlice(a);
}

fn clampTimelineScrollRows(scroll: *u16, total_h: u16, viewport_h: u16) void {
    const max_scroll = total_h -| viewport_h;
    if (scroll.* > max_scroll) scroll.* = max_scroll;
}

pub fn sessionBusy(log: []const state.LogEntry) bool {
    var last_user: ?usize = null;
    var last_complete: ?usize = null;
    for (log, 0..) |entry, idx| {
        switch (entry.kind) {
            .user => last_user = idx,
            .complete => last_complete = idx,
            else => {},
        }
    }
    const user_idx = last_user orelse return false;
    const complete_idx = last_complete orelse return true;
    return user_idx > complete_idx;
}

fn isHiddenTimelineEntry(entry: state.LogEntry) bool {
    if (entry.kind == .complete) return true;
    const content = std.mem.trim(u8, entry.content, " \t\r\n");
    return std.mem.eql(u8, content, "Turn complete.") or std.mem.eql(u8, content, "Turn complete");
}

const TimelineViewport = struct {
    top: u16,
    bottom: u16,
    total: u16,
    max_scroll: u16,
};

const VisibleTimelineEntry = struct {
    draw_y: u16,
    clip_top: u16,
    height: u16,
};

fn timelineContentHeight(a: std.mem.Allocator, entries: []const state.LogEntry, content_w: u16) !u16 {
    var total: u16 = 0;
    for (entries, 0..) |entry, i| {
        total +|= try heightOf(a, entry, content_w);
        if (i + 1 < entries.len) total +|= 1;
    }
    return total;
}

fn timelineViewport(total_h: u16, viewport_h: u16, scroll_from_bottom: u16) TimelineViewport {
    if (total_h == 0 or viewport_h == 0) return .{
        .top = 0,
        .bottom = 0,
        .total = total_h,
        .max_scroll = 0,
    };
    const max_scroll = total_h -| viewport_h;
    const scroll = @min(scroll_from_bottom, max_scroll);
    const top = max_scroll - scroll;
    const bottom = @min(total_h, top +| viewport_h);
    return .{
        .top = top,
        .bottom = bottom,
        .total = total_h,
        .max_scroll = max_scroll,
    };
}

fn timelineEntryVisibility(block_start: u16, block_h: u16, viewport: TimelineViewport) ?VisibleTimelineEntry {
    if (block_h == 0 or viewport.bottom <= viewport.top) return null;
    const block_end = block_start +| block_h;
    const visible_top = @max(block_start, viewport.top);
    const visible_bottom = @min(block_end, viewport.bottom);
    if (visible_top >= visible_bottom) return null;
    return .{
        .draw_y = visible_top - viewport.top,
        .clip_top = visible_top - block_start,
        .height = visible_bottom - visible_top,
    };
}

const TimelineGutter = struct {
    time_col: u16,
    time_w: u16,
    rail_col: u16,
    content_x: u16,
};

fn timelineGutter() TimelineGutter {
    return .{
        .time_col = 2,
        .time_w = 5,
        .rail_col = 11,
        .content_x = 15,
    };
}

fn heightOf(a: std.mem.Allocator, entry: state.LogEntry, w: u16) !u16 {
    // 1 line label + wrapped content lines
    const body_w: u16 = if (entry.kind == .reasoning) w else w -| 6;
    const wrapped = try markdownLineCount(a, entry.content, body_w);
    if (entry.kind == .reasoning) return 1 + wrapped;
    const body_h: u16 = @max(@as(u16, 4), wrapped + 2);
    return 1 + body_h;
}

const TimelineVisual = struct {
    label: []const u8,
    dot: theme.Color,
    label_fg: theme.Color,
    body_fg: theme.Color,
    card_bg: theme.Color,
    border: theme.Color,
    boxed: bool,
    italic: bool = false,
};

fn timelineVisual(p: theme.Palette, kind: state.LogKind) TimelineVisual {
    return switch (kind) {
        .user => .{
            .label = "YOU",
            .dot = p.text,
            .label_fg = p.dim,
            .body_fg = p.text,
            .card_bg = p.surface,
            .border = p.border,
            .boxed = true,
        },
        .agent => .{
            .label = "AGENT",
            .dot = p.live,
            .label_fg = p.live,
            .body_fg = p.text,
            .card_bg = p.terminal_bg,
            .border = p.terminal_border,
            .boxed = true,
        },
        .tool => .{
            .label = "TOOL",
            .dot = p.accent_purple,
            .label_fg = p.accent_purple,
            .body_fg = p.text,
            .card_bg = p.terminal_bg,
            .border = p.terminal_border,
            .boxed = true,
        },
        .complete => .{
            .label = "COMPLETE",
            .dot = p.live,
            .label_fg = p.live,
            .body_fg = p.text,
            .card_bg = p.surface_select,
            .border = p.border,
            .boxed = true,
        },
        .reasoning => .{
            .label = "REASONING",
            .dot = p.muted,
            .label_fg = p.dim,
            .body_fg = p.muted,
            .card_bg = p.bg,
            .border = p.border,
            .boxed = false,
            .italic = true,
        },
    };
}

fn timelineLabel(kind: state.LogKind, backend: []const u8) []const u8 {
    return switch (kind) {
        .user => "YOU",
        .agent => if (backend.len > 0) backend else "agent",
        .reasoning => "REASONING",
        .tool => "TOOL",
        .complete => "COMPLETE",
    };
}

fn drawTimelineEntry(a: std.mem.Allocator, tl: vaxis.Window, p: theme.Palette, clip_top: u16, gutter: TimelineGutter, content_w: u16, backend: []const u8, entry: state.LogEntry) !void {
    if (tl.height == 0) return;
    const visual = timelineVisual(p, entry.kind);
    const block_h = try heightOf(a, entry, content_w);
    drawTimelineRail(tl, gutter.rail_col, clip_top, block_h, visual.dot, p);

    if (visibleEntryRow(0, clip_top, tl.height)) |label_row| {
        const time_text = try formatTimeOfDay(a, entry.timestamp_ms);
        const time_seg = [_]vaxis.Segment{
            .{ .text = time_text, .style = .{ .fg = p.dim, .bg = p.bg } },
        };
        widgets.printLeft(tl, label_row, gutter.time_col, &time_seg);

        tl.writeCell(gutter.rail_col, label_row, .{
            .char = .{ .grapheme = "●", .width = 1 },
            .style = .{ .fg = visual.dot, .bg = p.bg },
        });

        const label = timelineLabel(entry.kind, backend);
        const label_seg = [_]vaxis.Segment{
            .{ .text = label, .style = .{ .fg = visual.label_fg, .bg = p.bg, .bold = true } },
        };
        widgets.printLeft(tl, label_row, gutter.content_x, &label_seg);

        if (entry.meta.len > 0) {
            const meta_seg = [_]vaxis.Segment{
                .{ .text = "  · ", .style = .{ .fg = p.border, .bg = p.bg } },
                .{ .text = entry.meta, .style = .{ .fg = p.dim, .bg = p.bg } },
            };
            widgets.printLeft(tl, label_row, gutter.content_x + @as(u16, @intCast(label.len)), &meta_seg);
        }
    }

    const card_top: u16 = 1;
    const full_card_h: u16 = block_h -| card_top;
    if (visual.boxed and full_card_h > 0) {
        if (visibleSubrange(card_top, full_card_h, clip_top, tl.height)) |card_vis| {
            const card = tl.child(.{
                .x_off = @intCast(gutter.content_x),
                .y_off = @intCast(card_vis.draw_y),
                .width = content_w,
                .height = card_vis.height,
            });
            widgets.fillBg(card, visual.card_bg);
            drawClippedCardBorder(card, card_vis.clip_top, full_card_h, visual.border, visual.card_bg);
            if (full_card_h > 2 and card_vis.clip_top <= 1 and card_vis.clip_top + card_vis.height > 1 and card.width > 1) {
                card.writeCell(1, 1 - card_vis.clip_top, .{
                    .char = .{ .grapheme = "▌", .width = 1 },
                    .style = .{ .fg = visual.dot, .bg = visual.card_bg },
                });
            }
        }
    }

    const body_top: u16 = if (visual.boxed) 2 else 1;
    const body_x: u16 = if (visual.boxed) gutter.content_x + 3 else gutter.content_x;
    const body_w: u16 = if (visual.boxed) content_w -| 6 else content_w;
    const body_h: u16 = if (visual.boxed) block_h -| 3 else block_h -| 1;
    if (body_w == 0 or body_h == 0) return;

    if (visibleSubrange(body_top, body_h, clip_top, tl.height)) |body_vis| {
        const card_style: vaxis.Cell.Style = .{ .fg = visual.body_fg, .bg = visual.card_bg, .italic = visual.italic };
        const body_win = tl.child(.{
            .x_off = @intCast(body_x),
            .y_off = @intCast(body_vis.draw_y),
            .width = body_w,
            .height = body_vis.height,
        });
        const lines = try renderMarkdownLines(a, entry.content, body_w);
        drawMarkdownLinesFrom(body_win, p, visual, card_style, lines, body_vis.clip_top);
    }
}

const VisibleSubrange = struct {
    draw_y: u16,
    clip_top: u16,
    height: u16,
};

fn visibleSubrange(start: u16, height: u16, clip_top: u16, viewport_h: u16) ?VisibleSubrange {
    if (height == 0 or viewport_h == 0) return null;
    const end = start +| height;
    const clip_bottom = clip_top +| viewport_h;
    const visible_top = @max(start, clip_top);
    const visible_bottom = @min(end, clip_bottom);
    if (visible_top >= visible_bottom) return null;
    return .{
        .draw_y = visible_top - clip_top,
        .clip_top = visible_top - start,
        .height = visible_bottom - visible_top,
    };
}

fn visibleEntryRow(row: u16, clip_top: u16, viewport_h: u16) ?u16 {
    const clip_bottom = clip_top +| viewport_h;
    if (row < clip_top or row >= clip_bottom) return null;
    return row - clip_top;
}

fn drawTimelineRail(tl: vaxis.Window, col: u16, clip_top: u16, block_h: u16, dot: theme.Color, p: theme.Palette) void {
    if (col >= tl.width) return;
    var local_row: u16 = 0;
    while (local_row < tl.height) : (local_row += 1) {
        const full_row = clip_top +| local_row;
        if (full_row >= block_h) break;
        if (full_row == 0) {
            tl.writeCell(col, local_row, .{
                .char = .{ .grapheme = "●", .width = 1 },
                .style = .{ .fg = dot, .bg = p.bg },
            });
            continue;
        }
        tl.writeCell(col, local_row, .{
            .char = .{ .grapheme = "│", .width = 1 },
            .style = .{ .fg = p.inactive, .bg = p.bg },
        });
    }
}

fn drawClippedCardBorder(card: vaxis.Window, clip_top: u16, full_h: u16, fg: theme.Color, bg: theme.Color) void {
    if (card.width < 2 or card.height == 0 or full_h == 0) return;
    var row: u16 = 0;
    while (row < card.height) : (row += 1) {
        card.writeCell(0, row, .{ .char = .{ .grapheme = "│", .width = 1 }, .style = .{ .fg = fg, .bg = bg } });
        card.writeCell(card.width - 1, row, .{ .char = .{ .grapheme = "│", .width = 1 }, .style = .{ .fg = fg, .bg = bg } });
    }

    if (clip_top == 0) {
        drawCardHorizontal(card, 0, "╭", "╮", fg, bg);
    }
    if (clip_top + card.height >= full_h) {
        drawCardHorizontal(card, card.height - 1, "╰", "╯", fg, bg);
    }
}

fn drawCardHorizontal(card: vaxis.Window, row: u16, left: []const u8, right: []const u8, fg: theme.Color, bg: theme.Color) void {
    if (card.width < 2 or row >= card.height) return;
    const style: vaxis.Cell.Style = .{ .fg = fg, .bg = bg };
    card.writeCell(0, row, .{ .char = .{ .grapheme = left, .width = 1 }, .style = style });
    var x: u16 = 1;
    while (x + 1 < card.width) : (x += 1) {
        card.writeCell(x, row, .{ .char = .{ .grapheme = "─", .width = 1 }, .style = style });
    }
    card.writeCell(card.width - 1, row, .{ .char = .{ .grapheme = right, .width = 1 }, .style = style });
}

const MarkdownKind = enum {
    normal,
    heading1,
    heading2,
    heading3,
    list,
    table_header,
    table_rule,
    table,
    code,
    rule,
    blank,
};

const MarkdownLine = struct {
    text: []const u8,
    kind: MarkdownKind,
};

const WrapChunk = struct {
    text: []const u8,
    consumed: usize,
};

const TableAlign = enum { left, right, center };

const TableRow = struct {
    cells: []const []const u8,
};

fn renderMarkdownLines(a: std.mem.Allocator, text: []const u8, width: u16) ![]MarkdownLine {
    var out: std.ArrayList(MarkdownLine) = .empty;
    const safe_w = @max(@as(u16, 1), width);
    var in_code = false;

    var source_lines: std.ArrayList([]const u8) = .empty;
    var split = std.mem.splitScalar(u8, text, '\n');
    while (split.next()) |raw_line| {
        try source_lines.append(a, std.mem.trimRight(u8, raw_line, "\r"));
    }

    var idx: usize = 0;
    while (idx < source_lines.items.len) {
        const line = source_lines.items[idx];
        const trimmed = std.mem.trim(u8, line, " \t");

        if (std.mem.startsWith(u8, trimmed, "```")) {
            in_code = !in_code;
            idx += 1;
            continue;
        }

        if (in_code) {
            try appendWrappedMarkdownLine(a, &out, line, .code, safe_w, 0, true);
            idx += 1;
            continue;
        }

        if (try appendMarkdownTable(a, &out, source_lines.items, idx, safe_w)) |consumed| {
            idx += consumed;
            continue;
        }

        if (trimmed.len == 0) {
            try appendBlankMarkdownLine(a, &out);
            idx += 1;
            continue;
        }

        if (isMarkdownRule(trimmed)) {
            try out.append(a, .{ .text = try repeatText(a, "─", safe_w), .kind = .rule });
            idx += 1;
            continue;
        }

        if (markdownHeading(trimmed)) |heading| {
            if (out.items.len > 0 and out.items[out.items.len - 1].kind != .blank) {
                try appendBlankMarkdownLine(a, &out);
            }
            const cleaned = try cleanInlineMarkdown(a, heading.text);
            try appendWrappedMarkdownLine(a, &out, cleaned, heading.kind, safe_w, 0, false);
            idx += 1;
            continue;
        }

        if (markdownBullet(trimmed)) |body| {
            const cleaned = try cleanInlineMarkdown(a, body);
            const rendered = try std.fmt.allocPrint(a, "• {s}", .{cleaned});
            try appendWrappedMarkdownLine(a, &out, rendered, .list, safe_w, 2, false);
            idx += 1;
            continue;
        }

        if (markdownNumbered(trimmed)) |numbered| {
            const cleaned = try cleanInlineMarkdown(a, numbered);
            try appendWrappedMarkdownLine(a, &out, cleaned, .list, safe_w, 3, false);
            idx += 1;
            continue;
        }

        const cleaned = try cleanInlineMarkdown(a, line);
        try appendWrappedMarkdownLine(a, &out, cleaned, .normal, safe_w, 0, false);
        idx += 1;
    }

    if (out.items.len == 0) {
        try appendBlankMarkdownLine(a, &out);
    }
    trimTrailingBlankMarkdownLines(&out);
    return out.toOwnedSlice(a);
}

fn appendMarkdownTable(
    a: std.mem.Allocator,
    out: *std.ArrayList(MarkdownLine),
    lines: []const []const u8,
    start: usize,
    width: u16,
) !?usize {
    if (start + 2 >= lines.len) return null;

    const header_line = std.mem.trim(u8, lines[start], " \t");
    const delimiter_line = std.mem.trim(u8, lines[start + 1], " \t");
    if (!isPotentialTableRow(header_line)) return null;

    const aligns = (try parseTableDelimiter(a, delimiter_line)) orelse return null;
    const header = try parseTableRow(a, header_line);
    if (header.cells.len == 0 or header.cells.len != aligns.len) return null;

    var rows: std.ArrayList(TableRow) = .empty;
    var idx = start + 2;
    while (idx < lines.len) : (idx += 1) {
        const line = std.mem.trim(u8, lines[idx], " \t");
        if (line.len == 0 or std.mem.startsWith(u8, line, "```") or !isPotentialTableRow(line)) break;
        const row = try parseTableRow(a, line);
        if (row.cells.len == 0) break;
        try rows.append(a, row);
    }
    if (rows.items.len == 0) return null;

    const col_widths = try tableColumnWidths(a, header, rows.items, aligns, width);
    try out.append(a, .{ .text = try renderTableRow(a, header, col_widths, aligns), .kind = .table_header });
    try out.append(a, .{ .text = try renderTableRule(a, col_widths), .kind = .table_rule });
    for (rows.items) |row| {
        try out.append(a, .{ .text = try renderTableRow(a, row, col_widths, aligns), .kind = .table });
    }

    return idx - start;
}

fn isPotentialTableRow(line: []const u8) bool {
    return std.mem.indexOfScalar(u8, line, '|') != null;
}

fn parseTableRow(a: std.mem.Allocator, line: []const u8) !TableRow {
    var body = std.mem.trim(u8, line, " \t");
    if (body.len > 0 and body[0] == '|') body = body[1..];
    if (body.len > 0 and body[body.len - 1] == '|') body = body[0 .. body.len - 1];

    var cells: std.ArrayList([]const u8) = .empty;
    var it = std.mem.splitScalar(u8, body, '|');
    while (it.next()) |raw_cell| {
        const cleaned = try cleanInlineMarkdown(a, std.mem.trim(u8, raw_cell, " \t"));
        try cells.append(a, cleaned);
    }
    return .{ .cells = try cells.toOwnedSlice(a) };
}

fn parseTableDelimiter(a: std.mem.Allocator, line: []const u8) !?[]const TableAlign {
    if (!isPotentialTableRow(line)) return null;
    var body = std.mem.trim(u8, line, " \t");
    if (body.len > 0 and body[0] == '|') body = body[1..];
    if (body.len > 0 and body[body.len - 1] == '|') body = body[0 .. body.len - 1];

    var aligns: std.ArrayList(TableAlign) = .empty;
    var it = std.mem.splitScalar(u8, body, '|');
    while (it.next()) |raw_cell| {
        const cell = std.mem.trim(u8, raw_cell, " \t");
        const alignment = parseTableDelimiterCell(cell) orelse return null;
        try aligns.append(a, alignment);
    }
    if (aligns.items.len == 0) return null;
    return try aligns.toOwnedSlice(a);
}

fn parseTableDelimiterCell(cell: []const u8) ?TableAlign {
    if (cell.len < 3) return null;
    var hyphen_count: usize = 0;
    for (cell, 0..) |c, i| {
        switch (c) {
            '-' => hyphen_count += 1,
            ':' => if (i != 0 and i + 1 != cell.len) return null,
            else => return null,
        }
    }
    if (hyphen_count < 3) return null;
    const left = cell[0] == ':';
    const right = cell[cell.len - 1] == ':';
    if (left and right) return .center;
    if (right) return .right;
    return .left;
}

fn tableColumnWidths(
    a: std.mem.Allocator,
    header: TableRow,
    rows: []const TableRow,
    aligns: []const TableAlign,
    width: u16,
) ![]u16 {
    const col_count = aligns.len;
    var widths = try a.alloc(u16, col_count);
    @memset(widths, 1);

    for (0..col_count) |col| {
        widths[col] = @max(widths[col], cellWidth(tableCell(header, col)));
        for (rows) |row| {
            widths[col] = @max(widths[col], cellWidth(tableCell(row, col)));
        }
    }

    const separator_w: u16 = if (col_count > 0) @as(u16, @intCast((col_count - 1) * 3)) else 0;
    const available = width -| separator_w;
    var total = sumWidths(widths);
    if (available == 0) {
        @memset(widths, 1);
        return widths;
    }

    while (total > available) {
        var widest: ?usize = null;
        for (widths, 0..) |w, idx| {
            if (w <= 1) continue;
            if (widest == null or w > widths[widest.?]) widest = idx;
        }
        const idx = widest orelse break;
        widths[idx] -= 1;
        total -= 1;
    }

    return widths;
}

fn tableCell(row: TableRow, col: usize) []const u8 {
    return if (col < row.cells.len) row.cells[col] else "";
}

fn cellWidth(text: []const u8) u16 {
    return @intCast(@min(utf8ColumnCount(text), std.math.maxInt(u16)));
}

fn sumWidths(widths: []const u16) u16 {
    var total: u16 = 0;
    for (widths) |w| total +|= w;
    return total;
}

fn renderTableRow(a: std.mem.Allocator, row: TableRow, widths: []const u16, aligns: []const TableAlign) ![]const u8 {
    var out: std.ArrayList(u8) = .empty;
    for (widths, 0..) |w, col| {
        if (col > 0) try out.appendSlice(a, " │ ");
        try appendAlignedCell(a, &out, tableCell(row, col), w, aligns[col]);
    }
    return out.toOwnedSlice(a);
}

fn renderTableRule(a: std.mem.Allocator, widths: []const u16) ![]const u8 {
    var out: std.ArrayList(u8) = .empty;
    for (widths, 0..) |w, col| {
        if (col > 0) try out.appendSlice(a, "─┼─");
        try out.appendSlice(a, try repeatText(a, "─", w));
    }
    return out.toOwnedSlice(a);
}

fn appendAlignedCell(a: std.mem.Allocator, out: *std.ArrayList(u8), text: []const u8, width: u16, alignment: TableAlign) !void {
    const clipped = clippedText(text, width);
    const clipped_w = cellWidth(clipped);
    const pad = width -| clipped_w;
    switch (alignment) {
        .left => {
            try out.appendSlice(a, clipped);
            try out.appendSlice(a, try repeatText(a, " ", pad));
        },
        .right => {
            try out.appendSlice(a, try repeatText(a, " ", pad));
            try out.appendSlice(a, clipped);
        },
        .center => {
            const left_pad = pad / 2;
            const right_pad = pad - left_pad;
            try out.appendSlice(a, try repeatText(a, " ", left_pad));
            try out.appendSlice(a, clipped);
            try out.appendSlice(a, try repeatText(a, " ", right_pad));
        },
    }
}

fn utf8ColumnCount(text: []const u8) usize {
    var cols: usize = 0;
    var i: usize = 0;
    while (i < text.len) {
        const step: usize = std.unicode.utf8ByteSequenceLength(text[i]) catch 1;
        i += if (i + step <= text.len) step else 1;
        cols += 1;
    }
    return cols;
}

fn markdownLineCount(a: std.mem.Allocator, text: []const u8, width: u16) !u16 {
    const lines = try renderMarkdownLines(a, text, width);
    return @intCast(@min(lines.len, std.math.maxInt(u16)));
}

fn appendBlankMarkdownLine(a: std.mem.Allocator, out: *std.ArrayList(MarkdownLine)) !void {
    if (out.items.len > 0 and out.items[out.items.len - 1].kind == .blank) return;
    try out.append(a, .{ .text = "", .kind = .blank });
}

fn trimTrailingBlankMarkdownLines(out: *std.ArrayList(MarkdownLine)) void {
    while (out.items.len > 1 and out.items[out.items.len - 1].kind == .blank) {
        _ = out.pop();
    }
}

fn appendWrappedMarkdownLine(
    a: std.mem.Allocator,
    out: *std.ArrayList(MarkdownLine),
    text: []const u8,
    kind: MarkdownKind,
    width: u16,
    continuation_indent: u16,
    preserve_space: bool,
) !void {
    const safe_w = @max(@as(u16, 1), width);
    if (text.len == 0) {
        try out.append(a, .{ .text = "", .kind = kind });
        return;
    }

    var rest = text;
    var first = true;
    while (rest.len > 0) {
        const indent: u16 = if (!first and continuation_indent + 4 < safe_w) continuation_indent else 0;
        const avail = safe_w - indent;
        const chunk = nextWrapChunk(rest, avail, preserve_space);
        const row_text = if (indent > 0)
            try std.fmt.allocPrint(a, "{s}{s}", .{ try repeatText(a, " ", indent), chunk.text })
        else
            chunk.text;
        try out.append(a, .{ .text = row_text, .kind = kind });
        if (chunk.consumed >= rest.len) break;
        rest = rest[chunk.consumed..];
        if (!preserve_space) rest = std.mem.trimLeft(u8, rest, " \t");
        first = false;
    }
}

fn nextWrapChunk(text: []const u8, width: u16, preserve_space: bool) WrapChunk {
    const clipped = clippedText(text, width);
    if (clipped.len >= text.len) return .{ .text = text, .consumed = text.len };
    if (preserve_space) return .{ .text = clipped, .consumed = clipped.len };

    var split: usize = clipped.len;
    var i = clipped.len;
    while (i > 0) {
        i -= 1;
        if (clipped[i] == ' ' or clipped[i] == '\t') {
            split = i;
            break;
        }
    }

    if (split == 0 or split == clipped.len) {
        return .{ .text = std.mem.trimRight(u8, clipped, " \t"), .consumed = clipped.len };
    }
    return .{ .text = std.mem.trimRight(u8, clipped[0..split], " \t"), .consumed = split + 1 };
}

const MarkdownHeading = struct {
    kind: MarkdownKind,
    text: []const u8,
};

fn markdownHeading(trimmed: []const u8) ?MarkdownHeading {
    if (std.mem.startsWith(u8, trimmed, "### ")) return .{ .kind = .heading3, .text = std.mem.trimLeft(u8, trimmed[4..], " \t") };
    if (std.mem.startsWith(u8, trimmed, "## ")) return .{ .kind = .heading2, .text = std.mem.trimLeft(u8, trimmed[3..], " \t") };
    if (std.mem.startsWith(u8, trimmed, "# ")) return .{ .kind = .heading1, .text = std.mem.trimLeft(u8, trimmed[2..], " \t") };
    return null;
}

fn markdownBullet(trimmed: []const u8) ?[]const u8 {
    if (trimmed.len < 3 or trimmed[1] != ' ') return null;
    return switch (trimmed[0]) {
        '-', '*', '+' => std.mem.trimLeft(u8, trimmed[2..], " \t"),
        else => null,
    };
}

fn markdownNumbered(trimmed: []const u8) ?[]const u8 {
    var i: usize = 0;
    while (i < trimmed.len and std.ascii.isDigit(trimmed[i])) : (i += 1) {}
    if (i == 0 or i + 1 >= trimmed.len or trimmed[i] != '.' or trimmed[i + 1] != ' ') return null;
    return trimmed;
}

fn isMarkdownRule(trimmed: []const u8) bool {
    if (trimmed.len < 3) return false;
    for (trimmed) |c| {
        if (c != '-') return false;
    }
    return true;
}

fn cleanInlineMarkdown(a: std.mem.Allocator, text: []const u8) ![]const u8 {
    var out: std.ArrayList(u8) = .empty;
    var i: usize = 0;
    while (i < text.len) {
        if (i + 1 < text.len and text[i] == '*' and text[i + 1] == '*') {
            i += 2;
            continue;
        }
        if (text[i] == '`') {
            i += 1;
            continue;
        }
        try out.append(a, text[i]);
        i += 1;
    }
    return out.toOwnedSlice(a);
}

fn repeatText(a: std.mem.Allocator, text: []const u8, count: u16) ![]const u8 {
    var out: std.ArrayList(u8) = .empty;
    var i: u16 = 0;
    while (i < count) : (i += 1) {
        try out.appendSlice(a, text);
    }
    return out.toOwnedSlice(a);
}

fn drawMarkdownLines(
    win: vaxis.Window,
    p: theme.Palette,
    visual: TimelineVisual,
    base_style: vaxis.Cell.Style,
    lines: []const MarkdownLine,
) void {
    drawMarkdownLinesFrom(win, p, visual, base_style, lines, 0);
}

fn drawMarkdownLinesFrom(
    win: vaxis.Window,
    p: theme.Palette,
    visual: TimelineVisual,
    base_style: vaxis.Cell.Style,
    lines: []const MarkdownLine,
    start_line: u16,
) void {
    var local_row: u16 = 0;
    var idx: usize = @intCast(start_line);
    while (idx < lines.len and local_row < win.height) : ({
        idx += 1;
        local_row += 1;
    }) {
        const line = lines[idx];
        const style = markdownStyle(p, visual, base_style, line.kind);
        if (line.kind == .code) fillMarkdownRow(win, local_row, style.bg);
        if (line.kind == .table or line.kind == .table_header) {
            drawTableMarkdownLine(win, local_row, line.text, style, .{ .fg = p.border, .bg = visual.card_bg });
        } else {
            const seg = [_]vaxis.Segment{.{ .text = line.text, .style = style }};
            widgets.printLeft(win, local_row, 0, &seg);
        }
    }
}

fn drawTableMarkdownLine(win: vaxis.Window, row: u16, text: []const u8, text_style: vaxis.Cell.Style, border_style: vaxis.Cell.Style) void {
    var col: u16 = 0;
    var start: usize = 0;
    var i: usize = 0;
    while (i < text.len) {
        if (!std.mem.startsWith(u8, text[i..], "│")) {
            i += 1;
            continue;
        }
        if (start < i) {
            const seg = [_]vaxis.Segment{.{ .text = text[start..i], .style = text_style }};
            widgets.printLeft(win, row, col, &seg);
            col +|= cellWidth(text[start..i]);
        }
        const sep = [_]vaxis.Segment{.{ .text = "│", .style = border_style }};
        widgets.printLeft(win, row, col, &sep);
        col +|= 1;
        i += "│".len;
        start = i;
    }
    if (start < text.len) {
        const seg = [_]vaxis.Segment{.{ .text = text[start..], .style = text_style }};
        widgets.printLeft(win, row, col, &seg);
    }
}

fn markdownStyle(p: theme.Palette, visual: TimelineVisual, base: vaxis.Cell.Style, kind: MarkdownKind) vaxis.Cell.Style {
    return switch (kind) {
        .heading1, .heading2 => .{
            .fg = p.text,
            .bg = visual.card_bg,
            .bold = true,
        },
        .heading3 => .{
            .fg = visual.label_fg,
            .bg = visual.card_bg,
            .bold = true,
        },
        .list, .table => .{
            .fg = visual.body_fg,
            .bg = visual.card_bg,
            .italic = visual.italic,
        },
        .table_header => .{
            .fg = visual.body_fg,
            .bg = visual.card_bg,
            .bold = true,
            .italic = visual.italic,
        },
        .table_rule => .{
            .fg = p.border,
            .bg = visual.card_bg,
        },
        .code => .{
            .fg = p.text,
            .bg = p.bg,
        },
        .rule => .{
            .fg = p.border,
            .bg = visual.card_bg,
        },
        .blank => .{
            .fg = visual.body_fg,
            .bg = visual.card_bg,
        },
        .normal => base,
    };
}

fn fillMarkdownRow(win: vaxis.Window, row: u16, bg: theme.Color) void {
    if (row >= win.height) return;
    var x: u16 = 0;
    while (x < win.width) : (x += 1) {
        win.writeCell(x, row, .{
            .char = .{ .grapheme = " ", .width = 1 },
            .style = .{ .bg = bg },
        });
    }
}

fn formatTimeOfDay(a: std.mem.Allocator, ms: i64) ![]const u8 {
    const secs: i64 = @divFloor(ms, 1000);
    const minutes: i64 = @divFloor(secs, 60);
    const hours: i64 = @mod(@divFloor(minutes, 60), 24);
    const mins_of_hour: i64 = @mod(minutes, 60);
    if (hours < 10 and mins_of_hour < 10) {
        return std.fmt.allocPrint(a, "0{d}:0{d}", .{ hours, mins_of_hour });
    }
    if (hours < 10) {
        return std.fmt.allocPrint(a, "0{d}:{d}", .{ hours, mins_of_hour });
    }
    if (mins_of_hour < 10) {
        return std.fmt.allocPrint(a, "{d}:0{d}", .{ hours, mins_of_hour });
    }
    return std.fmt.allocPrint(a, "{d}:{d}", .{ hours, mins_of_hour });
}

// ─── inspector ────────────────────────────────────────────────────────────

fn drawInspector(insp: vaxis.Window, p: theme.Palette, session: state.Session) void {
    widgets.fillBg(insp, p.surface);
    if (insp.width == 0) return;

    var by: u16 = 0;
    while (by < insp.height) : (by += 1) {
        insp.writeCell(0, by, .{
            .char = .{ .grapheme = "│", .width = 1 },
            .style = .{ .fg = p.border, .bg = p.surface },
        });
    }

    var y: u16 = 1;
    const header = [_]vaxis.Segment{
        .{ .text = "Context", .style = .{ .fg = p.text, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(insp, y, 3, &header);
    if (insp.width > 8) {
        const more = [_]vaxis.Segment{
            .{ .text = "...", .style = .{ .fg = p.dim, .bg = p.surface } },
        };
        widgets.printLeft(insp, y, insp.width - 5, &more);
    }
    y += 2;
    widgets.hline(insp, y, p.border, p.surface);
    y += 2;

    const task_ol = [_]vaxis.Segment{
        .{ .text = "CURRENT TASK", .style = .{ .fg = p.label, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(insp, y, 3, &task_ol);
    y += 1;
    printClipped(insp, y, 3, insp.width -| 6, session.title, .{ .fg = p.text, .bg = p.surface });
    y += 1;

    // Progress bar
    if (y + 1 < insp.height) {
        widgets.progressBar(insp, 3, y, insp.width -| 6, session.progress, p.live, p.border, p.surface);
        y += 2;
    }

    if (y < insp.height) {
        printClipped(insp, y, 3, insp.width -| 12, "4 of 5 steps", .{ .fg = p.dim, .bg = p.surface });
        if (insp.width > 10) {
            const pct = [_]vaxis.Segment{
                .{ .text = "80%", .style = .{ .fg = p.text, .bg = p.surface } },
            };
            widgets.printLeft(insp, y, insp.width - 6, &pct);
        }
        y += 2;
    }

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
        };
        widgets.printLeft(insp, y, 3, &row);
        printClipped(insp, y, 6, insp.width -| 9, st.text, .{ .fg = text_fg, .bg = p.surface });
        y += 1;
    }

    if (y + 2 >= insp.height) return;
    y += 1;
    widgets.hline(insp, y, p.border, p.surface);
    y += 2;

    const touched = [_]vaxis.Segment{
        .{ .text = "RECENTLY TOUCHED", .style = .{ .fg = p.label, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(insp, y, 3, &touched);
    y += 1;
    const files = [_]struct { path: []const u8, delta: []const u8, fg: theme.Color }{
        .{ .path = "src/main.rs", .delta = "+42 -3", .fg = p.diff_add },
        .{ .path = "Cargo.toml", .delta = "+8 -0", .fg = p.diff_add },
        .{ .path = "scripts/install.sh", .delta = "new", .fg = p.new_badge },
    };
    for (files) |file| {
        if (y >= insp.height -| 2) break;
        const row = [_]vaxis.Segment{
            .{ .text = "▌ ", .style = .{ .fg = p.label, .bg = p.surface } },
        };
        widgets.printLeft(insp, y, 3, &row);
        const delta_w: u16 = @intCast(file.delta.len);
        const delta_x: u16 = if (insp.width > delta_w + 4) insp.width - delta_w - 3 else insp.width;
        const path_w: u16 = if (delta_x > 6) delta_x - 6 else 0;
        printClipped(insp, y, 5, path_w, file.path, .{ .fg = p.text, .bg = p.surface, .bold = true });
        if (delta_x < insp.width) {
            const delta = [_]vaxis.Segment{
                .{ .text = file.delta, .style = .{ .fg = file.fg, .bg = p.surface } },
            };
            widgets.printLeft(insp, y, delta_x, &delta);
        }
        y += 1;
    }

    if (y + 3 >= insp.height) return;
    y += 1;
    widgets.hline(insp, y, p.border, p.surface);
    y += 2;
    const notes = [_]vaxis.Segment{
        .{ .text = "NOTES", .style = .{ .fg = p.label, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(insp, y, 3, &notes);
    y += 1;
    printClipped(insp, y, 3, insp.width -| 6, "Uses conventional commit style. Push only after lint + type checks pass.", .{ .fg = p.dim, .bg = p.surface, .italic = true });
}

// ─── prompt ───────────────────────────────────────────────────────────────

fn drawPrompt(win: vaxis.Window, p: theme.Palette, s: *State) void {
    widgets.fillBg(win, p.bg);
    widgets.hline(win, 0, p.border, p.bg);

    const card_y: u16 = 1;
    const show_context_row = (s.prompt_mode == .plan or s.attachments.items.len > 0 or s.overlay != null) and win.height >= 5;
    const card_h: u16 = if (show_context_row) 4 else if (win.height >= 4) 3 else 2;
    if (card_y + card_h > win.height) return;
    const card = win.child(.{
        .x_off = 4,
        .y_off = @intCast(card_y),
        .width = win.width -| 8,
        .height = card_h,
    });
    const accent = promptAccent(p, s.prompt_mode);
    const border_fg = if (s.mode == .insert) accent else p.border;
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, border_fg, p.surface);

    const inner_y: u16 = if (card_h > 2) 1 else 0;
    const inner_h: u16 = if (card_h >= 4) 2 else 1;
    const inner = card.child(.{
        .x_off = 2,
        .y_off = @intCast(inner_y),
        .width = card.width -| 4,
        .height = inner_h,
    });
    const input_row: u16 = if (inner.height > 1) 1 else 0;

    if (inner.height > 1) {
        drawPromptContextRow(inner, p, s, accent);
    }

    const prompt_glyph = [_]vaxis.Segment{
        .{ .text = "› ", .style = .{ .fg = accent, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(inner, input_row, 0, &prompt_glyph);

    const prompt_mode_label = switch (s.prompt_mode) {
        .build => " BUILD ",
        .plan => " PLAN ",
    };
    const run_label = " Run ↵ ";
    const mode_label = switch (s.mode) {
        .insert => " INSERT ",
        .normal => " NORMAL ",
    };
    const actions_w: u16 = if (inner.width > 38)
        @intCast(mode_label.len + 2 + prompt_mode_label.len + 2 + run_label.len)
    else
        0;
    const input_win = inner.child(.{
        .x_off = 2,
        .y_off = @intCast(input_row),
        .width = inner.width -| (2 + actions_w),
        .height = 1,
    });
    if (s.mode == .insert) {
        s.prompt.drawWithStyle(input_win, .{ .fg = p.text, .bg = p.surface });
    } else {
        const first = s.prompt.buf.firstHalf();
        const second = s.prompt.buf.secondHalf();
        if (first.len == 0 and second.len == 0) {
            const ph = [_]vaxis.Segment{
                .{ .text = "Press i to type…", .style = .{ .fg = p.label, .bg = p.surface } },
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

    if (actions_w > 0) {
        const action_x = inner.width - actions_w;
        const mode_style = switch (s.mode) {
            .insert => vaxis.Style{ .fg = p.bg, .bg = p.text, .bold = true },
            .normal => vaxis.Style{ .fg = p.text, .bg = p.surface_select, .bold = true },
        };
        const prompt_mode_style = switch (s.prompt_mode) {
            .build => vaxis.Style{ .fg = p.text, .bg = p.surface_select, .bold = true },
            .plan => vaxis.Style{ .fg = p.bg, .bg = accent, .bold = true },
        };
        const run_style = switch (s.prompt_mode) {
            .build => vaxis.Style{ .fg = p.bg, .bg = p.text, .bold = true },
            .plan => vaxis.Style{ .fg = p.bg, .bg = accent, .bold = true },
        };
        const actions = [_]vaxis.Segment{
            .{ .text = mode_label, .style = mode_style },
            .{ .text = "  ", .style = .{ .bg = p.surface } },
            .{ .text = prompt_mode_label, .style = prompt_mode_style },
            .{ .text = "  ", .style = .{ .bg = p.surface } },
            .{ .text = run_label, .style = run_style },
        };
        widgets.printLeft(inner, input_row, action_x, &actions);
    }

    if (card_y + card_h < win.height) {
        const hint_badge_bg = if (s.prompt_mode == .plan) accent else p.surface_select;
        switch (s.prompt_mode) {
            .build => {
                const hints = [_]vaxis.Segment{
                    .{ .text = "[/]", .style = .{ .fg = p.text, .bg = p.surface_select, .bold = true } },
                    .{ .text = " commands ", .style = .{ .fg = p.dim, .bg = p.bg } },
                    .{ .text = "·", .style = .{ .fg = p.border, .bg = p.bg } },
                    .{ .text = " ", .style = .{ .bg = p.bg } },
                    .{ .text = "[⇧Tab]", .style = .{ .fg = p.text, .bg = hint_badge_bg, .bold = true } },
                    .{ .text = " plan", .style = .{ .fg = p.dim, .bg = p.bg } },
                };
                widgets.printLeft(win, card_y + card_h, 4, &hints);
            },
            .plan => {
                const hints = [_]vaxis.Segment{
                    .{ .text = "[@]", .style = .{ .fg = p.bg, .bg = hint_badge_bg, .bold = true } },
                    .{ .text = " session ", .style = .{ .fg = p.dim, .bg = p.bg } },
                    .{ .text = "·", .style = .{ .fg = p.border, .bg = p.bg } },
                    .{ .text = " ", .style = .{ .bg = p.bg } },
                    .{ .text = "[#]", .style = .{ .fg = p.bg, .bg = hint_badge_bg, .bold = true } },
                    .{ .text = " file ", .style = .{ .fg = p.dim, .bg = p.bg } },
                    .{ .text = "·", .style = .{ .fg = p.border, .bg = p.bg } },
                    .{ .text = " ", .style = .{ .bg = p.bg } },
                    .{ .text = "[⇧Tab]", .style = .{ .fg = p.text, .bg = p.surface_select, .bold = true } },
                    .{ .text = " build", .style = .{ .fg = p.dim, .bg = p.bg } },
                };
                widgets.printLeft(win, card_y + card_h, 4, &hints);
            },
        }
    }
}

fn promptAccent(p: theme.Palette, prompt_mode: PromptMode) theme.Color {
    return switch (prompt_mode) {
        .build => p.text,
        .plan => p.warn,
    };
}

fn drawPromptContextRow(inner: vaxis.Window, p: theme.Palette, s: *const State, accent: theme.Color) void {
    if (inner.height < 2) return;
    const row: u16 = 0;
    if (s.attachments.items.len == 0) {
        switch (s.prompt_mode) {
            .build => {
                const empty = [_]vaxis.Segment{
                    .{ .text = "No attached context", .style = .{ .fg = p.label, .bg = p.surface } },
                };
                widgets.printLeft(inner, row, 0, &empty);
            },
            .plan => {
                const empty = [_]vaxis.Segment{
                    .{ .text = "Plan context:", .style = .{ .fg = accent, .bg = p.surface, .bold = true } },
                    .{ .text = "  @ session  ", .style = .{ .fg = p.dim, .bg = p.surface } },
                    .{ .text = "# file", .style = .{ .fg = p.dim, .bg = p.surface } },
                };
                widgets.printLeft(inner, row, 0, &empty);
            },
        }
        return;
    }

    var x: u16 = 0;
    for (s.attachments.items) |attachment| {
        const label = attachment.label();
        const chip_w: u16 = @intCast(@min(label.len + 2, std.math.maxInt(u16)));
        if (x + chip_w >= inner.width) break;
        const seg = [_]vaxis.Segment{
            .{ .text = " ", .style = .{ .bg = accent } },
            .{ .text = label, .style = .{ .fg = p.bg, .bg = accent, .bold = true } },
            .{ .text = " ", .style = .{ .bg = accent } },
        };
        widgets.printLeft(inner, row, x, &seg);
        x +|= chip_w + 1;
        if (x >= inner.width) break;
    }
}

fn drawPromptOverlay(
    a: std.mem.Allocator,
    root: vaxis.Window,
    layout: SessionLayout,
    p: theme.Palette,
    s: *State,
    session: state.Session,
    projects: []const state.Project,
    sessions: []const state.Session,
) !void {
    const overlay = s.overlay orelse return;
    if (layout.main_w <= 10 or layout.prompt_y <= layout.workspace_y + 1) return;

    const max_h: u16 = @min(@as(u16, 8), layout.prompt_y -| layout.workspace_y -| 1);
    if (max_h < 4) return;
    const width: u16 = @min(layout.main_w -| 8, @as(u16, 88));
    if (width < 24) return;

    const x: u16 = layout.main_x + (layout.main_w - width) / 2;
    const y: u16 = layout.prompt_y - max_h;
    const panel = root.child(.{
        .x_off = @intCast(x),
        .y_off = @intCast(y),
        .width = width,
        .height = max_h,
    });
    widgets.fillBg(panel, p.surface);
    widgets.roundedBorder(panel, p.warn, p.surface);

    const title = switch (overlay.kind) {
        .session_picker => "Attach session context",
        .file_picker => "Attach file context",
    };
    const title_seg = [_]vaxis.Segment{
        .{ .text = title, .style = .{ .fg = p.warn, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(panel, 1, 2, &title_seg);

    const query_win = panel.child(.{ .x_off = 2, .y_off = 2, .width = panel.width -| 4, .height = 1 });
    widgets.fillBg(query_win, p.bg);
    const prefix = [_]vaxis.Segment{
        .{ .text = "⌕ ", .style = .{ .fg = p.warn, .bg = p.bg, .bold = true } },
    };
    widgets.printLeft(query_win, 0, 1, &prefix);
    const query_input = query_win.child(.{ .x_off = 3, .width = query_win.width -| 4, .height = 1 });
    if (overlay.query.buf.realLength() > 0) {
        if (s.overlay) |*live_overlay| live_overlay.query.drawWithStyle(query_input, .{ .fg = p.text, .bg = p.bg });
    } else {
        const placeholder = switch (overlay.kind) {
            .session_picker => "Search sessions…",
            .file_picker => "Search files…",
        };
        const ph = [_]vaxis.Segment{
            .{ .text = placeholder, .style = .{ .fg = p.label, .bg = p.bg } },
        };
        widgets.printLeft(query_input, 0, 0, &ph);
    }

    const items = try overlayItems(a, s, session, projects, sessions);
    defer a.free(items);
    clampOverlaySelection(s, items.len);

    const visible_rows: u16 = panel.height -| 4;
    if (items.len == 0) {
        const empty = [_]vaxis.Segment{
            .{ .text = "No matching context", .style = .{ .fg = p.label, .bg = p.surface } },
        };
        widgets.printLeft(panel, 4, 2, &empty);
        return;
    }

    var row: u16 = 0;
    while (row < visible_rows and row < items.len) : (row += 1) {
        const idx: usize = row;
        const selected = idx == s.overlay.?.selected;
        const bg = if (selected) p.surface_select else p.surface;
        const item_win = panel.child(.{ .x_off = 1, .y_off = @intCast(4 + row), .width = panel.width -| 2, .height = 1 });
        widgets.fillBg(item_win, bg);
        const leading = [_]vaxis.Segment{
            .{ .text = if (selected) "› " else "  ", .style = .{ .fg = p.warn, .bg = bg, .bold = true } },
            .{ .text = items[idx].label, .style = .{ .fg = p.text, .bg = bg, .bold = selected } },
        };
        widgets.printLeft(item_win, 0, 1, &leading);
        if (items[idx].subtitle.len > 0 and item_win.width > 8 + items[idx].label.len) {
            const subtitle = [_]vaxis.Segment{
                .{ .text = "  ", .style = .{ .bg = bg } },
                .{ .text = items[idx].subtitle, .style = .{ .fg = p.dim, .bg = bg } },
            };
            widgets.printLeft(item_win, 0, 3 + @as(u16, @intCast(items[idx].label.len)), &subtitle);
        }
    }
}

fn clampOverlaySelection(s: *State, count: usize) void {
    if (s.overlay) |*overlay| {
        if (count == 0) {
            overlay.selected = 0;
        } else if (overlay.selected >= count) {
            overlay.selected = @intCast(count - 1);
        }
    }
}

fn overlayQueryText(a: std.mem.Allocator, overlay: *const PromptOverlay) ![]const u8 {
    return try std.fmt.allocPrint(a, "{s}{s}", .{ overlay.query.buf.firstHalf(), overlay.query.buf.secondHalf() });
}

fn overlayItems(
    a: std.mem.Allocator,
    s: *const State,
    session: state.Session,
    projects: []const state.Project,
    sessions: []const state.Session,
) ![]OverlayItem {
    const overlay = s.overlay orelse return &.{};
    return switch (overlay.kind) {
        .session_picker => try sessionOverlayItems(a, overlay, projects, sessions),
        .file_picker => try fileOverlayItems(a, overlay, session, projects),
    };
}

fn sessionOverlayItems(
    a: std.mem.Allocator,
    overlay: PromptOverlay,
    projects: []const state.Project,
    sessions: []const state.Session,
) ![]OverlayItem {
    var out: std.ArrayList(OverlayItem) = .empty;
    const query = std.mem.trim(u8, try overlayQueryText(a, &overlay), " \t\r\n");
    const max_items: usize = 6;

    for (sessions) |sess| {
        if (out.items.len >= max_items) break;
        const preview = try sidebarSessionPreview(a, sess);
        const project_name = projectNameFor(sess.project_id, projects) orelse sess.project_id;
        if (query.len > 0 and
            !fuzzyContains(preview, query) and
            !fuzzyContains(sess.title, query) and
            !fuzzyContains(sess.backend, query) and
            !fuzzyContains(project_name, query))
        {
            continue;
        }
        const subtitle = try std.fmt.allocPrint(a, "{s}  ·  {s}", .{ project_name, sess.backend });
        try out.append(a, .{
            .label = preview,
            .subtitle = subtitle,
            .attachment = .{ .session = .{
                .session_id = sess.id,
                .label = preview,
            } },
        });
    }
    return out.toOwnedSlice(a);
}

fn fileOverlayItems(
    a: std.mem.Allocator,
    overlay: PromptOverlay,
    session: state.Session,
    projects: []const state.Project,
) ![]OverlayItem {
    const root = projectPathForSession(a, session, projects) orelse return &.{};
    const query = std.mem.trim(u8, try overlayQueryText(a, &overlay), " \t\r\n");
    var out: std.ArrayList(OverlayItem) = .empty;
    var dir = std.fs.openDirAbsolute(root, .{ .iterate = true }) catch return &.{};
    defer dir.close();

    var walker = try dir.walk(a);
    defer walker.deinit();

    const max_items: usize = 6;
    while (try walker.next()) |entry| {
        if (entry.kind != .file) continue;
        if (pathContainsSkippedDir(entry.path)) continue;
        if (query.len > 0 and !fuzzyContains(entry.path, query) and !fuzzyContains(std.fs.path.basename(entry.path), query)) continue;
        try out.append(a, .{
            .label = entry.path,
            .attachment = .{ .file = .{
                .relative_path = entry.path,
                .label = entry.path,
            } },
        });
        if (out.items.len >= max_items) break;
    }

    return out.toOwnedSlice(a);
}

fn shouldSkipOverlayDir(name: []const u8) bool {
    return std.mem.eql(u8, name, ".git") or
        std.mem.eql(u8, name, ".jj") or
        std.mem.eql(u8, name, "node_modules") or
        std.mem.eql(u8, name, "zig-cache") or
        std.mem.eql(u8, name, "target") or
        std.mem.eql(u8, name, "dist") or
        std.mem.eql(u8, name, "build");
}

fn pathContainsSkippedDir(path: []const u8) bool {
    var it = std.mem.splitScalar(u8, path, std.fs.path.sep);
    while (it.next()) |part| {
        if (shouldSkipOverlayDir(part)) return true;
    }
    return false;
}

fn projectNameFor(project_id: []const u8, projects: []const state.Project) ?[]const u8 {
    for (projects) |proj| {
        if (std.mem.eql(u8, proj.id, project_id)) return proj.name;
    }
    return null;
}

fn projectPathForSession(a: std.mem.Allocator, session: state.Session, projects: []const state.Project) ?[]const u8 {
    for (projects) |proj| {
        if (!std.mem.eql(u8, proj.id, session.project_id)) continue;
        return resolveUserPath(a, proj.path) catch null;
    }
    return resolveUserPath(a, session.project_id) catch null;
}

fn resolveUserPath(a: std.mem.Allocator, raw: []const u8) ![]const u8 {
    if (std.mem.startsWith(u8, raw, "~/")) {
        const home = std.posix.getenv("HOME") orelse return error.AccessDenied;
        return try std.fs.path.join(a, &.{ home, raw[2..] });
    }
    if (std.fs.path.isAbsolute(raw)) return try a.dupe(u8, raw);
    const cwd = try std.process.getCwdAlloc(a);
    return try std.fs.path.join(a, &.{ cwd, raw });
}

pub fn attachSelectedOverlay(
    a: std.mem.Allocator,
    s: *State,
    session: state.Session,
    projects: []const state.Project,
    sessions: []const state.Session,
) !bool {
    const items = try overlayItems(a, s, session, projects, sessions);
    if (items.len == 0) return false;
    clampOverlaySelection(s, items.len);
    const selected = s.overlay.?.selected;
    const item = items[selected];
    const added = switch (item.attachment) {
        .file => |file| try appendAttachment(s, .{ .file = .{
            .relative_path = try s.allocator.dupe(u8, file.relative_path),
            .label = try s.allocator.dupe(u8, file.label),
        } }),
        .session => |sess| try appendAttachment(s, .{ .session = .{
            .session_id = try s.allocator.dupe(u8, sess.session_id),
            .label = try s.allocator.dupe(u8, sess.label),
        } }),
    };
    s.clearPromptOverlay();
    return added;
}

fn appendAttachment(s: *State, attachment: Attachment) !bool {
    for (s.attachments.items) |existing| {
        if (attachmentsEqual(existing, attachment)) {
            var owned = attachment;
            owned.deinit(s.allocator);
            return false;
        }
    }
    try s.attachments.append(s.allocator, attachment);
    return true;
}

fn attachmentsEqual(a0: Attachment, a1: Attachment) bool {
    return switch (a0) {
        .file => |left| switch (a1) {
            .file => |right| std.mem.eql(u8, left.relative_path, right.relative_path),
            else => false,
        },
        .session => |left| switch (a1) {
            .session => |right| std.mem.eql(u8, left.session_id, right.session_id),
            else => false,
        },
    };
}

pub fn takeSubmission(
    a: std.mem.Allocator,
    s: *State,
    sp: state.StateProvider,
    session: state.Session,
    projects: []const state.Project,
) ![]const u8 {
    const raw = try takePrompt(s);
    defer a.free(raw);
    const out = switch (s.prompt_mode) {
        .build => try a.dupe(u8, raw),
        .plan => try composePlanningPrompt(a, s, sp, session, projects, raw),
    };
    s.clearAttachments();
    s.clearPromptOverlay();
    return out;
}

fn composePlanningPrompt(
    a: std.mem.Allocator,
    s: *const State,
    sp: state.StateProvider,
    session: state.Session,
    projects: []const state.Project,
    raw: []const u8,
) ![]const u8 {
    var out: std.ArrayList(u8) = .empty;
    try out.appendSlice(a,
        \\You are in planning mode.
        \\Do not implement, mutate files, or execute the plan.
        \\Produce a decision-complete implementation plan with explicit steps, edge cases, and tests.
        \\
    );

    if (s.attachments.items.len > 0) {
        try out.appendSlice(a, "\nAttached context:\n");
        for (s.attachments.items) |attachment| {
            switch (attachment) {
                .file => |file| try appendFileAttachmentContext(a, &out, session, projects, file),
                .session => |sess| try appendSessionAttachmentContext(a, &out, sp, sess),
            }
        }
    }

    try out.appendSlice(a, "\nUser request:\n");
    try out.appendSlice(a, raw);
    return out.toOwnedSlice(a);
}

fn appendFileAttachmentContext(
    a: std.mem.Allocator,
    out: *std.ArrayList(u8),
    session: state.Session,
    projects: []const state.Project,
    file: FileAttachment,
) !void {
    var arena = std.heap.ArenaAllocator.init(a);
    defer arena.deinit();
    const temp = arena.allocator();

    try out.appendSlice(a, "\n[File] ");
    try out.appendSlice(a, file.relative_path);
    try out.appendSlice(a, "\n```text\n");
    const project_root = projectPathForSession(temp, session, projects) orelse {
        try out.appendSlice(a, "(project path unavailable)\n```\n");
        return;
    };
    const full_path = try std.fs.path.join(temp, &.{ project_root, file.relative_path });
    const contents = readFileAttachmentPreview(temp, full_path) catch |err| {
        const msg = try std.fmt.allocPrint(a, "(failed to read file: {s})\n```\n", .{@errorName(err)});
        try out.appendSlice(a, msg);
        return;
    };
    try out.appendSlice(a, contents.text);
    if (contents.truncated) try out.appendSlice(a, "\n[truncated]");
    try out.appendSlice(a, "\n```\n");
}

fn appendSessionAttachmentContext(
    a: std.mem.Allocator,
    out: *std.ArrayList(u8),
    sp: state.StateProvider,
    sess_attachment: SessionAttachment,
) !void {
    var arena = std.heap.ArenaAllocator.init(a);
    defer arena.deinit();
    const temp = arena.allocator();

    try out.appendSlice(a, "\n[Session] ");
    try out.appendSlice(a, sess_attachment.label);
    try out.appendSlice(a, "\n```text\n");
    const attached = sp.getSession(temp, sess_attachment.session_id) catch null;
    if (attached == null) {
        try out.appendSlice(a, "(session unavailable)\n```\n");
        return;
    }
    const sess = attached.?;
    const visible = try visibleTimelineEntries(temp, sess.log);
    const start: usize = visible.len -| 20;
    var bytes: usize = 0;
    var truncated = false;
    for (visible[start..]) |entry| {
        const label = timelineLabel(entry.kind, sess.backend);
        const line = try std.fmt.allocPrint(a, "{s}: {s}\n", .{ label, entry.content });
        if (bytes + line.len > 16 * 1024) {
            truncated = true;
            break;
        }
        bytes += line.len;
        try out.appendSlice(a, line);
    }
    if (truncated or start > 0) try out.appendSlice(a, "[truncated]\n");
    try out.appendSlice(a, "```\n");
}

const AttachmentPreview = struct {
    text: []const u8,
    truncated: bool,
};

fn readFileAttachmentPreview(a: std.mem.Allocator, path: []const u8) !AttachmentPreview {
    var file = try std.fs.openFileAbsolute(path, .{});
    defer file.close();
    const bytes = try file.readToEndAlloc(a, 16 * 1024 + 1);
    const truncated_by_bytes = bytes.len > 16 * 1024;
    const clipped = if (truncated_by_bytes) bytes[0 .. 16 * 1024] else bytes;

    var lines: usize = 0;
    var cut: usize = clipped.len;
    for (clipped, 0..) |c, idx| {
        if (c != '\n') continue;
        lines += 1;
        if (lines >= 300) {
            cut = idx + 1;
            break;
        }
    }

    return .{
        .text = clipped[0..cut],
        .truncated = truncated_by_bytes or cut < clipped.len,
    };
}

// ─── tests ────────────────────────────────────────────────────────────────

fn testConfig() !config.Config {
    const src =
        \\keymap:
        \\  global:
        \\    quit: ["ctrl+c", "q"]
        \\    new_session: "ctrl+n"
        \\    command_palette: "ctrl+k"
        \\    open_settings: "ctrl+,"
        \\    help: "?"
        \\  session:
        \\    enter_insert: "i"
        \\    toggle_prompt_mode: "shift+tab"
        \\    search_sessions: "/"
        \\    create_sub_session: "a"
        \\    delete_session: "d"
        \\    next_session: ["j", "down"]
        \\    prev_session: ["k", "up"]
        \\    toggle_inspector: "I"
        \\    focus_prompt: "p"
        \\    focus_timeline: "t"
        \\    focus_sidebar: "s"
        \\    scroll_down: "ctrl+d"
        \\    scroll_up: "ctrl+u"
        \\    open_item: "enter"
        \\    pause_agent: "space"
        \\    stop_agent: "ctrl+x"
        \\    send_prompt: "ctrl+enter"
        \\
    ;
    return config.parse(std.testing.allocator, src);
}

fn typeAscii(s: *State, cfg: *const config.Config, text: []const u8) !void {
    for (text) |b| {
        var one = [_]u8{b};
        const outcome = try handleKey(s, .{ .codepoint = b, .text = one[0..] }, cfg);
        try std.testing.expectEqual(Outcome.none, outcome);
    }
}

test "prompt focus types normal text despite session shortcuts" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    const text = "this is a test task /@# ijkpst";
    try typeAscii(&s, &cfg, text);

    const got = try takePrompt(&s);
    defer std.testing.allocator.free(got);
    try std.testing.expectEqualStrings(text, got);
    try std.testing.expect(s.inspector_open);
    try std.testing.expectEqual(@as(u16, 0), s.scroll);
    try std.testing.expectEqual(Focus.prompt, s.focus);
    try std.testing.expectEqual(Mode.insert, s.mode);
}

test "prompt focus uses ctrl-u and ctrl-d for timeline scrolling" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'u', .mods = .{ .ctrl = true } }, &cfg));
    try std.testing.expectEqual(@as(u16, timeline_scroll_step), s.scroll);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'd', .mods = .{ .ctrl = true } }, &cfg));
    try std.testing.expectEqual(@as(u16, 0), s.scroll);

    try typeAscii(&s, &cfg, "ud");
    const got = try takePrompt(&s);
    defer std.testing.allocator.free(got);
    try std.testing.expectEqualStrings("ud", got);
}

test "insert mode shift-tab toggles prompt mode without clearing prompt" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try typeAscii(&s, &cfg, "draft");
    try std.testing.expectEqual(PromptMode.build, s.prompt_mode);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.tab, .mods = .{ .shift = true } }, &cfg));
    try std.testing.expectEqual(PromptMode.plan, s.prompt_mode);

    const prompt = try takePrompt(&s);
    defer std.testing.allocator.free(prompt);
    try std.testing.expectEqualStrings("draft", prompt);
    try s.prompt.insertSliceAtCursor(prompt);

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.tab, .mods = .{ .shift = true } }, &cfg));
    try std.testing.expectEqual(PromptMode.build, s.prompt_mode);
}

test "plan mode opens compact attachment overlays from @ and #" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.tab, .mods = .{ .shift = true } }, &cfg));
    try std.testing.expectEqual(PromptMode.plan, s.prompt_mode);

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = '@', .text = "@" }, &cfg));
    try std.testing.expect(s.overlay != null);
    try std.testing.expectEqual(PromptOverlayKind.session_picker, s.overlay.?.kind);

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.escape }, &cfg));
    try std.testing.expect(s.overlay == null);

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = '#', .text = "#" }, &cfg));
    try std.testing.expect(s.overlay != null);
    try std.testing.expectEqual(PromptOverlayKind.file_picker, s.overlay.?.kind);
}

test "insert mode submits and escape returns to normal mode first" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try typeAscii(&s, &cfg, "run this");
    try std.testing.expectEqual(Outcome.submit, try handleKey(&s, .{ .codepoint = vaxis.Key.enter }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.escape }, &cfg));
    try std.testing.expectEqual(Mode.normal, s.mode);
    try std.testing.expectEqual(Focus.timeline, s.focus);
    try std.testing.expectEqual(Outcome.back, try handleKey(&s, .{ .codepoint = vaxis.Key.escape }, &cfg));
}

test "insert mode ctrl-c enters normal mode without quitting" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try typeAscii(&s, &cfg, "draft");
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'c', .mods = .{ .ctrl = true } }, &cfg));
    try std.testing.expectEqual(Mode.normal, s.mode);
    try std.testing.expectEqual(Focus.timeline, s.focus);

    const got = try takePrompt(&s);
    defer std.testing.allocator.free(got);
    try std.testing.expectEqualStrings("draft", got);
}

test "normal mode i enters insert mode and plain text is ignored before that" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.escape }, &cfg));
    try std.testing.expectEqual(Mode.normal, s.mode);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'x', .text = "x" }, &cfg));

    var empty = try takePrompt(&s);
    std.testing.allocator.free(empty);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'i', .text = "i" }, &cfg));
    try std.testing.expectEqual(Mode.insert, s.mode);
    try std.testing.expectEqual(Focus.prompt, s.focus);

    try typeAscii(&s, &cfg, "x");
    empty = try takePrompt(&s);
    defer std.testing.allocator.free(empty);
    try std.testing.expectEqualStrings("x", empty);
}

test "normal mode slash enters sidebar search and escape exits it" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.escape }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = '/', .text = "/" }, &cfg));
    try std.testing.expect(s.sidebar_search_active);
    try std.testing.expectEqual(Focus.sidebar, s.focus);

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'c', .text = "c" }, &cfg));
    try std.testing.expectEqual(@as(usize, 1), s.sidebar_query.buf.realLength());
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.escape }, &cfg));
    try std.testing.expect(!s.sidebar_search_active);
    try std.testing.expectEqual(@as(usize, 0), s.sidebar_query.buf.realLength());
}

test "sidebar search treats letter shortcuts as text input" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.escape }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = '/', .text = "/" }, &cfg));

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'j', .text = "j" }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'k', .text = "k" }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'a', .text = "a" }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'd', .text = "d" }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = '?', .text = "?" }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'q', .text = "q" }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = '/', .text = "/" }, &cfg));

    const query = try sidebarSearchQuery(std.testing.allocator, &s);
    defer std.testing.allocator.free(query);
    try std.testing.expectEqualStrings("jkad?q/", query);
    try std.testing.expectEqual(@as(u32, 0), s.sidebar_selected);

    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.down }, &cfg));
    try std.testing.expectEqual(@as(u32, 1), s.sidebar_selected);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.up }, &cfg));
    try std.testing.expectEqual(@as(u32, 0), s.sidebar_selected);
}

test "delete confirmation requires repeated delete or enter" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try std.testing.expect(!try requestDelete(&s, "s1"));
    try std.testing.expect(s.pending_delete_session_id != null);
    try std.testing.expect(try requestDelete(&s, "s1"));
    s.clearPendingDelete();
    try std.testing.expect(!try requestDelete(&s, "s2"));
    s.clearPendingDelete();
    try std.testing.expect(s.pending_delete_session_id == null);
}

test "session switch reset enters insert mode with prompt focus" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    var cfg = try testConfig();
    defer cfg.deinit();

    try typeAscii(&s, &cfg, "draft prompt");
    s.mode = .normal;
    s.focus = .sidebar;
    s.scroll = timeline_scroll_step;
    s.sidebar_search_active = true;
    try s.sidebar_query.insertSliceAtCursor("sql");
    _ = try requestDelete(&s, "s1");

    s.resetForSessionSwitch();

    const prompt = try takePrompt(&s);
    defer std.testing.allocator.free(prompt);
    try std.testing.expectEqualStrings("", prompt);
    try std.testing.expectEqual(@as(u16, 0), s.scroll);
    try std.testing.expectEqual(Mode.insert, s.mode);
    try std.testing.expectEqual(Focus.prompt, s.focus);
    try std.testing.expect(!s.sidebar_search_active);
    try std.testing.expectEqual(@as(usize, 0), s.sidebar_query.buf.realLength());
    try std.testing.expect(s.pending_delete_session_id == null);
}

test "session switch reset clears plan mode attachments and overlay" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    s.prompt_mode = .plan;
    try openPromptOverlay(&s, .session_picker);
    _ = try appendAttachment(&s, .{ .session = .{
        .session_id = try std.testing.allocator.dupe(u8, "s1"),
        .label = try std.testing.allocator.dupe(u8, "parser work"),
    } });

    s.resetForSessionSwitch();

    try std.testing.expectEqual(PromptMode.build, s.prompt_mode);
    try std.testing.expectEqual(@as(usize, 0), s.attachments.items.len);
    try std.testing.expect(s.overlay == null);
}

test "session shortcuts work away from prompt focus" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    s.mode = .normal;
    s.focus = .timeline;
    s.scroll = timeline_scroll_step;
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'j', .text = "j" }, &cfg));
    try std.testing.expectEqual(Focus.sidebar, s.focus);
    try std.testing.expectEqual(@as(u32, 1), s.sidebar_selected);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'k', .text = "k" }, &cfg));
    try std.testing.expectEqual(@as(u32, 0), s.sidebar_selected);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.down }, &cfg));
    try std.testing.expectEqual(@as(u32, 1), s.sidebar_selected);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.up }, &cfg));
    try std.testing.expectEqual(@as(u32, 0), s.sidebar_selected);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'd', .mods = .{ .ctrl = true } }, &cfg));
    try std.testing.expectEqual(@as(u16, 0), s.scroll);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'u', .mods = .{ .ctrl = true } }, &cfg));
    try std.testing.expectEqual(@as(u16, timeline_scroll_step), s.scroll);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'I', .text = "I" }, &cfg));
    try std.testing.expect(!s.inspector_open);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'p', .text = "p" }, &cfg));
    try std.testing.expectEqual(Focus.prompt, s.focus);
    try std.testing.expectEqual(Mode.normal, s.mode);
}

test "session sidebar focus navigates rows and activates selection" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    s.mode = .normal;
    s.focus = .sidebar;
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'j', .text = "j" }, &cfg));
    try std.testing.expectEqual(@as(u32, 1), s.sidebar_selected);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.down }, &cfg));
    try std.testing.expectEqual(@as(u32, 2), s.sidebar_selected);
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'k', .text = "k" }, &cfg));
    try std.testing.expectEqual(@as(u32, 1), s.sidebar_selected);
    try std.testing.expectEqual(Outcome.sidebar_activate, try handleKey(&s, .{ .codepoint = vaxis.Key.enter }, &cfg));
}

test "session layout keeps prompt inside main pane on wide screens" {
    const layout = computeSessionLayout(180, 48, true);
    try std.testing.expectEqual(@as(u16, 40), layout.sidebar_w);
    try std.testing.expectEqual(@as(u16, 42), layout.inspector_w);
    try std.testing.expect(layout.main_x >= layout.sidebar_w);
    try std.testing.expect(layout.main_x + layout.main_w <= layout.inspector_x);
    try std.testing.expect(layout.inspector_x + layout.inspector_w <= 180);
    try std.testing.expect(layout.prompt_y >= layout.workspace_y);
    try std.testing.expect(layout.prompt_y + layout.prompt_h <= layout.footer_y);
}

test "session layout collapses inspector on narrow screens" {
    const layout = computeSessionLayout(100, 36, true);
    try std.testing.expectEqual(@as(u16, 0), layout.inspector_w);
    try std.testing.expect(layout.main_w > 0);
    try std.testing.expectEqual(layout.sidebar_w, layout.main_x);
}

test "session sidebar rows include project groups and running sessions" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const projects = [_]state.Project{
        testProject("sqlv", "sqlv", .active),
        testProject("dojo", "dojo", .active),
        testProject("pencil", "pencil", .archived),
    };
    const sessions = [_]state.Session{
        testSession("s1", "sqlv", "claude", .running),
        testSession("s2", "sqlv", "codex", .completed),
        testSession("s3", "dojo", "claude", .running),
    };
    const rows = try buildSidebarRows(a, &s, &projects, &sessions, sessions[0]);

    try std.testing.expectEqual(.section, rows[0].kind);
    try std.testing.expectEqualStrings("ACTIVE", rows[0].section);
    try std.testing.expectEqual(.project, rows[1].kind);
    try std.testing.expectEqualStrings("sqlv", rows[1].project.?.id);
    try std.testing.expectEqual(.session, rows[2].kind);
    try std.testing.expectEqualStrings("s1", rows[2].session.?.id);
    try std.testing.expectEqual(.project, rows[3].kind);
    try std.testing.expectEqualStrings("dojo", rows[3].project.?.id);
    try std.testing.expectEqual(.session, rows[4].kind);
    try std.testing.expectEqualStrings("s3", rows[4].session.?.id);
}

test "session sidebar activation opens selected session rows only" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const projects = [_]state.Project{
        testProject("sqlv", "sqlv", .active),
    };
    const sessions = [_]state.Session{
        testSession("s1", "sqlv", "claude", .running),
        testSession("s2", "sqlv", "codex", .running),
    };

    s.sidebar_selected = 0;
    const opened_first = try activateSidebarSelection(a, &s, &projects, &sessions, sessions[0]);
    try std.testing.expectEqualStrings("s1", opened_first.?);

    s.sidebar_selected = 1;
    const opened_second = try activateSidebarSelection(a, &s, &projects, &sessions, sessions[0]);
    try std.testing.expectEqualStrings("s2", opened_second.?);
}

test "session sidebar search filters session rows fuzzily" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const projects = [_]state.Project{
        testProject("sqlv", "sqlv", .active),
        testProject("dojo", "dojo", .active),
    };
    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 0, .kind = .user, .content = "inspect codex integration", .meta = "" },
    };
    const sessions = [_]state.Session{
        testSession("s1", "sqlv", "claude", .running),
        testSessionWithLog("s2", "dojo", "codex", .running, &log),
    };

    s.sidebar_search_active = true;
    try s.sidebar_query.insertSliceAtCursor("inspect");
    const rows = try buildSidebarRows(a, &s, &projects, &sessions, sessions[0]);
    try std.testing.expectEqual(@as(u32, 1), sidebarSelectableCount(rows));

    const opened = try activateSidebarSelection(a, &s, &projects, &sessions, sessions[0]);
    try std.testing.expectEqualStrings("s2", opened.?);
}

test "sessionBusy tracks in-flight turns from raw log" {
    const idle = [_]state.LogEntry{
        .{ .timestamp_ms = 1, .kind = .user, .content = "first", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .complete, .content = "Turn complete.", .meta = "" },
    };
    try std.testing.expect(!sessionBusy(&idle));

    const running = [_]state.LogEntry{
        .{ .timestamp_ms = 1, .kind = .user, .content = "first", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .complete, .content = "Turn complete.", .meta = "" },
        .{ .timestamp_ms = 3, .kind = .user, .content = "next prompt", .meta = "" },
        .{ .timestamp_ms = 4, .kind = .agent, .content = "working", .meta = "" },
    };
    try std.testing.expect(sessionBusy(&running));

    const no_log = [_]state.LogEntry{};
    try std.testing.expect(!sessionBusy(&no_log));
}

test "busyStatusLabel animates only in chrome" {
    try std.testing.expectEqualStrings("running", busyStatusLabel(false, 0));
    try std.testing.expectEqualStrings("working", busyStatusLabel(true, 0));
    try std.testing.expectEqualStrings("working.", busyStatusLabel(true, 1));
    try std.testing.expectEqualStrings("working..", busyStatusLabel(true, 2));
    try std.testing.expectEqualStrings("working...", busyStatusLabel(true, 3));
    try std.testing.expectEqualStrings("working", busyStatusLabel(true, 4));
}

test "sidebarSessionPreview uses first user message and flattens whitespace" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 0, .kind = .agent, .content = "booting", .meta = "" },
        .{ .timestamp_ms = 1, .kind = .user, .content = "Explain\nthis   project", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .user, .content = "later prompt", .meta = "" },
    };
    const preview = try sidebarSessionPreview(a, testSessionWithLog("s1", "sqlv", "claude", .running, &log));
    try std.testing.expectEqualStrings("Explain this project", preview);
}

test "sidebarSessionPreview falls back to title then status then default" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    var session = testSession("s1", "sqlv", "claude", .running);
    session.title = "custom title";
    session.status_text = "starting";
    const title_preview = try sidebarSessionPreview(a, session);
    try std.testing.expectEqualStrings("custom title", title_preview);

    session.title = "";
    const status_preview = try sidebarSessionPreview(a, session);
    try std.testing.expectEqualStrings("starting", status_preview);

    session.status_text = "";
    const default_preview = try sidebarSessionPreview(a, session);
    try std.testing.expectEqualStrings("(no initial task)", default_preview);
}

test "sessionMatchesQuery follows visible sidebar content" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const project = testProject("sqlv", "SQLite Viewer", .active);
    var session = testSession("s1", "sqlv", "claude", .running);
    session.title = "schema work";
    session.status_text = "starting up";
    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 1, .kind = .user, .content = "Explain the parser layout", .meta = "" },
    };
    session.log = &log;

    try std.testing.expect(try sessionMatchesQuery(a, session, project, "claude"));
    try std.testing.expect(try sessionMatchesQuery(a, session, project, "parser"));
    try std.testing.expect(try sessionMatchesQuery(a, session, project, "sqlite"));
    try std.testing.expect(!(try sessionMatchesQuery(a, session, project, "starting")));
}

fn testProject(id: []const u8, name: []const u8, status: state.ProjectStatus) state.Project {
    return .{
        .id = id,
        .name = name,
        .path = "/tmp",
        .status = status,
        .active_sessions = 0,
        .archived_sessions = 0,
        .touched_at_ms = 0,
    };
}

fn testSession(id: []const u8, project_id: []const u8, backend: []const u8, status: state.SessionStatus) state.Session {
    return .{
        .id = id,
        .project_id = project_id,
        .title = "test",
        .model = "opus-4.6",
        .backend = backend,
        .branch = "main",
        .status = status,
        .status_text = "working",
        .progress = 0,
        .started_at_ms = 0,
        .updated_at_ms = 0,
        .tokens = 0,
        .log = &.{},
    };
}

fn testSessionWithLog(id: []const u8, project_id: []const u8, backend: []const u8, status: state.SessionStatus, log: []const state.LogEntry) state.Session {
    var sess = testSession(id, project_id, backend, status);
    sess.log = log;
    return sess;
}

test "clippedText respects requested width" {
    try std.testing.expectEqualStrings("abc", clippedText("abcdef", 3));
    try std.testing.expectEqualStrings("abc", clippedText("abc", 8));
    try std.testing.expectEqualStrings("", clippedText("abc", 0));
    try std.testing.expectEqualStrings("sqlv —", clippedText("sqlv — SQLite viewer", 6));
}

test "timeline framed entries reserve enough card height" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const entry: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .user,
        .content = "short",
        .meta = "",
    };
    try std.testing.expect(try heightOf(a, entry, 80) >= 4);

    const reasoning: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .reasoning,
        .content = "short",
        .meta = "",
    };
    try std.testing.expectEqual(@as(u16, 2), try heightOf(a, reasoning, 80));
}

test "timeline height accounts for explicit multiline content" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const single: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .agent,
        .content = "one line",
        .meta = "",
    };
    const multi: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .agent,
        .content = "## Atelier\n\nfirst point\nsecond point",
        .meta = "",
    };

    try std.testing.expectEqual(@as(u16, 3), try markdownLineCount(a, "one\ntwo\nthree", 80));
    try std.testing.expect(try heightOf(a, multi, 80) > try heightOf(a, single, 80));
}

test "timelineViewport is anchored to latest rendered rows" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 0, .kind = .user, .content = "first", .meta = "" },
        .{ .timestamp_ms = 1, .kind = .agent, .content = "second", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .agent, .content = "third", .meta = "" },
    };
    const entries = try timelineEntries(a, &log);
    const total_h = try timelineContentHeight(a, entries, 80);

    const latest = timelineViewport(total_h, 5, 0);
    try std.testing.expectEqual(total_h, latest.bottom);
    try std.testing.expectEqual(total_h -| 5, latest.top);

    const older = timelineViewport(total_h, 5, timeline_scroll_step);
    try std.testing.expectEqual(total_h -| timeline_scroll_step, older.bottom);
    try std.testing.expectEqual(total_h -| 5 -| timeline_scroll_step, older.top);
}

test "timelineViewport scrolls within one tall grouped agent message" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 0, .kind = .agent, .content = "line 1", .meta = "" },
        .{ .timestamp_ms = 1, .kind = .agent, .content = "line 2", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .agent, .content = "line 3", .meta = "" },
        .{ .timestamp_ms = 3, .kind = .agent, .content = "line 4", .meta = "" },
        .{ .timestamp_ms = 4, .kind = .agent, .content = "line 5", .meta = "" },
        .{ .timestamp_ms = 5, .kind = .agent, .content = "line 6", .meta = "" },
        .{ .timestamp_ms = 6, .kind = .agent, .content = "line 7", .meta = "" },
    };
    const entries = try timelineEntries(a, &log);
    try std.testing.expectEqual(@as(usize, 1), entries.len);

    const block_h = try heightOf(a, entries[0], 80);
    const latest = timelineViewport(block_h, 5, 0);
    const older = timelineViewport(block_h, 5, timeline_scroll_step);

    try std.testing.expect(latest.top > older.top);
    try std.testing.expect(latest.bottom > older.bottom);
    try std.testing.expect(latest.top < block_h and latest.bottom > 0);
    try std.testing.expect(older.top < block_h and older.bottom > 0);
}

test "timelineEntryVisibility handles clipped entry ranges" {
    const viewport: TimelineViewport = .{ .top = 10, .bottom = 20, .total = 40, .max_scroll = 30 };

    const full = timelineEntryVisibility(12, 4, viewport).?;
    try std.testing.expectEqual(@as(u16, 2), full.draw_y);
    try std.testing.expectEqual(@as(u16, 0), full.clip_top);
    try std.testing.expectEqual(@as(u16, 4), full.height);

    const top_clipped = timelineEntryVisibility(6, 8, viewport).?;
    try std.testing.expectEqual(@as(u16, 0), top_clipped.draw_y);
    try std.testing.expectEqual(@as(u16, 4), top_clipped.clip_top);
    try std.testing.expectEqual(@as(u16, 4), top_clipped.height);

    const bottom_clipped = timelineEntryVisibility(18, 8, viewport).?;
    try std.testing.expectEqual(@as(u16, 8), bottom_clipped.draw_y);
    try std.testing.expectEqual(@as(u16, 0), bottom_clipped.clip_top);
    try std.testing.expectEqual(@as(u16, 2), bottom_clipped.height);

    const both_clipped = timelineEntryVisibility(5, 30, viewport).?;
    try std.testing.expectEqual(@as(u16, 0), both_clipped.draw_y);
    try std.testing.expectEqual(@as(u16, 5), both_clipped.clip_top);
    try std.testing.expectEqual(@as(u16, 10), both_clipped.height);

    try std.testing.expect(timelineEntryVisibility(0, 4, viewport) == null);
    try std.testing.expect(timelineEntryVisibility(20, 4, viewport) == null);
}

test "timelineEntryVisibility keeps tall markdown entry inside viewport" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const entry: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .agent,
        .content =
        \\# Title
        \\
        \\| Variable | Type | Purpose |
        \\| --- | --- | --- |
        \\| route | Route | Active screen |
        \\| ss | session.State | Focus, scroll, prompt |
        \\
        \\A long paragraph that should make the entry tall enough for the viewport to land inside it after resizing.
        ,
        .meta = "",
    };
    const block_h = try heightOf(a, entry, 42);
    try std.testing.expect(block_h > 8);

    const viewport: TimelineViewport = .{ .top = 5, .bottom = 11, .total = block_h, .max_scroll = block_h -| 6 };
    const vis = timelineEntryVisibility(0, block_h, viewport).?;
    try std.testing.expectEqual(@as(u16, 0), vis.draw_y);
    try std.testing.expectEqual(@as(u16, 5), vis.clip_top);
    try std.testing.expect(vis.height <= 6);
}

test "renderMarkdownLines formats headings lists and inline markers" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\## Atelier
        \\- **3 screens**: `Dashboard` and Session
    , 80);

    try std.testing.expectEqual(@as(usize, 2), lines.len);
    try std.testing.expectEqual(.heading2, lines[0].kind);
    try std.testing.expectEqual(.list, lines[1].kind);
    try std.testing.expectEqualStrings("Atelier", lines[0].text);
    try std.testing.expectEqualStrings("• 3 screens: Dashboard and Session", lines[1].text);
}

test "renderMarkdownLines preserves fenced code indentation" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\```zig
        \\    const x = 1;
        \\```
    , 80);

    try std.testing.expectEqual(@as(usize, 1), lines.len);
    try std.testing.expectEqual(.code, lines[0].kind);
    try std.testing.expectEqualStrings("    const x = 1;", lines[0].text);
}

test "renderMarkdownLines formats markdown tables" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\| Variable | Type | Purpose |
        \\| --- | :---: | ---: |
        \\| route | Route | Active screen |
    , 80);

    try std.testing.expectEqual(@as(usize, 3), lines.len);
    try std.testing.expectEqual(.table_header, lines[0].kind);
    try std.testing.expectEqual(.table_rule, lines[1].kind);
    try std.testing.expectEqual(.table, lines[2].kind);
    try std.testing.expect(std.mem.indexOf(u8, lines[0].text, "Variable") != null);
    try std.testing.expect(std.mem.indexOf(u8, lines[0].text, "│") != null);
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, "Active screen") != null);
}

test "renderMarkdownLines handles table alignment markers" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\| Left | Center | Right |
        \\| :--- | :---: | ---: |
        \\| x | y | z |
    , 80);

    try std.testing.expectEqual(@as(usize, 3), lines.len);
    try std.testing.expect(std.mem.startsWith(u8, lines[2].text, "x"));
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, " y ") != null);
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, "    z") != null);
}

test "renderMarkdownLines cleans inline markers inside table cells" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\| File | Purpose |
        \\| --- | --- |
        \\| `main.zig` | **Entry point** |
    , 80);

    try std.testing.expectEqual(@as(usize, 3), lines.len);
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, "`") == null);
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, "**") == null);
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, "main.zig") != null);
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, "Entry point") != null);
}

test "renderMarkdownLines clips wide tables to available width" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\| First column | Second column | Third column |
        \\| --- | --- | --- |
        \\| alpha value | beta value | gamma value |
    , 18);

    try std.testing.expectEqual(@as(usize, 3), lines.len);
    for (lines) |line| {
        try std.testing.expect(cellWidth(line.text) <= 18);
    }
}

test "renderMarkdownLines leaves malformed tables as plain markdown" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\| Name | Value |
        \\| nope | nope |
    , 80);

    try std.testing.expectEqual(@as(usize, 2), lines.len);
    try std.testing.expectEqual(.normal, lines[0].kind);
    try std.testing.expectEqual(.normal, lines[1].kind);
    try std.testing.expectEqualStrings("| Name | Value |", lines[0].text);
}

test "renderMarkdownLines keeps pipe characters inside fenced code" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\```
        \\| not | a table |
        \\| --- | --- |
        \\```
    , 80);

    try std.testing.expectEqual(@as(usize, 2), lines.len);
    try std.testing.expectEqual(.code, lines[0].kind);
    try std.testing.expectEqual(.code, lines[1].kind);
}

test "timeline height uses markdown table rows" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const entry: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .agent,
        .content =
        \\| Variable | Type |
        \\| --- | --- |
        \\| route | Route |
        \\| ss | session.State |
        ,
        .meta = "",
    };

    const rendered = try renderMarkdownLines(a, entry.content, 40);
    try std.testing.expectEqual(@as(usize, 4), rendered.len);
    try std.testing.expectEqual(@as(u16, 7), try heightOf(a, entry, 46));
}

test "timeline height uses markdown rendered rows" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const entry: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .agent,
        .content =
        \\# Title
        \\
        \\A paragraph that wraps into more than one rendered line when the message body is narrow.
        \\```zig
        \\    const value = "kept";
        \\```
        ,
        .meta = "",
    };

    const rendered = try renderMarkdownLines(a, entry.content, 24);
    try std.testing.expect(rendered.len >= 5);
    try std.testing.expect(try heightOf(a, entry, 30) >= rendered.len + 3);
}

test "visibleTimelineEntries hides turn-complete noise" {
    const a = std.testing.allocator;
    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 0, .kind = .user, .content = "run tests", .meta = "" },
        .{ .timestamp_ms = 1, .kind = .complete, .content = "Turn complete.", .meta = "task complete" },
        .{ .timestamp_ms = 2, .kind = .agent, .content = " Turn complete. \n", .meta = "" },
        .{ .timestamp_ms = 3, .kind = .agent, .content = "Done.", .meta = "task complete" },
    };
    const visible = try visibleTimelineEntries(a, &log);
    defer a.free(visible);

    try std.testing.expectEqual(@as(usize, 2), visible.len);
    try std.testing.expectEqualStrings("run tests", visible[0].content);
    try std.testing.expectEqualStrings("Done.", visible[1].content);
}

test "timelineEntries groups consecutive agent log lines into one block" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 0, .kind = .user, .content = "explain", .meta = "" },
        .{ .timestamp_ms = 1, .kind = .agent, .content = "## Atelier", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .agent, .content = "", .meta = "" },
        .{ .timestamp_ms = 3, .kind = .agent, .content = "- Dashboard", .meta = "" },
        .{ .timestamp_ms = 4, .kind = .agent, .content = "- Session", .meta = "" },
    };
    const entries = try timelineEntries(a, &log);

    try std.testing.expectEqual(@as(usize, 2), entries.len);
    try std.testing.expectEqual(.user, entries[0].kind);
    try std.testing.expectEqual(.agent, entries[1].kind);
    try std.testing.expectEqual(@as(i64, 1), entries[1].timestamp_ms);
    try std.testing.expectEqualStrings("## Atelier\n\n- Dashboard\n- Session", entries[1].content);
}

test "timelineEntries keeps separate agent turns split by user messages" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 0, .kind = .agent, .content = "first answer", .meta = "" },
        .{ .timestamp_ms = 1, .kind = .user, .content = "next prompt", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .agent, .content = "second answer", .meta = "" },
    };
    const entries = try timelineEntries(a, &log);

    try std.testing.expectEqual(@as(usize, 3), entries.len);
    try std.testing.expectEqualStrings("first answer", entries[0].content);
    try std.testing.expectEqualStrings("next prompt", entries[1].content);
    try std.testing.expectEqualStrings("second answer", entries[2].content);
}

test "timelineEntries filters turn-complete noise before grouping agents" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 0, .kind = .agent, .content = "line one", .meta = "" },
        .{ .timestamp_ms = 1, .kind = .complete, .content = "Turn complete.", .meta = "task complete" },
        .{ .timestamp_ms = 2, .kind = .agent, .content = "line two", .meta = "" },
    };
    const entries = try timelineEntries(a, &log);

    try std.testing.expectEqual(@as(usize, 1), entries.len);
    try std.testing.expectEqual(.agent, entries[0].kind);
    try std.testing.expectEqualStrings("line one\nline two", entries[0].content);
}

test "timelineLabel uses backend name for agent entries" {
    try std.testing.expectEqualStrings("claude", timelineLabel(.agent, "claude"));
    try std.testing.expectEqualStrings("codex", timelineLabel(.agent, "codex"));
    try std.testing.expectEqualStrings("agent", timelineLabel(.agent, ""));
    try std.testing.expectEqualStrings("YOU", timelineLabel(.user, "claude"));
}

test "clampTimelineScrollRows bounds row offsets" {
    var scroll: u16 = 50;
    clampTimelineScrollRows(&scroll, 30, 10);
    try std.testing.expectEqual(@as(u16, 20), scroll);

    clampTimelineScrollRows(&scroll, 8, 10);
    try std.testing.expectEqual(@as(u16, 0), scroll);
}

test "formatTimeOfDay emits unsigned zero-padded clock time" {
    const a = std.testing.allocator;
    {
        const t = try formatTimeOfDay(a, ((18 * 60 + 56) * 60) * 1000);
        defer a.free(t);
        try std.testing.expectEqualStrings("18:56", t);
        try std.testing.expect(std.mem.indexOfScalar(u8, t, '+') == null);
    }
    {
        const t = try formatTimeOfDay(a, ((8 * 60 + 5) * 60) * 1000);
        defer a.free(t);
        try std.testing.expectEqualStrings("08:05", t);
    }
    {
        const t = try formatTimeOfDay(a, 0);
        defer a.free(t);
        try std.testing.expectEqualStrings("00:00", t);
    }
}

test "timeline gutter separates timestamp rail and content" {
    const gutter = timelineGutter();
    try std.testing.expect(gutter.time_col + gutter.time_w < gutter.rail_col);
    try std.testing.expect(gutter.rail_col + 2 < gutter.content_x);
}
