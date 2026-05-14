//! Port of the "Proposition 3 Dark" frame (gMmoi): live session view with
//! a 3-pane layout (sidebar · timeline · inspector) and a prompt at the
//! bottom. Inspector collapses when the terminal is narrower than 140 cols.

const std = @import("std");
const vaxis = @import("vaxis");
const theme = @import("../theme.zig");
const state = @import("../state.zig");
const widgets = @import("../widgets.zig");
const config = @import("../config.zig");
const project_paths = @import("../project_paths.zig");
const runner = @import("../agents/runner.zig");

const zigimg = vaxis.zigimg;

pub const Focus = enum { prompt, timeline, sidebar };
pub const Mode = enum { normal, insert };
pub const PromptMode = enum { build, plan };

const Attachment = union(enum) {
    file: FileAttachment,
    image: ImageAttachment,
    session: SessionAttachment,

    fn deinit(self: *Attachment, a: std.mem.Allocator) void {
        switch (self.*) {
            .file => |*file| {
                a.free(file.relative_path);
                a.free(file.label);
            },
            .image => |*image| {
                a.free(image.absolute_path);
                a.free(image.label);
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
            .image => |image| image.label,
            .session => |sess| sess.label,
        };
    }
};

const FileAttachment = struct {
    relative_path: []u8,
    label: []u8,
};

const ImageAttachment = struct {
    absolute_path: []u8,
    label: []u8,
    format: ImageFormat,
    width: u32,
    height: u32,
    size_bytes: u64,
};

const ImageFormat = enum { png, jpg, jpeg, webp, gif };

const SessionAttachment = struct {
    session_id: []u8,
    label: []u8,
};

pub const PasteResult = struct {
    attached_images: usize = 0,
    inserted_text: bool = false,
};

pub const Submission = struct {
    backend_prompt: []const u8,
    display_prompt: []const u8,
    attachments: []state.LogAttachment,

    pub fn deinit(self: *Submission, a: std.mem.Allocator) void {
        a.free(self.backend_prompt);
        a.free(self.display_prompt);
        for (self.attachments) |*attachment| attachment.deinit(a);
        a.free(self.attachments);
        self.* = undefined;
    }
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
    pending_clear_session_id: ?[]u8,
    inspector_open: bool,
    inspector_git_cache: ?GitCache,
    prompt: vaxis.widgets.TextInput,
    prompt_history_active: bool,
    prompt_history_index: usize,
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
            .pending_clear_session_id = null,
            .inspector_open = true,
            .inspector_git_cache = null,
            .prompt = .init(allocator),
            .prompt_history_active = false,
            .prompt_history_index = 0,
            .attachments = .empty,
            .overlay = null,
        };
    }

    pub fn deinit(self: *State) void {
        self.clearCollapsedProjects();
        self.clearPendingDelete();
        self.clearPendingClear();
        self.clearPromptOverlay();
        self.clearAttachments();
        self.clearInspectorGitCache();
        self.collapsed_projects.deinit(self.allocator);
        self.sidebar_query.deinit();
        self.prompt.deinit();
        self.attachments.deinit(self.allocator);
    }

    pub fn reset(self: *State) void {
        self.prompt.clearAndFree();
        self.clearPromptHistoryRecall();
        self.focus = .prompt;
        self.mode = .insert;
        self.prompt_mode = .build;
        self.scroll = 0;
        self.sidebar_selected = 0;
        self.clearCollapsedProjects();
        self.sidebar_search_active = false;
        self.sidebar_query.clearAndFree();
        self.clearPendingDelete();
        self.clearPendingClear();
        self.clearPromptOverlay();
        self.clearAttachments();
        self.clearInspectorGitCache();
    }

    pub fn resetForSessionSwitch(self: *State) void {
        self.prompt.clearAndFree();
        self.clearPromptHistoryRecall();
        self.scroll = 0;
        self.mode = .insert;
        self.prompt_mode = .build;
        self.focus = .prompt;
        self.sidebar_search_active = false;
        self.sidebar_query.clearAndFree();
        self.clearPendingDelete();
        self.clearPendingClear();
        self.clearPromptOverlay();
        self.clearAttachments();
        self.clearInspectorGitCache();
    }

    fn clearCollapsedProjects(self: *State) void {
        for (self.collapsed_projects.items) |id| self.allocator.free(id);
        self.collapsed_projects.clearRetainingCapacity();
    }

    pub fn clearPendingDelete(self: *State) void {
        if (self.pending_delete_session_id) |id| self.allocator.free(id);
        self.pending_delete_session_id = null;
    }

    pub fn clearPendingClear(self: *State) void {
        if (self.pending_clear_session_id) |id| self.allocator.free(id);
        self.pending_clear_session_id = null;
    }

    fn clearPromptOverlay(self: *State) void {
        if (self.overlay) |*overlay| overlay.deinit();
        self.overlay = null;
    }

    fn clearAttachments(self: *State) void {
        for (self.attachments.items) |*attachment| attachment.deinit(self.allocator);
        self.attachments.clearRetainingCapacity();
    }

    fn clearPromptHistoryRecall(self: *State) void {
        self.prompt_history_active = false;
        self.prompt_history_index = 0;
    }

    fn clearInspectorGitCache(self: *State) void {
        if (self.inspector_git_cache) |*cache| cache.deinit(self.allocator);
        self.inspector_git_cache = null;
    }
};

pub const Outcome = enum {
    none,
    back,
    submit,
    sidebar_activate,
    create_sub_session,
    delete_session_requested,
    clear_session_requested,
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
        if (isPromptNewlineKey(key)) return true;
        if (key.matches(vaxis.Key.up, .{}) or key.matches(vaxis.Key.down, .{})) return true;
        return widgets.textInputOwnsKey(key);
    }

    if (s.sidebar_search_active) {
        if (key.matches(vaxis.Key.escape, .{}) or key.matches(vaxis.Key.enter, .{})) return true;
        if (key.matches(vaxis.Key.down, .{}) or key.matches(vaxis.Key.up, .{})) return true;
        return widgets.textInputOwnsKey(key);
    }

    if (s.pending_delete_session_id != null or s.pending_clear_session_id != null) {
        if (key.matches(vaxis.Key.enter, .{}) or key.matches(vaxis.Key.escape, .{})) return true;
    }

    if (key.matches('/', .{}) or key.matches('j', .{}) or key.matches('k', .{})) return true;
    if (key.matches('a', .{}) or key.matches('d', .{}) or key.matches('c', .{}) or key.matches(vaxis.Key.enter, .{})) return true;
    if (key.matches(vaxis.Key.down, .{}) or key.matches(vaxis.Key.up, .{})) return true;
    return false;
}

pub fn handleKey(s: *State, key: vaxis.Key, cfg: *const config.Config) !Outcome {
    return handleKeyWithHistory(s, key, cfg, null);
}

pub fn handleKeyWithSession(s: *State, key: vaxis.Key, cfg: *const config.Config, session: ?state.Session) !Outcome {
    const log: ?[]const state.LogEntry = if (session) |sess| sess.log else null;
    return handleKeyWithHistory(s, key, cfg, log);
}

pub fn handleKeyWithHistory(s: *State, key: vaxis.Key, cfg: *const config.Config, log: ?[]const state.LogEntry) !Outcome {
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
        if (isPromptNewlineKey(key)) {
            s.focus = .prompt;
            s.clearPromptHistoryRecall();
            try insertNormalizedPromptText(s, "\n");
            return .none;
        }
        if (key.matches(vaxis.Key.up, .{})) {
            s.focus = .prompt;
            if (try recallPromptHistory(s, log, .older)) return .none;
            promptCursorMoveUp(s);
            return .none;
        }
        if (key.matches(vaxis.Key.down, .{})) {
            s.focus = .prompt;
            if (try recallPromptHistory(s, log, .newer)) return .none;
            promptCursorMoveDown(s);
            return .none;
        }
        if (promptKeyTextNeedsNormalization(key)) |text| {
            s.focus = .prompt;
            s.clearPromptHistoryRecall();
            try insertNormalizedPromptText(s, text);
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
        if (promptKeyCancelsHistoryRecall(key)) s.clearPromptHistoryRecall();
        try s.prompt.update(.{ .key_press = key });
        return .none;
    }

    if (s.sidebar_search_active) {
        return handleSidebarSearchKey(s, key);
    }

    if (s.pending_delete_session_id != null and key.matches(vaxis.Key.enter, .{})) {
        return .delete_session_requested;
    }
    if (s.pending_clear_session_id != null and key.matches(vaxis.Key.enter, .{})) {
        return .clear_session_requested;
    }
    if ((s.pending_delete_session_id != null or s.pending_clear_session_id != null) and key.matches(vaxis.Key.escape, .{})) {
        s.clearPendingDelete();
        s.clearPendingClear();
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
    if (key.matches('c', .{})) return .clear_session_requested;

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
    s.clearPendingClear();
}

fn moveSidebarSelection(s: *State, direction: SidebarDirection) void {
    s.focus = .sidebar;
    s.clearPendingDelete();
    s.clearPendingClear();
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

const PromptHistoryDirection = enum { older, newer };

fn recallPromptHistory(s: *State, log: ?[]const state.LogEntry, direction: PromptHistoryDirection) !bool {
    const entries = log orelse return false;
    const current_len = promptBufferLen(s);
    if (!s.prompt_history_active) {
        if (direction != .older or current_len != 0) return false;
        const prompt = userPromptAtHistoryIndex(entries, 0) orelse return false;
        try replacePromptText(s, prompt);
        s.prompt_history_active = true;
        s.prompt_history_index = 0;
        return true;
    }

    switch (direction) {
        .older => {
            const next_index = s.prompt_history_index + 1;
            const prompt = userPromptAtHistoryIndex(entries, next_index) orelse return true;
            try replacePromptText(s, prompt);
            s.prompt_history_index = next_index;
            return true;
        },
        .newer => {
            if (s.prompt_history_index == 0) {
                s.prompt.clearRetainingCapacity();
                s.clearPromptHistoryRecall();
                return true;
            }
            const next_index = s.prompt_history_index - 1;
            const prompt = userPromptAtHistoryIndex(entries, next_index) orelse return true;
            try replacePromptText(s, prompt);
            s.prompt_history_index = next_index;
            return true;
        },
    }
}

fn userPromptAtHistoryIndex(log: []const state.LogEntry, target_index: usize) ?[]const u8 {
    var found: usize = 0;
    var i = log.len;
    while (i > 0) {
        i -= 1;
        const entry = log[i];
        if (entry.kind != .user) continue;
        if (std.mem.trim(u8, entry.content, " \t\r\n").len == 0) continue;
        if (found == target_index) return entry.content;
        found += 1;
    }
    return null;
}

fn replacePromptText(s: *State, text: []const u8) !void {
    s.prompt.clearRetainingCapacity();
    try s.prompt.insertSliceAtCursor(text);
}

fn promptKeyCancelsHistoryRecall(key: vaxis.Key) bool {
    if (key.codepoint == vaxis.Key.left or key.codepoint == vaxis.Key.right) return true;
    if (key.matches('b', .{ .ctrl = true }) or key.matches('f', .{ .ctrl = true })) return true;
    if (key.matches('b', .{ .alt = true }) or key.matches('f', .{ .alt = true })) return true;

    if (key.text != null) return true;
    if (key.matches(vaxis.Key.backspace, .{}) or key.matches(vaxis.Key.backspace, .{ .alt = true })) return true;
    if (key.matches(vaxis.Key.delete, .{})) return true;
    if (key.matches('d', .{ .ctrl = true }) or key.matches('d', .{ .alt = true })) return true;
    if (key.matches('k', .{ .ctrl = true }) or key.matches('u', .{ .ctrl = true })) return true;
    if (key.matches('w', .{ .ctrl = true })) return true;
    return false;
}

fn isPromptNewlineKey(key: vaxis.Key) bool {
    if (!key.mods.ctrl or !key.mods.shift) return false;
    if (key.mods.alt or key.mods.super or key.mods.hyper or key.mods.meta) return false;
    if (key.codepoint == 'j' or key.codepoint == 'J') return true;
    if (key.base_layout_codepoint) |base| {
        if (base == 'j' or base == 'J') return true;
    }
    return false;
}

const MAX_PROMPT_INPUT_ROWS: u16 = 10;

/// Total lines in the prompt (number of line breaks + 1, minimum 1).
fn promptLineCount(s: *const State) u16 {
    var count: u16 = 1;
    for (s.prompt.buf.firstHalf()) |c| {
        if (c == '\n' or c == '\r') count += 1;
    }
    for (s.prompt.buf.secondHalf()) |c| {
        if (c == '\n' or c == '\r') count += 1;
    }
    return count;
}

/// Byte offset of the start of the line the cursor is on (within firstHalf).
fn promptCurrentLineStart(first: []const u8) usize {
    var i: usize = first.len;
    while (i > 0) : (i -= 1) {
        if (first[i - 1] == '\n' or first[i - 1] == '\r') return i;
    }
    return 0;
}

/// Byte offset of the end of the line the cursor is on (within secondHalf,
/// relative to secondHalf's start; a value of `second.len` means end-of-buffer).
fn promptCurrentLineEnd(second: []const u8) usize {
    for (second, 0..) |c, i| if (c == '\n' or c == '\r') return i;
    return second.len;
}

/// Display-width column of the cursor on its current line.
fn promptCursorDisplayCol(s: *const State) u16 {
    const first = s.prompt.buf.firstHalf();
    const start = promptCurrentLineStart(first);
    return lineDisplayWidth(first[start..]);
}

/// Row of the cursor (0-based) = count of line breaks in firstHalf.
fn promptCursorRow(s: *const State) u16 {
    var row: u16 = 0;
    for (s.prompt.buf.firstHalf()) |c| {
        if (c == '\n' or c == '\r') row += 1;
    }
    return row;
}

fn lineDisplayWidth(line: []const u8) u16 {
    var w: u16 = 0;
    var iter = vaxis.unicode.graphemeIterator(line);
    while (iter.next()) |g| {
        const b = g.bytes(line);
        w += vaxis.gwidth.gwidth(b, .unicode);
    }
    return w;
}

/// Return the byte offset within `line` at which the cumulative display width
/// first reaches or exceeds `target_col`. Clamps to the end of the line.
fn byteOffsetForColumn(line: []const u8, target_col: u16) usize {
    var col: u16 = 0;
    var offset: usize = 0;
    var iter = vaxis.unicode.graphemeIterator(line);
    while (iter.next()) |g| {
        const b = g.bytes(line);
        const w: u16 = vaxis.gwidth.gwidth(b, .unicode);
        if (col + w > target_col) return offset;
        col += w;
        offset += b.len;
    }
    return offset;
}

fn promptCursorMoveUp(s: *State) void {
    const first = s.prompt.buf.firstHalf();
    const cur_start = promptCurrentLineStart(first);
    if (cur_start == 0) return;
    const prev_end = cur_start - 1;
    var prev_start: usize = 0;
    var i: usize = prev_end;
    while (i > 0) : (i -= 1) {
        if (first[i - 1] == '\n') {
            prev_start = i;
            break;
        }
    }
    const target_col = promptCursorDisplayCol(s);
    const prev_line = first[prev_start..prev_end];
    const target_byte = byteOffsetForColumn(prev_line, target_col);
    const new_cursor_offset = prev_start + target_byte;
    s.prompt.buf.moveGapLeft(first.len - new_cursor_offset);
}

fn promptCursorMoveDown(s: *State) void {
    const second = s.prompt.buf.secondHalf();
    const nl_in_second = promptCurrentLineEnd(second);
    if (nl_in_second == second.len) return;
    const next_start = nl_in_second + 1;
    var next_end: usize = second.len;
    var j: usize = next_start;
    while (j < second.len) : (j += 1) {
        if (second[j] == '\n') {
            next_end = j;
            break;
        }
    }
    const target_col = promptCursorDisplayCol(s);
    const next_line = second[next_start..next_end];
    const target_byte = byteOffsetForColumn(next_line, target_col);
    s.prompt.buf.moveGapRight(next_start + target_byte);
}

fn removeLastAttachment(s: *State) void {
    if (s.attachments.items.len == 0) return;
    var attachment = s.attachments.pop() orelse return;
    attachment.deinit(s.allocator);
}

fn promptKeyTextNeedsNormalization(key: vaxis.Key) ?[]const u8 {
    const text = key.text orelse return null;
    if (std.mem.indexOfAny(u8, text, "\r\n") == null) return null;
    if (isPromptNewlineKey(key)) return text;
    if (key.codepoint == vaxis.Key.enter and !key.mods.shift and !key.mods.alt and !key.mods.super and !key.mods.hyper and !key.mods.meta) {
        if (!key.mods.ctrl) return null;
        if (key.mods.ctrl and !key.mods.caps_lock and !key.mods.num_lock) return null;
    }
    return text;
}

fn insertNormalizedPromptText(s: *State, text: []const u8) !void {
    if (std.mem.indexOfAny(u8, text, "\r") == null) {
        try s.prompt.insertSliceAtCursor(text);
        return;
    }

    const normalized = try normalizePromptLineEndings(s.allocator, text);
    defer s.allocator.free(normalized);
    try s.prompt.insertSliceAtCursor(normalized);
}

fn normalizePromptLineEndings(a: std.mem.Allocator, text: []const u8) ![]u8 {
    var out: std.ArrayList(u8) = .empty;
    var i: usize = 0;
    while (i < text.len) : (i += 1) {
        const c = text[i];
        if (c == '\r') {
            try out.append(a, '\n');
            if (i + 1 < text.len and text[i + 1] == '\n') i += 1;
            continue;
        }
        try out.append(a, c);
    }
    return out.toOwnedSlice(a);
}

pub fn handlePaste(
    a: std.mem.Allocator,
    s: *State,
    text: []const u8,
    session: state.Session,
    projects: []const state.Project,
) !PasteResult {
    if (try maybeAttachDroppedImages(a, s, text, session, projects)) |attached| {
        return .{ .attached_images = attached };
    }

    if (s.sidebar_search_active) {
        try s.sidebar_query.insertSliceAtCursor(text);
        return .{ .inserted_text = true };
    }
    if (s.overlay) |*overlay| {
        try overlay.query.insertSliceAtCursor(text);
        overlay.selected = 0;
        return .{ .inserted_text = true };
    }
    if (s.mode == .insert) {
        s.focus = .prompt;
        s.clearPromptHistoryRecall();
        try insertNormalizedPromptText(s, text);
        return .{ .inserted_text = true };
    }
    return .{};
}

fn maybeAttachDroppedImages(
    a: std.mem.Allocator,
    s: *State,
    text: []const u8,
    session: state.Session,
    projects: []const state.Project,
) !?usize {
    var arena = std.heap.ArenaAllocator.init(a);
    defer arena.deinit();
    const temp = arena.allocator();

    const parsed = try parseDroppedImageAttachments(temp, text, session, projects);
    if (!parsed.recognized) return null;

    var attached: usize = 0;
    for (parsed.attachments) |image| {
        const added = try appendAttachment(s, .{ .image = .{
            .absolute_path = try s.allocator.dupe(u8, image.absolute_path),
            .label = try s.allocator.dupe(u8, image.label),
            .format = image.format,
            .width = image.width,
            .height = image.height,
            .size_bytes = image.size_bytes,
        } });
        if (added) attached += 1;
    }
    if (attached > 0) {
        s.focus = .prompt;
        s.clearPromptOverlay();
    }
    return attached;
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
        .clear_session => .clear_session_requested,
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
    s.clearPromptHistoryRecall();
    const raw = try s.prompt.toOwnedSlice();
    errdefer s.allocator.free(raw);
    if (std.mem.indexOfAny(u8, raw, "\r") == null) return raw;

    const normalized = try normalizePromptLineEndings(s.allocator, raw);
    s.allocator.free(raw);
    return normalized;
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

    const prelim_layout = computeSessionLayout(
        root.width,
        root.height,
        s.inspector_open,
        wantsPromptContext(s),
        promptLineCount(s),
    );
    const layout = computeSessionLayout(
        root.width,
        root.height,
        s.inspector_open,
        wantsPromptContext(s),
        promptVisualLineCount(s, promptInputWidthForMain(prelim_layout.main_w, s.mode, s.prompt_mode)),
    );

    try drawTopbar(a, root.child(.{ .height = layout.top_h }), p, session);

    const footer = root.child(.{
        .y_off = @intCast(layout.footer_y),
        .height = layout.footer_h,
    });
    try drawFooter(a, footer, p, cfg, s.focus, s.mode, busy);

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

fn computeSessionLayout(
    width: u16,
    height: u16,
    inspector_open: bool,
    wants_prompt_context: bool,
    prompt_line_count: u16,
) SessionLayout {
    const top_h: u16 = if (height >= 16) 3 else 2;
    const footer_h: u16 = if (height >= 20) 2 else 1;
    const footer_y: u16 = if (height > footer_h) height - footer_h else 0;
    const workspace_y = top_h;
    const workspace_h: u16 = if (height > top_h + footer_h) height - top_h - footer_h else 0;
    const base_prompt_h: u16 = if (wants_prompt_context and workspace_h >= 13)
        6
    else if (workspace_h >= 12)
        5
    else if (workspace_h >= 8)
        4
    else
        0;
    const extra_input_rows: u16 = @min(
        prompt_line_count -| 1,
        MAX_PROMPT_INPUT_ROWS -| 1,
    );
    const prompt_cap: u16 = if (workspace_h > 8) workspace_h / 2 else workspace_h;
    const prompt_h: u16 = if (base_prompt_h == 0)
        0
    else
        @min(base_prompt_h + extra_input_rows, prompt_cap);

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

fn drawFooter(a: std.mem.Allocator, foot: vaxis.Window, p: theme.Palette, cfg: *const config.Config, focus: Focus, mode: Mode, busy: bool) !void {
    widgets.fillBg(foot, p.surface);
    widgets.hline(foot, 0, p.border, p.surface);

    const row: u16 = if (foot.height > 1) 1 else 0;
    const left_text = if (mode == .normal and focus == .sidebar)
        try std.fmt.allocPrint(a, "[/] search    [j/k] agents    [enter] open    [a] new agent    [c] clear    [d] delete    [i] insert", .{})
    else switch (mode) {
        .insert => if (busy)
            try std.fmt.allocPrint(a, "[esc] normal    [esc esc] cancel request    [enter] run    [ctrl+u/d] scroll", .{})
        else
            try std.fmt.allocPrint(a, "[esc] normal    [ctrl+c] normal    [enter] run    [ctrl+u/d] scroll", .{}),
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
        const inspector = try computeInspectorData(a, s, session, busy);
        drawInspector(insp, p, inspector);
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
    _ = current;
    var rows: std.ArrayList(SidebarRow) = .empty;
    const raw_query = try sidebarSearchQuery(a, s);
    const query = std.mem.trim(u8, raw_query, " \t\r\n");

    const ordered_projects = try a.dupe(state.Project, projects);
    std.mem.sort(state.Project, ordered_projects, {}, projectSidebarLessThan);

    for (ordered_projects) |proj| {
        _ = try appendProjectSidebarRows(a, &rows, s, proj, sessions, query);
    }

    return rows.toOwnedSlice(a);
}

fn projectSidebarLessThan(_: void, lhs: state.Project, rhs: state.Project) bool {
    if (!std.ascii.eqlIgnoreCase(lhs.name, rhs.name)) return asciiLessThanIgnoreCase(lhs.name, rhs.name);
    return std.mem.lessThan(u8, lhs.id, rhs.id);
}

fn asciiLessThanIgnoreCase(lhs: []const u8, rhs: []const u8) bool {
    const n = @min(lhs.len, rhs.len);
    var i: usize = 0;
    while (i < n) : (i += 1) {
        const l = std.ascii.toLower(lhs[i]);
        const r = std.ascii.toLower(rhs[i]);
        if (l != r) return l < r;
    }
    if (lhs.len != rhs.len) return lhs.len < rhs.len;
    return std.mem.lessThan(u8, lhs, rhs);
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
    query: []const u8,
) !bool {
    const expanded = query.len > 0 or !isProjectCollapsed(s, proj.id);
    const project_row_index = rows.items.len;
    try rows.append(a, .{ .kind = .project, .project = proj, .expanded = expanded });
    if (!expanded) return query.len == 0;

    var appended_session = false;
    for (sessions) |sess| {
        if (!std.mem.eql(u8, sess.project_id, proj.id)) continue;
        if (!try sessionMatchesQuery(a, sess, proj, query)) continue;
        try rows.append(a, .{ .kind = .session, .session = sess });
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
    const is_hovered = selected and s.mode == .normal and s.focus == .sidebar;
    const row_bg = if (is_current) p.surface_select else if (is_hovered) p.surface else p.bg;
    fillSidebarRow(sb, y, row_bg);

    const dot_fg = if (sess.status == .running) p.live else p.inactive;
    const label = if (sess.backend.len > 0) sess.backend else sess.model;
    const marker_text: []const u8 = if (is_current) "▌ " else if (is_hovered) "› " else "  ";
    const marker_fg = if (is_current) p.accent_purple else if (is_hovered) p.text else p.bg;
    const content_fg = if (is_current or is_hovered) p.text else p.muted;

    // Keep every session row on the same columns:
    // marker at x=2, status dot at x=4, backend at x=6, preview after backend.
    const label_x: u16 = 6;
    const row = [_]vaxis.Segment{
        .{ .text = marker_text, .style = .{ .fg = marker_fg, .bg = row_bg, .bold = true } },
        .{ .text = "● ", .style = .{ .fg = dot_fg, .bg = row_bg } },
        .{ .text = label, .style = .{ .fg = content_fg, .bg = row_bg, .bold = is_current or is_hovered } },
        .{ .text = "  ", .style = .{ .bg = row_bg } },
    };
    widgets.printLeft(sb, y, 2, &row);

    const preview = sidebarSessionPreview(a, sess) catch sess.title;
    const preview_x: u16 = @min(sb.width, label_x + @as(u16, @intCast(label.len)) + 2);
    const preview_w: u16 = if (sb.width > preview_x + 2)
        sb.width - preview_x - 2
    else
        0;
    printClipped(sb, y, preview_x, preview_w, preview, .{ .fg = content_fg, .bg = row_bg, .bold = is_current });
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
    s.clearPendingClear();
    s.pending_delete_session_id = try s.allocator.dupe(u8, session_id);
    return false;
}

pub fn requestClear(s: *State, session_id: []const u8) !bool {
    if (s.pending_clear_session_id) |pending| {
        if (std.mem.eql(u8, pending, session_id)) return true;
    }
    s.clearPendingDelete();
    s.clearPendingClear();
    s.pending_clear_session_id = try s.allocator.dupe(u8, session_id);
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
    var idx: usize = 0;
    while (idx < log.len) {
        const entry = log[idx];
        if (isHiddenTimelineEntry(entry)) {
            idx += 1;
            continue;
        }

        if (isToolArgumentEcho(entry)) {
            if (nextVisibleLogKind(log, idx + 1)) |next_kind| {
                if (next_kind == .tool) {
                    idx += 1;
                    continue;
                }
            }
        }

        if (entry.kind == .tool) {
            const start = idx;
            idx += 1;
            var seen_start = isToolStartMeta(entry.meta);
            while (idx < log.len) {
                const next = log[idx];
                if (isHiddenTimelineEntry(next) or next.kind != .tool) break;
                if (seen_start and isToolStartMeta(next.meta)) break;
                if (isToolStartMeta(next.meta)) seen_start = true;
                idx += 1;
            }
            try out.append(a, try compactTimelineToolEntries(a, log[start..idx]));
            continue;
        }

        if (entry.kind == .agent and out.items.len > 0 and out.items[out.items.len - 1].kind == .agent) {
            const last = &out.items[out.items.len - 1];
            const separator = if (isInlineAgentChunk(last.meta) or isInlineAgentChunk(entry.meta)) "" else "\n";
            last.content = try std.fmt.allocPrint(a, "{s}{s}{s}", .{ last.content, separator, entry.content });
            last.meta = if (entry.meta.len > 0) entry.meta else "";
            idx += 1;
            continue;
        }
        try out.append(a, entry);
        idx += 1;
    }
    return out.toOwnedSlice(a);
}

const ToolSummaryParts = struct {
    name: []const u8,
    detail: []const u8,
};

fn compactTimelineToolEntries(a: std.mem.Allocator, entries: []const state.LogEntry) !state.LogEntry {
    std.debug.assert(entries.len > 0);
    var name: []const u8 = "";
    var args: []const u8 = "";
    var output: std.ArrayList(u8) = .empty;

    for (entries) |entry| {
        const parts = splitToolSummary(entry.content);
        if (name.len == 0) {
            if (parts.name.len > 0) {
                name = parts.name;
            } else if (toolNameFromMeta(entry.meta)) |meta_name| {
                name = meta_name;
            }
        }

        const detail = parts.detail;
        if (detail.len == 0) continue;

        if (isToolOutputMeta(entry.meta)) {
            if (args.len == 0 or !std.mem.eql(u8, detail, args)) try appendUniqueToolDetail(a, &output, detail);
        } else if (isToolUpdateMeta(entry.meta)) {
            if (args.len == 0) {
                args = detail;
            } else if (!std.mem.eql(u8, detail, args)) {
                try appendUniqueToolDetail(a, &output, detail);
            }
        } else if (args.len == 0) {
            args = detail;
        } else if (!std.mem.eql(u8, detail, args)) {
            try appendUniqueToolDetail(a, &output, detail);
        }
    }

    const content = if (args.len > 0 and output.items.len > 0)
        try std.fmt.allocPrint(a, "{s}\n{s}", .{ args, output.items })
    else if (args.len > 0)
        args
    else if (output.items.len > 0)
        try output.toOwnedSlice(a)
    else
        entries[0].content;

    return .{
        .timestamp_ms = entries[0].timestamp_ms,
        .kind = .tool,
        .content = content,
        .meta = if (name.len > 0) name else entries[0].meta,
        .attachments = entries[0].attachments,
    };
}

fn splitToolSummary(text: []const u8) ToolSummaryParts {
    const trimmed = std.mem.trim(u8, text, " \t\r\n");
    if (std.mem.indexOf(u8, trimmed, " — ")) |sep| {
        return .{
            .name = std.mem.trim(u8, trimmed[0..sep], " \t\r\n"),
            .detail = std.mem.trim(u8, trimmed[sep + " — ".len ..], " \t\r\n"),
        };
    }
    return .{ .name = "", .detail = trimmed };
}

fn appendUniqueToolDetail(a: std.mem.Allocator, out: *std.ArrayList(u8), detail: []const u8) !void {
    if (detail.len == 0) return;
    if (out.items.len > 0 and std.mem.indexOf(u8, out.items, detail) != null) return;
    if (out.items.len > 0) try out.append(a, '\n');
    try out.appendSlice(a, detail);
}

fn toolNameFromMeta(meta: []const u8) ?[]const u8 {
    if (std.mem.startsWith(u8, meta, "tool:")) return meta["tool:".len..];
    if (meta.len == 0 or isToolLifecycleMeta(meta)) return null;
    return meta;
}

fn isToolLifecycleMeta(meta: []const u8) bool {
    return std.mem.indexOf(u8, meta, "tool_") != null or
        std.mem.indexOf(u8, meta, "toolExecution") != null;
}

fn isToolStartMeta(meta: []const u8) bool {
    return std.mem.indexOf(u8, meta, "start") != null or
        std.mem.eql(u8, meta, "tool_use");
}

fn isToolUpdateMeta(meta: []const u8) bool {
    return std.mem.indexOf(u8, meta, "update") != null or
        std.mem.indexOf(u8, meta, "delta") != null;
}

fn isToolOutputMeta(meta: []const u8) bool {
    return std.mem.indexOf(u8, meta, "end") != null or
        std.mem.indexOf(u8, meta, "result") != null or
        std.mem.indexOf(u8, meta, "output") != null;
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

fn isInlineAgentChunk(meta: []const u8) bool {
    return std.mem.eql(u8, meta, "stream_chunk");
}

fn isToolArgumentEcho(entry: state.LogEntry) bool {
    if (entry.kind != .agent or !isInlineAgentChunk(entry.meta)) return false;
    const content = std.mem.trim(u8, entry.content, " \t\r\n");
    if (content.len < 2 or content[0] != '{' or content[content.len - 1] != '}') return false;
    return std.mem.indexOf(u8, content, "\"command\"") != null or
        std.mem.indexOf(u8, content, "\"path\"") != null or
        std.mem.indexOf(u8, content, "\"edits\"") != null;
}

fn nextVisibleLogKind(log: []const state.LogEntry, start: usize) ?state.LogKind {
    var idx = start;
    while (idx < log.len) : (idx += 1) {
        if (!isHiddenTimelineEntry(log[idx])) return log[idx].kind;
    }
    return null;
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
    // Tool calls are timeline metadata, not transcript content: keep them to
    // one compact row regardless of how much output the tool returned.
    if (entry.kind == .tool) return 1;

    // 1 line label + wrapped content lines
    const body_w: u16 = if (entry.kind == .reasoning) w else w -| 6;
    const wrapped = try entryLineCount(a, entry, body_w);
    if (entry.kind == .reasoning) return 1 + wrapped;
    const attachment_rows = if (entry.kind == .user) measureTimelineAttachmentRows(entry.attachments, body_w) else 0;
    const attachment_pad: u16 = if (attachment_rows > 0) 1 else 0;
    const content_rows = attachment_rows + attachment_pad + wrapped;
    const body_h: u16 = @max(@as(u16, 4), content_rows + 2);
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

fn timelineVisual(p: theme.Palette, entry: state.LogEntry) TimelineVisual {
    if (isErrorTimelineEntry(entry)) {
        return .{
            .label = "ERROR",
            .dot = p.err,
            .label_fg = p.err,
            .body_fg = p.text,
            .card_bg = p.terminal_bg,
            .border = p.terminal_border,
            .boxed = true,
        };
    }

    return switch (entry.kind) {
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
            .body_fg = p.dim,
            .card_bg = p.bg,
            .border = p.border,
            .boxed = false,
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

fn isErrorTimelineEntry(entry: state.LogEntry) bool {
    if (entry.kind != .agent) return false;
    const content = std.mem.trim(u8, entry.content, " \t\r\n");
    return std.mem.eql(u8, entry.meta, "error") or
        std.mem.startsWith(u8, content, "(failed") or
        std.mem.startsWith(u8, content, "(stdout read failed)") or
        std.mem.startsWith(u8, content, "(wait failed)") or
        std.mem.indexOf(u8, content, " exited with code ") != null or
        std.mem.eql(u8, content, "backend terminated abnormally") or
        std.mem.endsWith(u8, content, "terminated abnormally");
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
    const visual = timelineVisual(p, entry);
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

        var used_w: u16 = @intCast(@min(label.len, @as(usize, content_w)));
        if (entry.kind == .tool) {
            const summary = try toolInlineSummary(a, entry);
            const gap_w: u16 = if (used_w < content_w and summary.len > 0) 1 else 0;
            const summary_x = gutter.content_x +| used_w +| gap_w;
            const summary_w = content_w -| used_w -| gap_w;
            if (summary.len > 0 and summary_w > 0) {
                printClipped(tl, label_row, summary_x, summary_w, summary, .{ .fg = visual.body_fg, .bg = p.bg });
            }
        } else if (entry.meta.len > 0) {
            const meta_seg = [_]vaxis.Segment{
                .{ .text = "  · ", .style = .{ .fg = p.border, .bg = p.bg } },
                .{ .text = entry.meta, .style = .{ .fg = if (isErrorTimelineEntry(entry)) p.err else p.dim, .bg = p.bg } },
            };
            widgets.printLeft(tl, label_row, gutter.content_x + @as(u16, @intCast(label.len)), &meta_seg);
            used_w = @intCast(@min(label.len + 4 + entry.meta.len, @as(usize, content_w)));
        }
    }

    if (entry.kind == .tool) return;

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
        const attachment_rows = if (entry.kind == .user) measureTimelineAttachmentRows(entry.attachments, body_w) else 0;
        const attachment_pad: u16 = if (attachment_rows > 0) 1 else 0;
        if (attachment_rows > 0) {
            drawTimelineAttachmentRows(body_win, p, entry.attachments, body_vis.clip_top);
        }

        const lines = try entryDisplayLines(a, entry, body_w);
        const body_offset = attachment_rows + attachment_pad;
        if (body_offset >= body_vis.clip_top) {
            const text_y = body_offset - body_vis.clip_top;
            if (text_y < body_win.height) {
                const text_win = body_win.child(.{
                    .y_off = @intCast(text_y),
                    .height = body_win.height -| text_y,
                });
                drawMarkdownLinesFrom(text_win, p, visual, card_style, lines, 0);
            }
        } else {
            drawMarkdownLinesFrom(body_win, p, visual, card_style, lines, body_vis.clip_top - body_offset);
        }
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
    quote,
    table_header,
    table_rule,
    table,
    code,
    diff_header,
    diff_hunk,
    diff_context,
    diff_removed,
    diff_added,
    rule,
    blank,
};

const MarkdownLine = struct {
    text: []const u8,
    kind: MarkdownKind,
};

fn entryDisplayLines(a: std.mem.Allocator, entry: state.LogEntry, width: u16) ![]MarkdownLine {
    return switch (entry.kind) {
        .user => renderLiteralLines(a, entry.content, width),
        .tool => renderToolLines(a, entry.content, width),
        else => renderMarkdownLines(a, entry.content, width),
    };
}

fn renderToolLines(a: std.mem.Allocator, text: []const u8, width: u16) ![]MarkdownLine {
    const summary = try compactToolSummary(a, text);
    const lines = try a.alloc(MarkdownLine, 1);
    lines[0] = .{ .text = clippedText(summary, width), .kind = .normal };
    return lines;
}

fn compactToolSummary(a: std.mem.Allocator, text: []const u8) ![]const u8 {
    return collapseWhitespace(a, std.mem.trim(u8, text, " \t\r\n"));
}

fn toolInlineSummary(a: std.mem.Allocator, entry: state.LogEntry) ![]const u8 {
    const summary = try compactToolSummary(a, entry.content);
    if (entry.meta.len == 0) return summary;
    if (summary.len == 0) return entry.meta;
    return try std.fmt.allocPrint(a, "{s} - {s}", .{ entry.meta, summary });
}

fn entryLineCount(a: std.mem.Allocator, entry: state.LogEntry, width: u16) !u16 {
    const lines = try entryDisplayLines(a, entry, width);
    return @intCast(@min(lines.len, std.math.maxInt(u16)));
}

const WrapChunk = struct {
    text: []const u8,
    consumed: usize,
};

const TableAlign = enum { left, right, center };

const TableRow = struct {
    cells: []const []const u8,
};

fn renderMarkdownLines(a: std.mem.Allocator, text: []const u8, width: u16) ![]MarkdownLine {
    const safe_w = @max(@as(u16, 1), width);
    if (try renderCodeEditPayloadLines(a, text, safe_w)) |diff_lines| return diff_lines;

    var out: std.ArrayList(MarkdownLine) = .empty;
    var in_code = false;
    const normalized: []const u8 = if (std.mem.indexOfAny(u8, text, "\r") != null)
        try normalizePromptLineEndings(a, text)
    else
        text;

    var source_lines: std.ArrayList([]const u8) = .empty;
    var split = std.mem.splitScalar(u8, normalized, '\n');
    while (split.next()) |raw_line| {
        try source_lines.append(a, std.mem.trimEnd(u8, raw_line, "\r"));
    }

    var idx: usize = 0;
    while (idx < source_lines.items.len) {
        const line = source_lines.items[idx];
        const trimmed = std.mem.trim(u8, line, " \t");

        if (std.mem.startsWith(u8, trimmed, "```")) {
            if (!in_code) {
                try appendBlockGap(a, &out);
            }
            in_code = !in_code;
            if (!in_code) {
                try appendBlankMarkdownLine(a, &out);
            }
            idx += 1;
            continue;
        }

        if (in_code) {
            try appendWrappedMarkdownLine(a, &out, line, .code, safe_w -| 2, 4, true);
            idx += 1;
            continue;
        }

        const table_start = out.items.len;
        if (try appendMarkdownTable(a, &out, source_lines.items, idx, safe_w)) |consumed| {
            out.shrinkRetainingCapacity(table_start);
            try appendBlockGap(a, &out);
            _ = try appendMarkdownTable(a, &out, source_lines.items, idx, safe_w);
            try appendBlankMarkdownLine(a, &out);
            idx += consumed;
            continue;
        }

        if (trimmed.len == 0) {
            try appendBlankMarkdownLine(a, &out);
            idx += 1;
            continue;
        }

        if (isMarkdownRule(trimmed)) {
            try appendBlockGap(a, &out);
            try out.append(a, .{ .text = try repeatText(a, "─", safe_w), .kind = .rule });
            try appendBlankMarkdownLine(a, &out);
            idx += 1;
            continue;
        }

        if (markdownHeading(trimmed)) |heading| {
            try appendBlockGap(a, &out);
            try appendWrappedMarkdownLine(a, &out, heading.text, heading.kind, safe_w, 0, false);
            try appendBlankMarkdownLine(a, &out);
            idx += 1;
            continue;
        }

        if (markdownQuote(trimmed)) |quoted| {
            if (out.items.len > 0 and out.items[out.items.len - 1].kind != .quote) {
                try appendBlockGap(a, &out);
            }
            try appendWrappedMarkdownLine(a, &out, quoted, .quote, safe_w -| 3, 2, false);
            if (idx + 1 >= source_lines.items.len or markdownQuote(std.mem.trim(u8, source_lines.items[idx + 1], " \t")) == null) {
                try appendBlankMarkdownLine(a, &out);
            }
            idx += 1;
            continue;
        }

        if (markdownBullet(trimmed)) |body| {
            if (out.items.len > 0 and out.items[out.items.len - 1].kind != .list) {
                try appendBlockGap(a, &out);
            }
            const rendered = try std.fmt.allocPrint(a, "• {s}", .{body});
            try appendWrappedMarkdownLine(a, &out, rendered, .list, safe_w, 2, false);
            if (idx + 1 >= source_lines.items.len) {
                try appendBlankMarkdownLine(a, &out);
            } else {
                const next_trimmed = std.mem.trim(u8, source_lines.items[idx + 1], " \t");
                if (markdownBullet(next_trimmed) == null and markdownNumbered(next_trimmed) == null) {
                    try appendBlankMarkdownLine(a, &out);
                }
            }
            idx += 1;
            continue;
        }

        if (markdownNumbered(trimmed)) |numbered| {
            if (out.items.len > 0 and out.items[out.items.len - 1].kind != .list) {
                try appendBlockGap(a, &out);
            }
            try appendWrappedMarkdownLine(a, &out, numbered, .list, safe_w, 3, false);
            if (idx + 1 >= source_lines.items.len) {
                try appendBlankMarkdownLine(a, &out);
            } else {
                const next_trimmed = std.mem.trim(u8, source_lines.items[idx + 1], " \t");
                if (markdownBullet(next_trimmed) == null and markdownNumbered(next_trimmed) == null) {
                    try appendBlankMarkdownLine(a, &out);
                }
            }
            idx += 1;
            continue;
        }

        try appendWrappedMarkdownLine(a, &out, line, .normal, safe_w, 0, false);
        idx += 1;
    }

    if (out.items.len == 0) {
        try appendBlankMarkdownLine(a, &out);
    }
    trimTrailingBlankMarkdownLines(&out);
    return out.toOwnedSlice(a);
}

fn appendBlockGap(a: std.mem.Allocator, out: *std.ArrayList(MarkdownLine)) !void {
    if (out.items.len == 0) return;
    if (out.items[out.items.len - 1].kind != .blank) {
        try appendBlankMarkdownLine(a, out);
    }
}

fn renderLiteralLines(a: std.mem.Allocator, text: []const u8, width: u16) ![]MarkdownLine {
    var out: std.ArrayList(MarkdownLine) = .empty;
    const safe_w = @max(@as(u16, 1), width);
    const normalized: []const u8 = if (std.mem.indexOfAny(u8, text, "\r") != null)
        try normalizePromptLineEndings(a, text)
    else
        text;

    var source_lines: std.ArrayList([]const u8) = .empty;
    var split = std.mem.splitScalar(u8, normalized, '\n');
    while (split.next()) |raw_line| {
        try source_lines.append(a, std.mem.trimEnd(u8, raw_line, "\r"));
    }

    var in_code = false;
    for (source_lines.items) |line| {
        const trimmed = std.mem.trim(u8, line, " \t");
        if (std.mem.startsWith(u8, trimmed, "```")) {
            if (!in_code) {
                try appendBlockGap(a, &out);
            }
            in_code = !in_code;
            if (!in_code) {
                try appendBlankMarkdownLine(a, &out);
            }
            continue;
        }

        if (line.len == 0 and !in_code) {
            try appendBlankMarkdownLine(a, &out);
            continue;
        }
        try appendWrappedMarkdownLine(a, &out, line, if (in_code) .code else .normal, if (in_code) safe_w -| 2 else safe_w, if (in_code) 4 else 0, true);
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

const CodeEditPayload = struct {
    path: []const u8,
    edits: []const CodeEdit,
};

const CodeEdit = struct {
    old_text: []const u8,
    new_text: []const u8,
};

fn renderCodeEditPayloadLines(a: std.mem.Allocator, text: []const u8, width: u16) !?[]MarkdownLine {
    const json_text = codeEditPayloadJsonSlice(text) orelse return null;
    const payload = (try parseCodeEditPayload(a, json_text)) orelse return null;
    if (payload.edits.len == 0) return null;

    var out: std.ArrayList(MarkdownLine) = .empty;
    try appendWrappedMarkdownLine(a, &out, try std.fmt.allocPrint(a, "edit {s}", .{payload.path}), .diff_header, width, 2, false);
    for (payload.edits, 0..) |edit, idx| {
        if (idx > 0) try appendBlankMarkdownLine(a, &out);
        try appendWrappedMarkdownLine(a, &out, try std.fmt.allocPrint(a, "@@ edit {d} @@", .{idx + 1}), .diff_hunk, width, 0, false);
        try appendUnifiedDiffLines(a, &out, edit.old_text, edit.new_text, width);
    }
    return try out.toOwnedSlice(a);
}

fn codeEditPayloadJsonSlice(text: []const u8) ?[]const u8 {
    const trimmed = std.mem.trim(u8, text, " \t\r\n");
    if (trimmed.len == 0) return null;
    if (std.mem.startsWith(u8, trimmed, "{")) return trimmed;

    if (!std.mem.startsWith(u8, trimmed, "```")) return null;
    const first_nl = std.mem.indexOfScalar(u8, trimmed, '\n') orelse return null;
    const body_with_fence = std.mem.trim(u8, trimmed[first_nl + 1 ..], " \t\r\n");
    const last_fence = std.mem.lastIndexOf(u8, body_with_fence, "```") orelse return null;
    const body = std.mem.trim(u8, body_with_fence[0..last_fence], " \t\r\n");
    if (!std.mem.startsWith(u8, body, "{")) return null;
    return body;
}

fn parseCodeEditPayload(a: std.mem.Allocator, json_text: []const u8) !?CodeEditPayload {
    const root = std.json.parseFromSliceLeaky(std.json.Value, a, json_text, .{}) catch return null;
    if (root != .object) return null;
    const path_v = root.object.get("path") orelse return null;
    if (path_v != .string) return null;
    const edits_v = root.object.get("edits") orelse return null;
    if (edits_v != .array) return null;

    var edits: std.ArrayList(CodeEdit) = .empty;
    for (edits_v.array.items) |item| {
        if (item != .object) continue;
        const old_v = item.object.get("oldText") orelse continue;
        const new_v = item.object.get("newText") orelse continue;
        if (old_v != .string or new_v != .string) continue;
        try edits.append(a, .{ .old_text = old_v.string, .new_text = new_v.string });
    }
    return .{ .path = path_v.string, .edits = try edits.toOwnedSlice(a) };
}

fn appendUnifiedDiffLines(
    a: std.mem.Allocator,
    out: *std.ArrayList(MarkdownLine),
    old_text: []const u8,
    new_text: []const u8,
    width: u16,
) !void {
    const old_lines = try splitDiffLines(a, old_text);
    const new_lines = try splitDiffLines(a, new_text);
    if (old_lines.len == 0 and new_lines.len == 0) {
        try appendWrappedMarkdownLine(a, out, "  (no textual change)", .diff_context, width, 2, false);
        return;
    }

    const cell_count = (old_lines.len + 1) * (new_lines.len + 1);
    if (cell_count > 2500) {
        for (old_lines) |line| try appendDiffLine(a, out, .diff_removed, "-", line, width);
        for (new_lines) |line| try appendDiffLine(a, out, .diff_added, "+", line, width);
        return;
    }

    const cols = new_lines.len + 1;
    var lcs = try a.alloc(usize, cell_count);
    @memset(lcs, 0);

    var i = old_lines.len;
    while (i > 0) {
        i -= 1;
        var j = new_lines.len;
        while (j > 0) {
            j -= 1;
            const idx = i * cols + j;
            if (std.mem.eql(u8, old_lines[i], new_lines[j])) {
                lcs[idx] = lcs[(i + 1) * cols + (j + 1)] + 1;
            } else {
                lcs[idx] = @max(lcs[(i + 1) * cols + j], lcs[i * cols + (j + 1)]);
            }
        }
    }

    i = 0;
    var j: usize = 0;
    while (i < old_lines.len or j < new_lines.len) {
        if (i < old_lines.len and j < new_lines.len and std.mem.eql(u8, old_lines[i], new_lines[j])) {
            try appendDiffLine(a, out, .diff_context, " ", old_lines[i], width);
            i += 1;
            j += 1;
        } else if (j < new_lines.len and (i == old_lines.len or lcs[i * cols + (j + 1)] > lcs[(i + 1) * cols + j])) {
            try appendDiffLine(a, out, .diff_added, "+", new_lines[j], width);
            j += 1;
        } else if (i < old_lines.len) {
            try appendDiffLine(a, out, .diff_removed, "-", old_lines[i], width);
            i += 1;
        }
    }
}

fn appendDiffLine(
    a: std.mem.Allocator,
    out: *std.ArrayList(MarkdownLine),
    kind: MarkdownKind,
    marker: []const u8,
    line: []const u8,
    width: u16,
) !void {
    const rendered = try std.fmt.allocPrint(a, "{s} {s}", .{ marker, line });
    try appendWrappedMarkdownLine(a, out, rendered, kind, width, 2, true);
}

fn splitDiffLines(a: std.mem.Allocator, text: []const u8) ![]const []const u8 {
    if (text.len == 0) return &.{};
    var lines: std.ArrayList([]const u8) = .empty;

    if (std.mem.indexOfScalar(u8, text, '\n') == null and std.mem.indexOf(u8, text, "\\n") != null) {
        var split = std.mem.splitSequence(u8, text, "\\n");
        while (split.next()) |raw_line| {
            try lines.append(a, std.mem.trimEnd(u8, raw_line, "\r"));
        }
        if (std.mem.endsWith(u8, text, "\\n") and lines.items.len > 0 and lines.items[lines.items.len - 1].len == 0) {
            _ = lines.pop();
        }
        return try lines.toOwnedSlice(a);
    }

    var split = std.mem.splitScalar(u8, text, '\n');
    while (split.next()) |raw_line| {
        try lines.append(a, std.mem.trimEnd(u8, raw_line, "\r"));
    }
    if ((std.mem.endsWith(u8, text, "\n") or std.mem.endsWith(u8, text, "\r")) and lines.items.len > 0 and lines.items[lines.items.len - 1].len == 0) {
        _ = lines.pop();
    }
    return try lines.toOwnedSlice(a);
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
        if (!preserve_space) rest = std.mem.trimStart(u8, rest, " \t");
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
        return .{ .text = std.mem.trimEnd(u8, clipped, " \t"), .consumed = clipped.len };
    }
    return .{ .text = std.mem.trimEnd(u8, clipped[0..split], " \t"), .consumed = split + 1 };
}

const MarkdownHeading = struct {
    kind: MarkdownKind,
    text: []const u8,
};

fn markdownHeading(trimmed: []const u8) ?MarkdownHeading {
    if (std.mem.startsWith(u8, trimmed, "### ")) return .{ .kind = .heading3, .text = std.mem.trimStart(u8, trimmed[4..], " \t") };
    if (std.mem.startsWith(u8, trimmed, "## ")) return .{ .kind = .heading2, .text = std.mem.trimStart(u8, trimmed[3..], " \t") };
    if (std.mem.startsWith(u8, trimmed, "# ")) return .{ .kind = .heading1, .text = std.mem.trimStart(u8, trimmed[2..], " \t") };
    return null;
}

fn markdownBullet(trimmed: []const u8) ?[]const u8 {
    if (trimmed.len < 3 or trimmed[1] != ' ') return null;
    return switch (trimmed[0]) {
        '-', '*', '+' => std.mem.trimStart(u8, trimmed[2..], " \t"),
        else => null,
    };
}

fn markdownNumbered(trimmed: []const u8) ?[]const u8 {
    var i: usize = 0;
    while (i < trimmed.len and std.ascii.isDigit(trimmed[i])) : (i += 1) {}
    if (i == 0 or i + 1 >= trimmed.len or trimmed[i] != '.' or trimmed[i + 1] != ' ') return null;
    return trimmed;
}

fn markdownQuote(trimmed: []const u8) ?[]const u8 {
    if (!std.mem.startsWith(u8, trimmed, ">")) return null;
    return std.mem.trimStart(u8, trimmed[1..], " \t");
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
        if (i + 1 < text.len and text[i] == '_' and text[i + 1] == '_') {
            i += 2;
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
        if (line.kind == .code or line.kind == .quote or isDiffMarkdownKind(line.kind)) fillMarkdownRow(win, local_row, style.bg);
        if (line.kind == .table or line.kind == .table_header) {
            drawTableMarkdownLine(win, local_row, line.text, style, .{ .fg = p.border, .bg = visual.card_bg }, p, visual);
        } else {
            drawStyledMarkdownLine(win, local_row, line.text, line.kind, style, p, visual);
        }
    }
}

fn drawTableMarkdownLine(
    win: vaxis.Window,
    row: u16,
    text: []const u8,
    text_style: vaxis.Cell.Style,
    border_style: vaxis.Cell.Style,
    p: theme.Palette,
    visual: TimelineVisual,
) void {
    var col: u16 = 0;
    var start: usize = 0;
    var i: usize = 0;
    while (i < text.len) {
        if (!std.mem.startsWith(u8, text[i..], "│")) {
            i += 1;
            continue;
        }
        if (start < i) {
            col +|= drawStyledMarkdownInline(win, row, col, text[start..i], text_style, p, visual, .table);
        }
        const sep = [_]vaxis.Segment{.{ .text = "│", .style = border_style }};
        widgets.printLeft(win, row, col, &sep);
        col +|= 1;
        i += "│".len;
        start = i;
    }
    if (start < text.len) {
        _ = drawStyledMarkdownInline(win, row, col, text[start..], text_style, p, visual, .table);
    }
}

fn drawStyledMarkdownLine(
    win: vaxis.Window,
    row: u16,
    text: []const u8,
    kind: MarkdownKind,
    style: vaxis.Cell.Style,
    p: theme.Palette,
    visual: TimelineVisual,
) void {
    var start_col: u16 = 0;
    switch (kind) {
        .code => {
            const accent = [_]vaxis.Segment{.{ .text = "▍", .style = .{ .fg = visual.dot, .bg = p.code_bg } }};
            widgets.printLeft(win, row, 0, &accent);
            start_col = 2;
        },
        .diff_header, .diff_hunk, .diff_context, .diff_removed, .diff_added => {
            const accent_fg = diffAccentColor(p, kind);
            const accent = [_]vaxis.Segment{.{ .text = "▏", .style = .{ .fg = accent_fg, .bg = p.code_bg } }};
            widgets.printLeft(win, row, 0, &accent);
            start_col = 2;
        },
        .quote => {
            const accent = [_]vaxis.Segment{
                .{ .text = "▎", .style = .{ .fg = p.quote_border, .bg = p.quote_bg } },
                .{ .text = " ", .style = .{ .bg = p.quote_bg } },
            };
            widgets.printLeft(win, row, 0, &accent);
            start_col = 2;
        },
        else => {},
    }
    _ = drawStyledMarkdownInline(win, row, start_col, text, style, p, visual, kind);
}

fn drawStyledMarkdownInline(
    win: vaxis.Window,
    row: u16,
    start_col: u16,
    text: []const u8,
    base_style: vaxis.Cell.Style,
    p: theme.Palette,
    visual: TimelineVisual,
    kind: MarkdownKind,
) u16 {
    var col = start_col;
    var i: usize = 0;
    while (i < text.len and col < win.width) {
        if (text[i] == '`') {
            if (std.mem.indexOfScalarPos(u8, text, i + 1, '`')) |end| {
                const span = text[i + 1 .. end];
                const code_style: vaxis.Cell.Style = .{
                    .fg = p.text,
                    .bg = p.inline_code_bg,
                    .bold = true,
                };
                const segs = [_]vaxis.Segment{
                    .{ .text = " ", .style = code_style },
                    .{ .text = span, .style = code_style },
                    .{ .text = " ", .style = code_style },
                };
                widgets.printLeft(win, row, col, &segs);
                col +|= cellWidth(span) + 2;
                i = end + 1;
                continue;
            }
        }
        if (i + 1 < text.len and text[i] == '*' and text[i + 1] == '*') {
            if (std.mem.indexOfPos(u8, text, i + 2, "**")) |end| {
                const span = text[i + 2 .. end];
                const seg = [_]vaxis.Segment{.{ .text = span, .style = withBold(base_style) }};
                widgets.printLeft(win, row, col, &seg);
                col +|= cellWidth(span);
                i = end + 2;
                continue;
            }
        }
        if (i + 1 < text.len and text[i] == '_' and text[i + 1] == '_') {
            if (std.mem.indexOfPos(u8, text, i + 2, "__")) |end| {
                const span = text[i + 2 .. end];
                const seg = [_]vaxis.Segment{.{ .text = span, .style = withBold(base_style) }};
                widgets.printLeft(win, row, col, &seg);
                col +|= cellWidth(span);
                i = end + 2;
                continue;
            }
        }
        if (text[i] == '*') {
            if (std.mem.indexOfScalarPos(u8, text, i + 1, '*')) |end| {
                const span = text[i + 1 .. end];
                const seg = [_]vaxis.Segment{.{ .text = span, .style = withItalic(base_style, visual.italic or kind == .quote) }};
                widgets.printLeft(win, row, col, &seg);
                col +|= cellWidth(span);
                i = end + 1;
                continue;
            }
        }
        const next_marker = nextInlineMarker(text, i) orelse text.len;
        if (next_marker == i) {
            const literal = [_]vaxis.Segment{.{ .text = text[i .. i + 1], .style = base_style }};
            widgets.printLeft(win, row, col, &literal);
            col +|= 1;
            i += 1;
            continue;
        }
        const span = text[i..next_marker];
        const seg = [_]vaxis.Segment{.{ .text = span, .style = base_style }};
        widgets.printLeft(win, row, col, &seg);
        col +|= cellWidth(span);
        i = next_marker;
    }
    return col - start_col;
}

fn nextInlineMarker(text: []const u8, start: usize) ?usize {
    var best: ?usize = null;
    for ([_]u8{ '`', '*', '_' }) |needle| {
        if (std.mem.indexOfScalarPos(u8, text, start, needle)) |idx| {
            if (best == null or idx < best.?) best = idx;
        }
    }
    return best;
}

fn withBold(style: vaxis.Cell.Style) vaxis.Cell.Style {
    var out = style;
    out.bold = true;
    return out;
}

fn withItalic(style: vaxis.Cell.Style, italic: bool) vaxis.Cell.Style {
    var out = style;
    out.italic = italic;
    return out;
}

fn markdownStyle(p: theme.Palette, visual: TimelineVisual, base: vaxis.Cell.Style, kind: MarkdownKind) vaxis.Cell.Style {
    return switch (kind) {
        .heading1 => .{
            .fg = p.text,
            .bg = visual.card_bg,
            .bold = true,
        },
        .heading2 => .{
            .fg = p.text,
            .bg = visual.card_bg,
            .bold = true,
        },
        .heading3 => .{
            .fg = visual.label_fg,
            .bg = visual.card_bg,
            .bold = true,
        },
        .quote => .{
            .fg = p.muted,
            .bg = p.quote_bg,
            .italic = true,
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
            .bg = p.code_bg,
        },
        .diff_header => .{
            .fg = p.text,
            .bg = p.code_bg,
            .bold = true,
        },
        .diff_hunk => .{
            .fg = p.accent_purple,
            .bg = p.code_bg,
            .bold = true,
        },
        .diff_context => .{
            .fg = p.muted,
            .bg = p.code_bg,
        },
        .diff_removed => .{
            .fg = p.err,
            .bg = p.code_bg,
        },
        .diff_added => .{
            .fg = p.diff_add,
            .bg = p.code_bg,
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

fn isDiffMarkdownKind(kind: MarkdownKind) bool {
    return switch (kind) {
        .diff_header, .diff_hunk, .diff_context, .diff_removed, .diff_added => true,
        else => false,
    };
}

fn diffAccentColor(p: theme.Palette, kind: MarkdownKind) theme.Color {
    return switch (kind) {
        .diff_added => p.diff_add,
        .diff_removed => p.err,
        .diff_hunk => p.accent_purple,
        else => p.border,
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

const InspectorData = struct {
    current_task: TaskRecap,
    steps: []const TaskStep,
    touched_files: []const TouchedFile,
    git_error_message: ?[]const u8,
};

const TaskRecap = struct {
    title: []const u8,
    detail: []const u8,
    status: TaskStatus,
};

const TaskStatus = enum { idle, working, complete, canceled, failed };
const StepStatus = enum { pending, running, done };
const StepSource = enum { structured_agent_event, markdown_checklist, markdown_numbered_plan, inferred_activity };

const TaskStep = struct {
    text: []const u8,
    status: StepStatus,
    source: StepSource,
};

const GitFileStatus = enum { updated, created, deleted };

const TouchedFile = struct {
    path: []const u8,
    status: GitFileStatus,
    additions: ?u32,
    deletions: ?u32,
    is_binary: bool,
};

const GitCache = struct {
    project_id: []u8,
    root: []u8,
    items: []TouchedFile,
    checked_at_ms: i64,
    error_message: ?[]u8,

    fn deinit(self: *GitCache, a: std.mem.Allocator) void {
        a.free(self.project_id);
        a.free(self.root);
        for (self.items) |item| a.free(item.path);
        a.free(self.items);
        if (self.error_message) |msg| a.free(msg);
        self.* = undefined;
    }
};

fn computeInspectorData(a: std.mem.Allocator, s: *State, session: state.Session, busy: bool) !InspectorData {
    try refreshInspectorGitCacheIfNeeded(s, session);
    const cache = s.inspector_git_cache;
    return .{
        .current_task = try computeTaskRecap(a, session, busy),
        .steps = try computeSteps(a, session, busy),
        .touched_files = if (cache) |c| c.items else &.{},
        .git_error_message = if (cache) |c| c.error_message else "Git status unavailable",
    };
}

fn drawInspector(insp: vaxis.Window, p: theme.Palette, data: InspectorData) void {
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
    printClipped(insp, y, 3, insp.width -| 6, data.current_task.title, .{ .fg = p.text, .bg = p.surface, .bold = true });
    y += 1;
    if (data.current_task.detail.len > 0 and y < insp.height) {
        printClipped(insp, y, 3, insp.width -| 6, data.current_task.detail, .{ .fg = p.dim, .bg = p.surface });
        y += 1;
    }
    if (y < insp.height) {
        printClipped(insp, y, 3, insp.width -| 6, @tagName(data.current_task.status), .{ .fg = statusColor(p, data.current_task.status), .bg = p.surface });
        y += 2;
    }

    const steps_ol = [_]vaxis.Segment{
        .{ .text = "STEPS", .style = .{ .fg = p.label, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(insp, y, 3, &steps_ol);
    y += 1;
    if (data.steps.len == 0) {
        if (y < insp.height) {
            printClipped(insp, y, 3, insp.width -| 6, "No explicit plan yet", .{ .fg = p.dim, .bg = p.surface, .italic = true });
            y += 1;
        }
    } else {
        for (data.steps[0..@min(data.steps.len, 6)]) |st| {
            if (y >= insp.height -| 2) break;
            const mark = stepMark(st.status);
            const mark_fg = stepColor(p, st.status);
            const text_fg = if (st.status == .pending) p.dim else p.text;
            const row = [_]vaxis.Segment{
                .{ .text = mark, .style = .{ .fg = mark_fg, .bg = p.surface, .bold = st.status == .running } },
                .{ .text = "  ", .style = .{ .bg = p.surface } },
            };
            widgets.printLeft(insp, y, 3, &row);
            printClipped(insp, y, 6, insp.width -| 9, st.text, .{ .fg = text_fg, .bg = p.surface });
            y += 1;
        }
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

    if (data.git_error_message) |msg| {
        if (y < insp.height) printClipped(insp, y, 3, insp.width -| 6, msg, .{ .fg = p.dim, .bg = p.surface, .italic = true });
        return;
    }
    if (data.touched_files.len == 0) {
        if (y < insp.height) printClipped(insp, y, 3, insp.width -| 6, "No working tree changes", .{ .fg = p.dim, .bg = p.surface, .italic = true });
        return;
    }

    for (data.touched_files[0..@min(data.touched_files.len, 8)]) |file| {
        if (y >= insp.height -| 1) break;
        const row = [_]vaxis.Segment{
            .{ .text = gitStatusMark(file.status), .style = .{ .fg = gitStatusColor(p, file.status), .bg = p.surface, .bold = true } },
            .{ .text = " ", .style = .{ .bg = p.surface } },
        };
        widgets.printLeft(insp, y, 3, &row);
        printClipped(insp, y, 5, insp.width -| 8, file.path, .{ .fg = p.text, .bg = p.surface, .bold = true });
        y += 1;
    }
}

fn statusColor(p: theme.Palette, status: TaskStatus) theme.Color {
    return switch (status) {
        .idle => p.dim,
        .working => p.live,
        .complete => p.diff_add,
        .canceled => p.muted,
        .failed => p.err,
    };
}

fn stepMark(status: StepStatus) []const u8 {
    return switch (status) {
        .done => "✓",
        .running => "●",
        .pending => "○",
    };
}

fn stepColor(p: theme.Palette, status: StepStatus) theme.Color {
    return switch (status) {
        .done => p.diff_add,
        .running => p.live,
        .pending => p.muted,
    };
}

fn gitStatusMark(status: GitFileStatus) []const u8 {
    return switch (status) {
        .updated => "U",
        .created => "A",
        .deleted => "D",
    };
}

fn gitStatusColor(p: theme.Palette, status: GitFileStatus) theme.Color {
    return switch (status) {
        .updated => p.warn,
        .created => p.diff_add,
        .deleted => p.err,
    };
}

fn gitDeltaColor(p: theme.Palette, file: TouchedFile) theme.Color {
    if (file.status == .deleted) return p.err;
    if (file.status == .created) return p.diff_add;
    if ((file.deletions orelse 0) > 0) return p.warn;
    return p.diff_add;
}

fn touchedDeltaText(buf: []u8, file: TouchedFile) []const u8 {
    if (file.status == .created) return "new";
    if (file.status == .deleted) return "deleted";
    if (file.is_binary) return "binary";
    if (file.additions == null and file.deletions == null) return @tagName(file.status);
    return std.fmt.bufPrint(buf, "+{d} -{d}", .{ file.additions orelse 0, file.deletions orelse 0 }) catch "";
}

fn countDoneSteps(steps: []const TaskStep) usize {
    var done: usize = 0;
    for (steps) |step| {
        if (step.status == .done) done += 1;
    }
    return done;
}

fn computeTaskRecap(a: std.mem.Allocator, session: state.Session, busy: bool) !TaskRecap {
    const latest_user = latestLogIndex(session.log, .user);
    if (latest_user == null) {
        return .{
            .title = try a.dupe(u8, "No task yet"),
            .detail = try a.dupe(u8, "Start by sending a prompt"),
            .status = .idle,
        };
    }

    var title = try taskTitleFromUserPrompt(a, session.log[latest_user.?].content);
    if (title.len == 0) title = try normalizedFirstLine(a, session.title);
    const status = taskStatus(session, busy);
    const detail = try latestActivityDetail(a, session.log, latest_user.?, busy, status);
    return .{ .title = title, .detail = detail, .status = status };
}

fn taskStatus(session: state.Session, busy: bool) TaskStatus {
    if (busy) return .working;
    var i = session.log.len;
    while (i > 0) {
        i -= 1;
        const entry = session.log[i];
        if (entry.kind == .complete) {
            if (std.mem.eql(u8, entry.meta, "canceled")) return .canceled;
            if (std.mem.indexOf(u8, entry.meta, "fail") != null or std.mem.indexOf(u8, entry.meta, "error") != null) return .failed;
            return .complete;
        }
        if (entry.kind == .user) break;
    }
    return switch (session.status) {
        .failed => .failed,
        .completed => .complete,
        else => .idle,
    };
}

fn latestActivityDetail(a: std.mem.Allocator, log: []const state.LogEntry, latest_user_idx: usize, busy: bool, status: TaskStatus) ![]const u8 {
    if (busy) {
        var i = log.len;
        while (i > latest_user_idx + 1) {
            i -= 1;
            const entry = log[i];
            if ((entry.kind == .tool or entry.kind == .reasoning) and std.mem.trim(u8, entry.content, " \t\r\n").len > 0) {
                return normalizedFirstLine(a, entry.content);
            }
        }
        return try a.dupe(u8, "");
    }
    return try a.dupe(u8, @tagName(status));
}

fn latestLogIndex(log: []const state.LogEntry, kind: state.LogKind) ?usize {
    var i = log.len;
    while (i > 0) {
        i -= 1;
        if (log[i].kind == kind) return i;
    }
    return null;
}

fn taskTitleFromUserPrompt(a: std.mem.Allocator, prompt: []const u8) ![]const u8 {
    return normalizedFirstLine(a, stripPlanPrefix(prompt));
}

fn stripPlanPrefix(prompt: []const u8) []const u8 {
    const trimmed = std.mem.trim(u8, prompt, " \t\r\n");
    if (!std.mem.startsWith(u8, trimmed, "/plan")) return trimmed;
    if (trimmed.len == 5) return "";
    const next = trimmed[5];
    if (next == ' ' or next == '\t' or next == '\r' or next == '\n') return std.mem.trim(u8, trimmed[6..], " \t\r\n");
    return trimmed;
}

fn normalizedFirstLine(a: std.mem.Allocator, text: []const u8) ![]const u8 {
    var it = std.mem.splitScalar(u8, text, '\n');
    while (it.next()) |line| {
        const trimmed = std.mem.trim(u8, line, " \t\r");
        if (trimmed.len > 0) return collapseWhitespace(a, trimmed);
    }
    return try a.dupe(u8, "");
}

fn collapseWhitespace(a: std.mem.Allocator, text: []const u8) ![]const u8 {
    var out: std.ArrayList(u8) = .empty;
    var in_ws = false;
    for (text) |c| {
        if (c == ' ' or c == '\t' or c == '\r' or c == '\n') {
            in_ws = true;
            continue;
        }
        if (in_ws and out.items.len > 0) try out.append(a, ' ');
        try out.append(a, c);
        in_ws = false;
    }
    return out.toOwnedSlice(a);
}

fn computeSteps(a: std.mem.Allocator, session: state.Session, busy: bool) ![]const TaskStep {
    const start_idx = if (latestLogIndex(session.log, .user)) |idx| idx + 1 else 0;
    if (try structuredSteps(a, session.log[start_idx..])) |steps| return limitSteps(steps);
    const agent_text = try collectAgentText(a, session.log[start_idx..]);
    if (try parseChecklistSteps(a, agent_text, busy)) |steps| return limitSteps(steps);
    if (try parseNumberedPlanSteps(a, agent_text, busy)) |steps| return limitSteps(steps);
    if (try activitySteps(a, session.log[start_idx..], busy)) |steps| return limitSteps(steps);
    return &.{};
}

fn limitSteps(steps: []const TaskStep) []const TaskStep {
    return steps[0..@min(steps.len, 6)];
}

fn structuredSteps(a: std.mem.Allocator, log: []const state.LogEntry) !?[]const TaskStep {
    var out: std.ArrayList(TaskStep) = .empty;
    for (log) |entry| {
        if (!std.mem.startsWith(u8, entry.meta, "step:")) continue;
        const status_s = entry.meta[5..];
        const status: StepStatus = if (std.mem.eql(u8, status_s, "done")) .done else if (std.mem.eql(u8, status_s, "running")) .running else .pending;
        const text = try normalizedFirstLine(a, entry.content);
        if (text.len == 0) continue;
        try out.append(a, .{ .text = text, .status = status, .source = .structured_agent_event });
    }
    if (out.items.len == 0) return null;
    const owned = try out.toOwnedSlice(a);
    return owned;
}

fn collectAgentText(a: std.mem.Allocator, log: []const state.LogEntry) ![]const u8 {
    var out: std.ArrayList(u8) = .empty;
    var needs_sep = false;
    for (log) |entry| {
        if (entry.kind != .agent) continue;
        if (entry.content.len == 0) continue;
        if (needs_sep and !isInlineAgentChunk(entry.meta)) try out.append(a, '\n');
        try out.appendSlice(a, entry.content);
        needs_sep = true;
    }
    return out.toOwnedSlice(a);
}

fn parseChecklistSteps(a: std.mem.Allocator, markdown: []const u8, busy: bool) !?[]const TaskStep {
    var out: std.ArrayList(TaskStep) = .empty;
    var it = std.mem.splitScalar(u8, markdown, '\n');
    while (it.next()) |line| {
        if (parseChecklistLine(line)) |parsed| {
            const text = try collapseWhitespace(a, parsed.text);
            if (text.len == 0) continue;
            try out.append(a, .{ .text = text, .status = parsed.status, .source = .markdown_checklist });
        }
    }
    if (out.items.len == 0) return null;
    if (busy) markFirstPendingRunning(out.items);
    const owned = try out.toOwnedSlice(a);
    return owned;
}

const ParsedChecklist = struct { status: StepStatus, text: []const u8 };

fn parseChecklistLine(line: []const u8) ?ParsedChecklist {
    var s = std.mem.trimStart(u8, line, " \t");
    if (s.len >= 2 and (s[0] == '-' or s[0] == '*' or s[0] == '+') and s[1] == ' ') {
        s = std.mem.trimStart(u8, s[2..], " \t");
    } else if (stripNumberPrefix(s)) |rest| {
        s = rest;
    } else return null;

    if (s.len < 3 or s[0] != '[' or s[2] != ']') return null;
    const status: StepStatus = switch (s[1]) {
        'x', 'X' => .done,
        ' ' => .pending,
        else => return null,
    };
    return .{ .status = status, .text = std.mem.trim(u8, s[3..], " \t") };
}

fn parseNumberedPlanSteps(a: std.mem.Allocator, markdown: []const u8, busy: bool) !?[]const TaskStep {
    var out: std.ArrayList(TaskStep) = .empty;
    var in_section = false;
    var saw_item = false;
    var in_fence = false;
    var it = std.mem.splitScalar(u8, markdown, '\n');
    while (it.next()) |line| {
        const trimmed = std.mem.trim(u8, line, " \t\r");
        if (std.mem.startsWith(u8, trimmed, "```")) {
            in_fence = !in_fence;
            continue;
        }
        if (in_fence) continue;
        if (isPlanHeading(trimmed)) {
            in_section = true;
            continue;
        }
        if (trimmed.len == 0) {
            if (saw_item) break;
            continue;
        }
        if (std.mem.startsWith(u8, trimmed, "#") and in_section) break;
        if (!in_section) continue;
        if (parsePlanListLine(trimmed)) |text_raw| {
            const text = try collapseWhitespace(a, text_raw);
            if (text.len == 0) continue;
            try out.append(a, .{ .text = text, .status = .pending, .source = .markdown_numbered_plan });
            saw_item = true;
        } else if (saw_item) break;
    }
    if (out.items.len == 0) return null;
    if (busy) markFirstPendingRunning(out.items);
    const owned = try out.toOwnedSlice(a);
    return owned;
}

fn isPlanHeading(trimmed: []const u8) bool {
    var s = trimmed;
    while (s.len > 0 and s[0] == '#') s = s[1..];
    s = std.mem.trim(u8, s, " \t:.-");
    return containsIgnoreCase(s, "plan") or containsIgnoreCase(s, "steps") or containsIgnoreCase(s, "implementation") or containsIgnoreCase(s, "approach");
}

fn parsePlanListLine(line: []const u8) ?[]const u8 {
    if (line.len >= 2 and (line[0] == '-' or line[0] == '*' or line[0] == '+') and line[1] == ' ') {
        const rest = std.mem.trim(u8, line[2..], " \t");
        if (std.mem.startsWith(u8, rest, "[")) return null;
        return rest;
    }
    return stripNumberPrefix(line);
}

fn stripNumberPrefix(line: []const u8) ?[]const u8 {
    var i: usize = 0;
    while (i < line.len and std.ascii.isDigit(line[i])) i += 1;
    if (i == 0 or i >= line.len) return null;
    if (line[i] != '.' and line[i] != ')') return null;
    i += 1;
    if (i >= line.len or (line[i] != ' ' and line[i] != '\t')) return null;
    return std.mem.trimStart(u8, line[i + 1 ..], " \t");
}

fn markFirstPendingRunning(steps: []TaskStep) void {
    for (steps) |*step| {
        if (step.status == .pending) {
            step.status = .running;
            return;
        }
    }
}

fn activitySteps(a: std.mem.Allocator, log: []const state.LogEntry, busy: bool) !?[]const TaskStep {
    var out: std.ArrayList(TaskStep) = .empty;
    for (log) |entry| {
        if (entry.kind != .tool) continue;
        const text = try normalizedFirstLine(a, entry.content);
        if (text.len == 0) continue;
        try out.append(a, .{ .text = text, .status = .done, .source = .inferred_activity });
    }
    if (out.items.len == 0) return null;
    if (busy and out.items.len > 0) out.items[out.items.len - 1].status = .running;
    const owned = try out.toOwnedSlice(a);
    return owned;
}

fn containsIgnoreCase(haystack: []const u8, needle: []const u8) bool {
    if (needle.len == 0) return true;
    if (needle.len > haystack.len) return false;
    var i: usize = 0;
    while (i + needle.len <= haystack.len) : (i += 1) {
        var ok = true;
        for (needle, 0..) |c, j| {
            if (std.ascii.toLower(haystack[i + j]) != std.ascii.toLower(c)) {
                ok = false;
                break;
            }
        }
        if (ok) return true;
    }
    return false;
}

const git_cache_refresh_ms: i64 = 1500;

fn refreshInspectorGitCacheIfNeeded(s: *State, session: state.Session) !void {
    const now = milliTimestamp();
    if (s.inspector_git_cache) |cache| {
        if (std.mem.eql(u8, cache.project_id, session.project_id) and now - cache.checked_at_ms < git_cache_refresh_ms) return;
    }
    if (s.inspector_git_cache) |*cache| cache.deinit(s.allocator);
    s.inspector_git_cache = loadGitCache(s.allocator, session, now) catch |err| try errorGitCache(s.allocator, session.project_id, now, err);
}

fn errorGitCache(a: std.mem.Allocator, project_id_raw: []const u8, now: i64, err: anyerror) !GitCache {
    return .{
        .project_id = try a.dupe(u8, project_id_raw),
        .root = try a.dupe(u8, ""),
        .items = &.{},
        .checked_at_ms = now,
        .error_message = try std.fmt.allocPrint(a, "git status failed: {s}", .{@errorName(err)}),
    };
}

fn loadGitCache(a: std.mem.Allocator, session: state.Session, now: i64) !GitCache {
    const project_id = try a.dupe(u8, session.project_id);
    errdefer a.free(project_id);
    const root = resolveGitRoot(a, session) catch |err| switch (err) {
        error.NotGitRepository => return .{
            .project_id = project_id,
            .root = try a.dupe(u8, ""),
            .items = &.{},
            .checked_at_ms = now,
            .error_message = try a.dupe(u8, "Not a git repository"),
        },
        error.FileNotFound => return .{
            .project_id = project_id,
            .root = try a.dupe(u8, ""),
            .items = &.{},
            .checked_at_ms = now,
            .error_message = try a.dupe(u8, "git not found"),
        },
        else => return err,
    };
    errdefer a.free(root);
    const items = loadTouchedFiles(a, root) catch |err| return .{
        .project_id = project_id,
        .root = root,
        .items = &.{},
        .checked_at_ms = now,
        .error_message = try std.fmt.allocPrint(a, "git status failed: {s}", .{@errorName(err)}),
    };
    return .{ .project_id = project_id, .root = root, .items = items, .checked_at_ms = now, .error_message = null };
}

fn resolveGitRoot(a: std.mem.Allocator, session: state.Session) ![]u8 {
    var threaded = std.Io.Threaded.init(a, .{});
    defer threaded.deinit();
    const io = threaded.io();

    const dir = try project_paths.resolveProjectWorkingDir(a, io, session.project_id);
    defer a.free(dir);
    const argv = [_][]const u8{ "git", "-C", dir, "rev-parse", "--show-toplevel" };
    const result = try std.process.run(a, io, .{
        .argv = &argv,
        .stdout_limit = .limited(16 * 1024),
        .stderr_limit = .limited(16 * 1024),
    });
    defer a.free(result.stderr);
    defer a.free(result.stdout);
    const ok = switch (result.term) {
        .exited => |code| code == 0,
        else => false,
    };
    if (!ok) return error.NotGitRepository;
    const trimmed = std.mem.trim(u8, result.stdout, " \t\r\n");
    if (trimmed.len == 0) return error.NotGitRepository;
    return try a.dupe(u8, trimmed);
}

const StatusEntry = struct { path: []const u8, status: GitFileStatus };
const NumStat = struct { path: []const u8, additions: ?u32, deletions: ?u32, is_binary: bool };

fn loadTouchedFiles(a: std.mem.Allocator, root: []const u8) ![]TouchedFile {
    const status_out = try runGit(a, root, &.{ "status", "--porcelain=v1", "-z" });
    defer a.free(status_out);
    const diff_out = try runGit(a, root, &.{ "diff", "--numstat", "--" });
    defer a.free(diff_out);
    const cached_out = try runGit(a, root, &.{ "diff", "--cached", "--numstat", "--" });
    defer a.free(cached_out);

    const statuses = try parsePorcelainStatus(a, status_out);
    defer freeStatusEntries(a, statuses);
    const stats = try parseCombinedNumstat(a, diff_out, cached_out);
    defer freeNumStats(a, stats);

    var out: std.ArrayList(TouchedFile) = .empty;
    for (statuses) |st| {
        const ns = findNumStat(stats, st.path);
        try out.append(a, .{
            .path = try a.dupe(u8, st.path),
            .status = st.status,
            .additions = if (ns) |n| n.additions else null,
            .deletions = if (ns) |n| n.deletions else null,
            .is_binary = if (ns) |n| n.is_binary else false,
        });
    }
    std.mem.sort(TouchedFile, out.items, {}, touchedLessThan);
    return out.toOwnedSlice(a);
}

fn runGit(a: std.mem.Allocator, root: []const u8, args: []const []const u8) ![]u8 {
    var argv: std.ArrayList([]const u8) = .empty;
    defer argv.deinit(a);
    try argv.append(a, "git");
    try argv.append(a, "-C");
    try argv.append(a, root);
    for (args) |arg| try argv.append(a, arg);
    var threaded = std.Io.Threaded.init(a, .{});
    defer threaded.deinit();
    const result = try std.process.run(a, threaded.io(), .{
        .argv = argv.items,
        .stdout_limit = .limited(1024 * 1024),
        .stderr_limit = .limited(1024 * 1024),
    });
    defer a.free(result.stderr);
    const ok = switch (result.term) {
        .exited => |code| code == 0,
        else => false,
    };
    if (!ok) {
        a.free(result.stdout);
        return error.GitFailed;
    }
    return result.stdout;
}

fn parsePorcelainStatus(a: std.mem.Allocator, output: []const u8) ![]StatusEntry {
    var out: std.ArrayList(StatusEntry) = .empty;
    var i: usize = 0;
    while (i < output.len) {
        const end = std.mem.indexOfScalarPos(u8, output, i, 0) orelse output.len;
        const rec = output[i..end];
        i = end + 1;
        if (rec.len < 4) continue;
        const x = rec[0];
        const y = rec[1];
        const path = rec[3..];
        if ((x == 'R' or x == 'C') and i < output.len) {
            const old_end = std.mem.indexOfScalarPos(u8, output, i, 0) orelse output.len;
            i = old_end + 1;
        }
        try out.append(a, .{ .path = try a.dupe(u8, path), .status = gitStatusFromXY(x, y) });
    }
    return out.toOwnedSlice(a);
}

fn gitStatusFromXY(x: u8, y: u8) GitFileStatus {
    if (x == '?' and y == '?') return .created;
    if (x == 'D' or y == 'D') return .deleted;
    if (x == 'A' or y == 'A' or x == 'C' or y == 'C') return .created;
    return .updated;
}

fn freeStatusEntries(a: std.mem.Allocator, entries: []StatusEntry) void {
    for (entries) |entry| a.free(entry.path);
    a.free(entries);
}

fn parseCombinedNumstat(a: std.mem.Allocator, unstaged: []const u8, cached: []const u8) ![]NumStat {
    var out: std.ArrayList(NumStat) = .empty;
    try appendNumstat(a, &out, unstaged);
    try appendNumstat(a, &out, cached);
    return out.toOwnedSlice(a);
}

fn appendNumstat(a: std.mem.Allocator, out: *std.ArrayList(NumStat), output: []const u8) !void {
    var it = std.mem.splitScalar(u8, output, '\n');
    while (it.next()) |line_raw| {
        const line = std.mem.trim(u8, line_raw, "\r");
        if (line.len == 0) continue;
        var fields = std.mem.splitScalar(u8, line, '\t');
        const add_s = fields.next() orelse continue;
        const del_s = fields.next() orelse continue;
        const path = fields.rest();
        if (path.len == 0) continue;
        const binary = std.mem.eql(u8, add_s, "-") or std.mem.eql(u8, del_s, "-");
        const adds: ?u32 = if (binary) null else std.fmt.parseUnsigned(u32, add_s, 10) catch null;
        const dels: ?u32 = if (binary) null else std.fmt.parseUnsigned(u32, del_s, 10) catch null;
        if (findNumStatIndex(out.items, path)) |idx| {
            var item = &out.items[idx];
            item.is_binary = item.is_binary or binary;
            if (!item.is_binary) {
                item.additions = (item.additions orelse 0) + (adds orelse 0);
                item.deletions = (item.deletions orelse 0) + (dels orelse 0);
            } else {
                item.additions = null;
                item.deletions = null;
            }
            continue;
        }
        try out.append(a, .{ .path = try a.dupe(u8, path), .additions = adds, .deletions = dels, .is_binary = binary });
    }
}

fn findNumStat(stats: []const NumStat, path: []const u8) ?NumStat {
    if (findNumStatIndex(stats, path)) |idx| return stats[idx];
    return null;
}

fn findNumStatIndex(stats: []const NumStat, path: []const u8) ?usize {
    for (stats, 0..) |st, idx| if (std.mem.eql(u8, st.path, path)) return idx;
    return null;
}

fn freeNumStats(a: std.mem.Allocator, stats: []NumStat) void {
    for (stats) |st| a.free(st.path);
    a.free(stats);
}

fn touchedLessThan(_: void, lhs: TouchedFile, rhs: TouchedFile) bool {
    const lr = gitStatusRank(lhs.status);
    const rr = gitStatusRank(rhs.status);
    if (lr != rr) return lr < rr;
    return std.mem.lessThan(u8, lhs.path, rhs.path);
}

fn gitStatusRank(status: GitFileStatus) u8 {
    return switch (status) {
        .updated => 0,
        .created => 1,
        .deleted => 2,
    };
}

// ─── prompt ───────────────────────────────────────────────────────────────

fn drawPrompt(win: vaxis.Window, p: theme.Palette, s: *State) void {
    widgets.fillBg(win, p.bg);
    widgets.hline(win, 0, p.border, p.bg);

    const metrics = promptLayoutMetrics(
        win.height,
        wantsPromptContext(s),
        promptVisualLineCount(s, promptInputWidthForMain(win.width, s.mode, s.prompt_mode)),
    ) orelse return;
    const card = win.child(.{
        .x_off = 4,
        .y_off = @intCast(metrics.card_y),
        .width = win.width -| 8,
        .height = metrics.card_h,
    });
    const accent = promptAccent(p, s.prompt_mode);
    const border_fg = if (s.mode == .insert) accent else p.border;
    widgets.fillBg(card, p.surface);
    widgets.roundedBorder(card, border_fg, p.surface);

    const inner = card.child(.{
        .x_off = 2,
        .y_off = @intCast(metrics.inner_y),
        .width = card.width -| 4,
        .height = metrics.inner_h,
    });

    if (metrics.show_context_row) {
        drawPromptContextRow(inner, p, s, accent);
    }

    const prompt_glyph = [_]vaxis.Segment{
        .{ .text = "› ", .style = .{ .fg = accent, .bg = p.surface, .bold = true } },
    };
    widgets.printLeft(inner, metrics.input_row, 0, &prompt_glyph);

    const prompt_mode_label = switch (s.prompt_mode) {
        .build => " BUILD ",
        .plan => " PLAN ",
    };
    const run_label = " Run ↵ ";
    const mode_label = switch (s.mode) {
        .insert => " INSERT ",
        .normal => " NORMAL ",
    };
    const actions_w = promptActionsWidth(inner.width, s.mode, s.prompt_mode);
    const input_win = inner.child(.{
        .x_off = 2,
        .y_off = @intCast(metrics.input_row),
        .width = inner.width -| (2 + actions_w),
        .height = metrics.input_h,
    });
    drawPromptInput(input_win, s, p);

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
        widgets.printLeft(inner, metrics.input_row, action_x, &actions);
    }

    if (metrics.card_y + metrics.card_h < win.height) {
        const hint_badge_bg = if (s.prompt_mode == .plan) accent else p.surface_select;
        switch (s.prompt_mode) {
            .build => {
                const hints = [_]vaxis.Segment{
                    .{ .text = "[/]", .style = .{ .fg = p.text, .bg = p.surface_select, .bold = true } },
                    .{ .text = " commands ", .style = .{ .fg = p.dim, .bg = p.bg } },
                    .{ .text = "·", .style = .{ .fg = p.border, .bg = p.bg } },
                    .{ .text = " ", .style = .{ .bg = p.bg } },
                    .{ .text = "[/plan]", .style = .{ .fg = p.text, .bg = hint_badge_bg, .bold = true } },
                    .{ .text = " app plan", .style = .{ .fg = p.dim, .bg = p.bg } },
                    .{ .text = "·", .style = .{ .fg = p.border, .bg = p.bg } },
                    .{ .text = " ", .style = .{ .bg = p.bg } },
                    .{ .text = "[/clear]", .style = .{ .fg = p.text, .bg = p.surface_select, .bold = true } },
                    .{ .text = " clear session", .style = .{ .fg = p.dim, .bg = p.bg } },
                    .{ .text = "·", .style = .{ .fg = p.border, .bg = p.bg } },
                    .{ .text = " ", .style = .{ .bg = p.bg } },
                    .{ .text = "[⇧Tab]", .style = .{ .fg = p.text, .bg = p.surface_select, .bold = true } },
                    .{ .text = " plan mode", .style = .{ .fg = p.dim, .bg = p.bg } },
                };
                widgets.printLeft(win, metrics.card_y + metrics.card_h, 4, &hints);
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
                widgets.printLeft(win, metrics.card_y + metrics.card_h, 4, &hints);
            },
        }
    }
}

const PromptLayoutMetrics = struct {
    card_y: u16,
    card_h: u16,
    inner_y: u16,
    inner_h: u16,
    input_row: u16,
    input_h: u16,
    show_context_row: bool,
};

fn promptLayoutMetrics(
    win_height: u16,
    wants_context: bool,
    requested_input_rows: u16,
) ?PromptLayoutMetrics {
    const card_y: u16 = 1;
    const remaining_h: u16 = win_height -| card_y;
    if (remaining_h < 2) return null;

    const max_inner_h: u16 = remaining_h - 2;
    const show_context_row = wants_context and remaining_h >= 4;
    const context_rows: u16 = if (show_context_row) 1 else 0;
    // Preserve the original padding row between context chips and input when
    // there's room and the input is a single line.
    const top_pad: u16 = if (show_context_row and requested_input_rows <= 1 and remaining_h >= 5) 1 else 0;
    const want_inner_h: u16 = context_rows + top_pad + @max(requested_input_rows, 1);
    const inner_h: u16 = @min(want_inner_h, max_inner_h);
    if (inner_h == 0) return null;
    const input_h: u16 = inner_h -| (context_rows + top_pad);
    if (input_h == 0) return null;
    const card_h: u16 = 2 + inner_h;
    if (card_y + card_h > win_height) return null;

    return .{
        .card_y = card_y,
        .card_h = card_h,
        .inner_y = 1,
        .inner_h = inner_h,
        .input_row = context_rows + top_pad,
        .input_h = input_h,
        .show_context_row = show_context_row,
    };
}

fn wantsPromptContext(s: *const State) bool {
    return s.prompt_mode == .plan or s.attachments.items.len > 0 or s.overlay != null;
}

fn promptAccent(p: theme.Palette, prompt_mode: PromptMode) theme.Color {
    return switch (prompt_mode) {
        .build => p.text,
        .plan => p.warn,
    };
}

fn promptActionsWidth(inner_width: u16, mode: Mode, prompt_mode: PromptMode) u16 {
    if (inner_width <= 38) return 0;
    const prompt_mode_label = switch (prompt_mode) {
        .build => " BUILD ",
        .plan => " PLAN ",
    };
    const mode_label = switch (mode) {
        .insert => " INSERT ",
        .normal => " NORMAL ",
    };
    const run_label = " Run ↵ ";
    return @intCast(mode_label.len + 2 + prompt_mode_label.len + 2 + run_label.len);
}

fn promptInputWidthForMain(main_width: u16, mode: Mode, prompt_mode: PromptMode) u16 {
    const card_width = main_width -| 8;
    const inner_width = card_width -| 4;
    const actions_width = promptActionsWidth(inner_width, mode, prompt_mode);
    return inner_width -| (2 + actions_width);
}

const PromptVisualPosition = struct {
    row: u16 = 0,
    col: u16 = 0,
};

fn promptVisualLineCount(s: *const State, wrap_width: u16) u16 {
    if (wrap_width == 0) return promptLineCount(s);
    var pos: PromptVisualPosition = .{};
    advancePromptVisualPosition(&pos, s.prompt.buf.firstHalf(), wrap_width);
    advancePromptVisualPosition(&pos, s.prompt.buf.secondHalf(), wrap_width);
    return pos.row +| 1;
}

fn promptCursorVisualPosition(s: *const State, wrap_width: u16) PromptVisualPosition {
    if (wrap_width == 0) return .{ .row = promptCursorRow(s), .col = promptCursorDisplayCol(s) };
    var pos: PromptVisualPosition = .{};
    advancePromptVisualPosition(&pos, s.prompt.buf.firstHalf(), wrap_width);
    return pos;
}

fn advancePromptVisualPosition(pos: *PromptVisualPosition, slice: []const u8, wrap_width: u16) void {
    var iter = vaxis.unicode.graphemeIterator(slice);
    while (iter.next()) |g| {
        const b = g.bytes(slice);
        if (b.len == 1 and (b[0] == '\n' or b[0] == '\r')) {
            pos.row +|= 1;
            pos.col = 0;
            continue;
        }
        const w: u16 = vaxis.gwidth.gwidth(b, .unicode);
        if (w == 0) continue;
        if (pos.col > 0 and pos.col > wrap_width -| w) {
            pos.row +|= 1;
            pos.col = 0;
        }
        pos.col = if (w > wrap_width) wrap_width else pos.col + w;
    }
}

fn drawPromptInput(win: vaxis.Window, s: *State, p: theme.Palette) void {
    if (win.width == 0 or win.height == 0) return;
    const first = s.prompt.buf.firstHalf();
    const second = s.prompt.buf.secondHalf();

    if (first.len == 0 and second.len == 0) {
        if (s.mode == .insert) {
            win.showCursor(0, 0);
        } else {
            const ph = [_]vaxis.Segment{
                .{ .text = "Press i to type…", .style = .{ .fg = p.label, .bg = p.surface } },
            };
            widgets.printLeft(win, 0, 0, &ph);
        }
        return;
    }

    const style = vaxis.Cell.Style{ .fg = p.text, .bg = p.surface };
    const total_rows = promptVisualLineCount(s, win.width);
    const cursor_pos = promptCursorVisualPosition(s, win.width);
    // Keep the cursor visible by shifting the rendered range when the prompt
    // has more visual lines than we can display.
    const scroll_offset: u16 = if (total_rows > win.height)
        @min(cursor_pos.row -| (win.height - 1), total_rows - win.height)
    else
        0;

    var render_row: i32 = -@as(i32, @intCast(scroll_offset));
    var col: u16 = 0;
    const cursor_render_row: u16 = if (cursor_pos.row >= scroll_offset)
        cursor_pos.row - scroll_offset
    else
        win.height;
    const cursor_col = cursor_pos.col;

    renderPromptHalf(win, first, style, &render_row, &col);
    renderPromptHalf(win, second, style, &render_row, &col);

    if (s.mode == .insert and cursor_render_row < win.height) {
        const safe_col: u16 = @min(cursor_col, win.width -| 1);
        win.showCursor(safe_col, cursor_render_row);
    }
}

fn renderPromptHalf(
    win: vaxis.Window,
    slice: []const u8,
    style: vaxis.Cell.Style,
    render_row: *i32,
    col: *u16,
) void {
    var iter = vaxis.unicode.graphemeIterator(slice);
    while (iter.next()) |g| {
        const b = g.bytes(slice);
        if (b.len == 1 and (b[0] == '\n' or b[0] == '\r')) {
            render_row.* += 1;
            col.* = 0;
            continue;
        }
        const w: u16 = vaxis.gwidth.gwidth(b, .unicode);
        if (w == 0) continue;
        if (col.* > 0 and col.* > win.width -| w) {
            render_row.* += 1;
            col.* = 0;
        }
        if (render_row.* >= 0) {
            const row_u: u16 = @intCast(render_row.*);
            if (row_u < win.height and w <= win.width) {
                win.writeCell(col.*, row_u, .{
                    .char = .{ .grapheme = b, .width = @intCast(w) },
                    .style = style,
                });
            }
        }
        col.* = if (w > win.width) win.width else col.* + w;
    }
}

fn drawPromptContextRow(inner: vaxis.Window, p: theme.Palette, s: *const State, accent: theme.Color) void {
    if (inner.height < 2) return;
    const row: u16 = 0;
    if (s.attachments.items.len == 0) {
        switch (s.prompt_mode) {
            .build => {
                const empty = [_]vaxis.Segment{
                    .{ .text = "Drop screenshots or paste image paths to attach", .style = .{ .fg = p.label, .bg = p.surface } },
                };
                widgets.printLeft(inner, row, 0, &empty);
            },
            .plan => {
                const empty = [_]vaxis.Segment{
                    .{ .text = "App plan context:", .style = .{ .fg = accent, .bg = p.surface, .bold = true } },
                    .{ .text = "  @ session  ", .style = .{ .fg = p.dim, .bg = p.surface } },
                    .{ .text = "# file  ", .style = .{ .fg = p.dim, .bg = p.surface } },
                    .{ .text = "drop image", .style = .{ .fg = p.dim, .bg = p.surface } },
                };
                widgets.printLeft(inner, row, 0, &empty);
            },
        }
        return;
    }

    var x: u16 = 0;
    for (s.attachments.items) |attachment| {
        const label = attachmentChipLabel(attachment);
        const chip_w: u16 = @intCast(@min(label.len + 2, std.math.maxInt(u16)));
        if (x + chip_w >= inner.width) break;
        const chip_bg = attachmentChipColor(p, accent, attachment);
        const chip_fg = switch (attachment) {
            .image => p.text,
            else => p.bg,
        };
        const seg = [_]vaxis.Segment{
            .{ .text = " ", .style = .{ .bg = chip_bg } },
            .{ .text = label, .style = .{ .fg = chip_fg, .bg = chip_bg, .bold = true } },
            .{ .text = " ", .style = .{ .bg = chip_bg } },
        };
        widgets.printLeft(inner, row, x, &seg);
        x +|= chip_w + 1;
        if (x >= inner.width) break;
    }
}

fn attachmentChipColor(p: theme.Palette, accent: theme.Color, attachment: Attachment) theme.Color {
    return switch (attachment) {
        .image => p.accent_purple,
        else => accent,
    };
}

fn attachmentChipLabel(attachment: Attachment) []const u8 {
    return switch (attachment) {
        .image => |image| imageDisplayLabel(image),
        else => attachment.label(),
    };
}

fn imageDisplayLabel(image: ImageAttachment) []const u8 {
    const base = std.fs.path.basename(image.label);
    if (base.len > 0 and !std.mem.eql(u8, base, ".")) return base;
    return std.fs.path.basename(image.absolute_path);
}

fn timelineAttachmentLabel(attachment: state.LogAttachment) []const u8 {
    return attachment.label;
}

fn timelineAttachmentColor(p: theme.Palette, attachment: state.LogAttachment) theme.Color {
    return switch (attachment.kind) {
        .image => p.accent_purple,
        else => p.warn,
    };
}

fn timelineAttachmentChipFg(p: theme.Palette, attachment: state.LogAttachment) theme.Color {
    return switch (attachment.kind) {
        .image => p.text,
        else => p.bg,
    };
}

fn measureTimelineAttachmentRows(attachments: []const state.LogAttachment, width: u16) u16 {
    if (attachments.len == 0 or width == 0) return 0;

    var rows: u16 = 1;
    var x: u16 = 0;
    for (attachments) |attachment| {
        const label = timelineAttachmentLabel(attachment);
        const chip_w: u16 = @intCast(@min(label.len + 2, std.math.maxInt(u16)));
        if (chip_w >= width) return rows;
        if (x > 0 and x + chip_w >= width) {
            rows +|= 1;
            x = 0;
        }
        x +|= chip_w + 1;
    }
    return rows;
}

fn drawTimelineAttachmentRows(
    win: vaxis.Window,
    p: theme.Palette,
    attachments: []const state.LogAttachment,
    clip_top: u16,
) void {
    if (win.width == 0 or win.height == 0 or attachments.len == 0) return;

    var logical_row: u16 = 0;
    var x: u16 = 0;
    for (attachments) |attachment| {
        const label = timelineAttachmentLabel(attachment);
        const chip_w: u16 = @intCast(@min(label.len + 2, std.math.maxInt(u16)));
        if (chip_w >= win.width) break;
        if (x > 0 and x + chip_w >= win.width) {
            logical_row +|= 1;
            x = 0;
        }

        if (logical_row >= clip_top) {
            const draw_row = logical_row - clip_top;
            if (draw_row >= win.height) break;
            const chip_bg = timelineAttachmentColor(p, attachment);
            const chip_fg = timelineAttachmentChipFg(p, attachment);
            const seg = [_]vaxis.Segment{
                .{ .text = " ", .style = .{ .bg = chip_bg } },
                .{ .text = label, .style = .{ .fg = chip_fg, .bg = chip_bg, .bold = true } },
                .{ .text = " ", .style = .{ .bg = chip_bg } },
            };
            widgets.printLeft(win, draw_row, x, &seg);
        }

        x +|= chip_w + 1;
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
    var threaded = std.Io.Threaded.init(a, .{});
    defer threaded.deinit();
    const io = threaded.io();
    var dir = std.Io.Dir.openDirAbsolute(io, root, .{ .iterate = true }) catch return &.{};
    defer dir.close(io);

    var walker = try dir.walk(a);
    defer walker.deinit();

    const max_items: usize = 6;
    while (try walker.next(io)) |entry| {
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
        const home = std.mem.span(std.c.getenv("HOME") orelse return error.AccessDenied);
        return try std.fs.path.join(a, &.{ home, raw[2..] });
    }
    if (std.fs.path.isAbsolute(raw)) return try a.dupe(u8, raw);
    var threaded = std.Io.Threaded.init(a, .{});
    defer threaded.deinit();
    const cwd = try std.process.currentPathAlloc(threaded.io(), a);
    defer a.free(cwd);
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
        .image => |left| switch (a1) {
            .image => |right| std.mem.eql(u8, left.absolute_path, right.absolute_path),
            else => false,
        },
        .session => |left| switch (a1) {
            .session => |right| std.mem.eql(u8, left.session_id, right.session_id),
            else => false,
        },
    };
}

const ParsedImageDraft = struct {
    absolute_path: []const u8,
    label: []const u8,
    format: ImageFormat,
    width: u32,
    height: u32,
    size_bytes: u64,
};

const ParsedImageSet = struct {
    recognized: bool,
    attachments: []const ParsedImageDraft,
};

fn parseDroppedImageAttachments(
    a: std.mem.Allocator,
    text: []const u8,
    session: state.Session,
    projects: []const state.Project,
) !ParsedImageSet {
    var items: std.ArrayList(ParsedImageDraft) = .empty;
    const trimmed = std.mem.trim(u8, text, " \t\r\n");
    if (trimmed.len == 0) return .{ .recognized = false, .attachments = &.{} };

    const project_root = projectPathForSession(a, session, projects);
    var lines = std.mem.splitScalar(u8, trimmed, '\n');
    while (lines.next()) |raw_line| {
        const line = std.mem.trim(u8, raw_line, " \t\r\n");
        if (line.len == 0) continue;
        const normalized = try normalizeDroppedPath(a, line);
        if (!isSupportedImagePath(normalized)) return .{ .recognized = false, .attachments = &.{} };

        const full_path = try canonicalizeDroppedPath(a, normalized);
        const info = readImageAttachmentInfo(a, full_path) catch return .{ .recognized = false, .attachments = &.{} };
        const label = if (project_root) |root|
            try imageLabelForProject(a, root, full_path)
        else
            try a.dupe(u8, std.fs.path.basename(full_path));
        try items.append(a, .{
            .absolute_path = full_path,
            .label = label,
            .format = info.format,
            .width = info.width,
            .height = info.height,
            .size_bytes = info.size_bytes,
        });
    }

    if (items.items.len == 0) return .{ .recognized = false, .attachments = &.{} };
    return .{ .recognized = true, .attachments = try items.toOwnedSlice(a) };
}

fn normalizeDroppedPath(a: std.mem.Allocator, raw: []const u8) ![]u8 {
    var trimmed = std.mem.trim(u8, raw, " \t\r\n");
    if (trimmed.len >= 2) {
        const first = trimmed[0];
        const last = trimmed[trimmed.len - 1];
        if ((first == '"' and last == '"') or (first == '\'' and last == '\'')) {
            trimmed = trimmed[1 .. trimmed.len - 1];
        }
    }

    var out: std.ArrayList(u8) = .empty;
    var i: usize = 0;
    while (i < trimmed.len) : (i += 1) {
        if (trimmed[i] == '\\' and i + 1 < trimmed.len) {
            i += 1;
            try out.append(a, trimmed[i]);
            continue;
        }
        try out.append(a, trimmed[i]);
    }
    return out.toOwnedSlice(a);
}

fn canonicalizeDroppedPath(a: std.mem.Allocator, path: []const u8) ![]u8 {
    if (std.fs.path.isAbsolute(path)) return try fsRealPathAlloc(a, path);
    var threaded = std.Io.Threaded.init(a, .{});
    defer threaded.deinit();
    const cwd = try std.process.currentPathAlloc(threaded.io(), a);
    defer a.free(cwd);
    const joined = try std.fs.path.join(a, &.{ cwd, path });
    defer a.free(joined);
    return fsRealPathAlloc(a, joined);
}

fn isSupportedImagePath(path: []const u8) bool {
    return detectImageFormat(path) != null;
}

fn detectImageFormat(path: []const u8) ?ImageFormat {
    const ext = std.fs.path.extension(path);
    if (ext.len <= 1) return null;
    const suffix = ext[1..];
    if (std.ascii.eqlIgnoreCase(suffix, "png")) return .png;
    if (std.ascii.eqlIgnoreCase(suffix, "jpg")) return .jpg;
    if (std.ascii.eqlIgnoreCase(suffix, "jpeg")) return .jpeg;
    if (std.ascii.eqlIgnoreCase(suffix, "webp")) return .webp;
    if (std.ascii.eqlIgnoreCase(suffix, "gif")) return .gif;
    return null;
}

fn imageLabelForProject(a: std.mem.Allocator, root: []const u8, full_path: []const u8) ![]u8 {
    const rel = try std.fs.path.relative(a, ".", null, root, full_path);
    if (!std.mem.startsWith(u8, rel, "..")) return rel;
    return try a.dupe(u8, std.fs.path.basename(full_path));
}

const ImageAttachmentInfo = struct {
    format: ImageFormat,
    width: u32,
    height: u32,
    size_bytes: u64,
};

fn readImageAttachmentInfo(a: std.mem.Allocator, full_path: []const u8) !ImageAttachmentInfo {
    var threaded = std.Io.Threaded.init(a, .{});
    defer threaded.deinit();
    const io = threaded.io();
    var file = try std.Io.Dir.openFileAbsolute(io, full_path, .{});
    defer file.close(io);
    const stat = try file.stat(io);
    var width: u32 = 0;
    var height: u32 = 0;

    var read_buffer: [1024 * 1024]u8 = undefined;
    if (zigimg.Image.fromFilePath(a, io, full_path, &read_buffer)) |img_loaded| {
        var img = img_loaded;
        defer img.deinit(a);
        width = @intCast(@min(img.width, std.math.maxInt(u32)));
        height = @intCast(@min(img.height, std.math.maxInt(u32)));
    } else |_| {}

    return .{
        .format = detectImageFormat(full_path) orelse return error.UnsupportedImageFormat,
        .width = width,
        .height = height,
        .size_bytes = stat.size,
    };
}

fn imageFormatLabel(format: ImageFormat) []const u8 {
    return switch (format) {
        .png => "PNG",
        .jpg => "JPG",
        .jpeg => "JPEG",
        .webp => "WEBP",
        .gif => "GIF",
    };
}

fn formatBytesBuf(buf: []u8, bytes: u64) ![]const u8 {
    const units = [_][]const u8{ "B", "KB", "MB", "GB" };
    var value = @as(f64, @floatFromInt(bytes));
    var idx: usize = 0;
    while (value >= 1024.0 and idx + 1 < units.len) : (idx += 1) {
        value /= 1024.0;
    }
    if (idx == 0) return try std.fmt.bufPrint(buf, "{d}{s}", .{ bytes, units[idx] });
    return try std.fmt.bufPrint(buf, "{d:.1}{s}", .{ value, units[idx] });
}

pub fn takeSubmission(
    a: std.mem.Allocator,
    s: *State,
    sp: state.StateProvider,
    session: state.Session,
    projects: []const state.Project,
) !Submission {
    var raw_prompt: ?[]const u8 = try takePrompt(s);
    errdefer if (raw_prompt) |prompt| a.free(prompt);

    const plan_body = runner.planCommandBody(raw_prompt.?);
    const app_plan = plan_body != null;
    const display_prompt = if (plan_body) |body| blk: {
        const owned = try a.dupe(u8, body);
        a.free(raw_prompt.?);
        raw_prompt = null;
        break :blk owned;
    } else blk: {
        const owned = raw_prompt.?;
        raw_prompt = null;
        break :blk owned;
    };
    errdefer a.free(display_prompt);

    const attachments = try summarizeLogAttachments(a, s.attachments.items);
    errdefer {
        for (attachments) |*attachment| attachment.deinit(a);
        a.free(attachments);
    }
    const backend_prompt = if (s.prompt_mode == .plan or app_plan)
        try composePlanningPrompt(a, s, sp, session, projects, display_prompt)
    else
        try composeBuildPrompt(a, s, sp, session, projects, display_prompt);
    s.clearAttachments();
    s.clearPromptOverlay();
    return .{
        .backend_prompt = backend_prompt,
        .display_prompt = display_prompt,
        .attachments = attachments,
    };
}

fn summarizeLogAttachments(a: std.mem.Allocator, attachments: []const Attachment) ![]state.LogAttachment {
    const out = try a.alloc(state.LogAttachment, attachments.len);
    var written: usize = 0;
    errdefer {
        for (out[0..written]) |*attachment| attachment.deinit(a);
        a.free(out);
    }

    for (attachments, 0..) |attachment, idx| {
        const label = switch (attachment) {
            .image => |image| imageDisplayLabel(image),
            else => attachment.label(),
        };
        out[idx] = .{
            .kind = switch (attachment) {
                .file => .file,
                .image => .image,
                .session => .session,
            },
            .label = try a.dupe(u8, label),
        };
        written = idx + 1;
    }
    return out;
}

fn composeBuildPrompt(
    a: std.mem.Allocator,
    s: *const State,
    sp: state.StateProvider,
    session: state.Session,
    projects: []const state.Project,
    raw: []const u8,
) ![]const u8 {
    if (s.attachments.items.len == 0) return try a.dupe(u8, raw);

    var out: std.ArrayList(u8) = .empty;
    try out.appendSlice(a, "Attached context:\n");
    for (s.attachments.items) |attachment| {
        switch (attachment) {
            .file => |file| try appendFileAttachmentContext(a, &out, session, projects, file),
            .image => |image| try appendImageAttachmentContext(a, &out, image),
            .session => |sess| try appendSessionAttachmentContext(a, &out, sp, sess),
        }
    }
    try out.appendSlice(a, "\nUser request:\n");
    try out.appendSlice(a, raw);
    return out.toOwnedSlice(a);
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
    try runner.appendPlanningInstructions(a, &out);

    if (s.attachments.items.len > 0) {
        try out.appendSlice(a, "\nAttached context:\n");
        for (s.attachments.items) |attachment| {
            switch (attachment) {
                .file => |file| try appendFileAttachmentContext(a, &out, session, projects, file),
                .image => |image| try appendImageAttachmentContext(a, &out, image),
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

fn appendImageAttachmentContext(
    a: std.mem.Allocator,
    out: *std.ArrayList(u8),
    image: ImageAttachment,
) !void {
    var size_buf: [32]u8 = undefined;
    const size = try formatBytesBuf(&size_buf, image.size_bytes);
    var dims_buf: [48]u8 = undefined;
    const dims = if (image.width > 0 and image.height > 0)
        try std.fmt.bufPrint(&dims_buf, "{d}x{d}", .{ image.width, image.height })
    else
        "unknown";
    try out.appendSlice(a, "\n[Image] ");
    try out.appendSlice(a, image.label);
    try out.appendSlice(a, "\npath: ");
    try out.appendSlice(a, image.absolute_path);
    try out.appendSlice(a, "\nformat: ");
    try out.appendSlice(a, imageFormatLabel(image.format));
    try out.appendSlice(a, "\nsize: ");
    try out.appendSlice(a, dims);
    try out.appendSlice(a, "\nbytes: ");
    try out.appendSlice(a, size);
    try out.appendSlice(a, "\n");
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
    const bytes = try fsReadFileAlloc(a, path, 16 * 1024 + 1);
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
        \\    clear_session: "c"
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

test "insert mode ctrl-shift-j inserts prompt newline" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try typeAscii(&s, &cfg, "first");
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'j', .mods = .{ .ctrl = true, .shift = true } }, &cfg));
    try typeAscii(&s, &cfg, "second");

    const got = try takePrompt(&s);
    defer std.testing.allocator.free(got);
    try std.testing.expectEqualStrings("first\nsecond", got);
    try std.testing.expectEqual(Focus.prompt, s.focus);
    try std.testing.expectEqual(Mode.insert, s.mode);
}

test "insert mode ctrl-shift-J (uppercase encoding) also inserts prompt newline" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try typeAscii(&s, &cfg, "first");
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'J', .mods = .{ .ctrl = true, .shift = true } }, &cfg));
    try typeAscii(&s, &cfg, "second");

    const got = try takePrompt(&s);
    defer std.testing.allocator.free(got);
    try std.testing.expectEqualStrings("first\nsecond", got);
}

test "insert mode normalizes carriage-return newline text" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try typeAscii(&s, &cfg, "first");
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{
        .codepoint = 0,
        .text = "\r",
        .mods = .{ .ctrl = true },
    }, &cfg));
    try typeAscii(&s, &cfg, "second");

    const got = try takePrompt(&s);
    defer std.testing.allocator.free(got);
    try std.testing.expectEqualStrings("first\nsecond", got);
}

test "prompt line count tracks embedded newlines" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try std.testing.expectEqual(@as(u16, 1), promptLineCount(&s));
    try s.prompt.insertSliceAtCursor("alpha\nbeta\ngamma");
    try std.testing.expectEqual(@as(u16, 3), promptLineCount(&s));
    try std.testing.expectEqual(@as(u16, 2), promptCursorRow(&s));
    try std.testing.expectEqual(@as(u16, 5), promptCursorDisplayCol(&s));
}

test "prompt visual line count wraps long input without modifying text" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try s.prompt.insertSliceAtCursor("abcdefghij");
    try std.testing.expectEqual(@as(u16, 1), promptLineCount(&s));
    try std.testing.expectEqual(@as(u16, 3), promptVisualLineCount(&s, 4));
    const cursor = promptCursorVisualPosition(&s, 4);
    try std.testing.expectEqual(@as(u16, 2), cursor.row);
    try std.testing.expectEqual(@as(u16, 2), cursor.col);

    const got = try takePrompt(&s);
    defer std.testing.allocator.free(got);
    try std.testing.expectEqualStrings("abcdefghij", got);
}

test "up arrow recalls sent prompt history from an empty prompt" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 1, .kind = .user, .content = "older prompt", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .agent, .content = "answer", .meta = "" },
        .{ .timestamp_ms = 3, .kind = .user, .content = "latest prompt", .meta = "" },
    };

    try std.testing.expectEqual(Outcome.none, try handleKeyWithHistory(&s, .{ .codepoint = vaxis.Key.up }, &cfg, &log));
    try std.testing.expectEqualStrings("latest prompt", s.prompt.buf.firstHalf());
    try std.testing.expect(s.prompt_history_active);

    try std.testing.expectEqual(Outcome.none, try handleKeyWithHistory(&s, .{ .codepoint = vaxis.Key.up }, &cfg, &log));
    try std.testing.expectEqualStrings("older prompt", s.prompt.buf.firstHalf());

    try std.testing.expectEqual(Outcome.none, try handleKeyWithHistory(&s, .{ .codepoint = vaxis.Key.down }, &cfg, &log));
    try std.testing.expectEqualStrings("latest prompt", s.prompt.buf.firstHalf());

    try std.testing.expectEqual(Outcome.none, try handleKeyWithHistory(&s, .{ .codepoint = vaxis.Key.down }, &cfg, &log));
    try std.testing.expectEqual(@as(usize, 0), promptBufferLen(&s));
    try std.testing.expect(!s.prompt_history_active);
}

test "typing or lateral arrows stop prompt history recall" {
    var cfg = try testConfig();
    defer cfg.deinit();

    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 1, .kind = .user, .content = "older prompt", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .user, .content = "latest prompt", .meta = "" },
    };

    var typed = State.init(std.testing.allocator);
    defer typed.deinit();
    try std.testing.expectEqual(Outcome.none, try handleKeyWithHistory(&typed, .{ .codepoint = vaxis.Key.up }, &cfg, &log));
    try std.testing.expectEqual(Outcome.none, try handleKeyWithHistory(&typed, .{ .codepoint = '!', .text = "!" }, &cfg, &log));
    try std.testing.expect(!typed.prompt_history_active);
    try std.testing.expectEqual(Outcome.none, try handleKeyWithHistory(&typed, .{ .codepoint = vaxis.Key.up }, &cfg, &log));
    const typed_prompt = try takePrompt(&typed);
    defer std.testing.allocator.free(typed_prompt);
    try std.testing.expectEqualStrings("latest prompt!", typed_prompt);

    var moved = State.init(std.testing.allocator);
    defer moved.deinit();
    try std.testing.expectEqual(Outcome.none, try handleKeyWithHistory(&moved, .{ .codepoint = vaxis.Key.up }, &cfg, &log));
    try std.testing.expectEqual(Outcome.none, try handleKeyWithHistory(&moved, .{ .codepoint = vaxis.Key.left }, &cfg, &log));
    try std.testing.expect(!moved.prompt_history_active);
    try std.testing.expectEqual(Outcome.none, try handleKeyWithHistory(&moved, .{ .codepoint = vaxis.Key.up }, &cfg, &log));
    const moved_prompt = try takePrompt(&moved);
    defer std.testing.allocator.free(moved_prompt);
    try std.testing.expectEqualStrings("latest prompt", moved_prompt);
}

test "up/down arrows move the prompt cursor between lines" {
    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try typeAscii(&s, &cfg, "alpha");
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'j', .mods = .{ .ctrl = true, .shift = true } }, &cfg));
    try typeAscii(&s, &cfg, "beta");
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'j', .mods = .{ .ctrl = true, .shift = true } }, &cfg));
    try typeAscii(&s, &cfg, "gamma");
    // Cursor should now be on row 2, col 5.
    try std.testing.expectEqual(@as(u16, 2), promptCursorRow(&s));
    try std.testing.expectEqual(@as(u16, 5), promptCursorDisplayCol(&s));

    // Up once: row 1, col preserved (clamped to "beta".len = 4).
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.up }, &cfg));
    try std.testing.expectEqual(@as(u16, 1), promptCursorRow(&s));
    try std.testing.expectEqual(@as(u16, 4), promptCursorDisplayCol(&s));

    // Up again: row 0, col 4.
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.up }, &cfg));
    try std.testing.expectEqual(@as(u16, 0), promptCursorRow(&s));

    // Up on first line is a no-op.
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.up }, &cfg));
    try std.testing.expectEqual(@as(u16, 0), promptCursorRow(&s));

    // Down brings us back to row 1.
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = vaxis.Key.down }, &cfg));
    try std.testing.expectEqual(@as(u16, 1), promptCursorRow(&s));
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
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'c', .text = "c" }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = '?', .text = "?" }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = 'q', .text = "q" }, &cfg));
    try std.testing.expectEqual(Outcome.none, try handleKey(&s, .{ .codepoint = '/', .text = "/" }, &cfg));

    const query = try sidebarSearchQuery(std.testing.allocator, &s);
    defer std.testing.allocator.free(query);
    try std.testing.expectEqualStrings("jkadc?q/", query);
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

test "clear confirmation requires repeated clear or enter" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try std.testing.expect(!try requestClear(&s, "s1"));
    try std.testing.expect(s.pending_clear_session_id != null);
    try std.testing.expect(try requestClear(&s, "s1"));
    s.clearPendingClear();
    try std.testing.expect(!try requestClear(&s, "s2"));
    s.clearPendingClear();
    try std.testing.expect(s.pending_clear_session_id == null);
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
    _ = try requestClear(&s, "s1");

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
    try std.testing.expect(s.pending_clear_session_id == null);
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
    const layout = computeSessionLayout(180, 48, true, false, 1);
    try std.testing.expectEqual(@as(u16, 40), layout.sidebar_w);
    try std.testing.expectEqual(@as(u16, 42), layout.inspector_w);
    try std.testing.expect(layout.main_x >= layout.sidebar_w);
    try std.testing.expect(layout.main_x + layout.main_w <= layout.inspector_x);
    try std.testing.expect(layout.inspector_x + layout.inspector_w <= 180);
    try std.testing.expect(layout.prompt_y >= layout.workspace_y);
    try std.testing.expect(layout.prompt_y + layout.prompt_h <= layout.footer_y);
}

test "session layout collapses inspector on narrow screens" {
    const layout = computeSessionLayout(100, 36, true, false, 1);
    try std.testing.expectEqual(@as(u16, 0), layout.inspector_w);
    try std.testing.expect(layout.main_w > 0);
    try std.testing.expectEqual(layout.sidebar_w, layout.main_x);
}

test "session layout grows prompt when context row needs padding" {
    const compact = computeSessionLayout(180, 48, true, false, 1);
    const padded = computeSessionLayout(180, 48, true, true, 1);
    try std.testing.expectEqual(@as(u16, compact.prompt_h + 1), padded.prompt_h);
}

test "session layout grows prompt when multiple input lines are present" {
    const single = computeSessionLayout(180, 48, true, false, 1);
    const triple = computeSessionLayout(180, 48, true, false, 3);
    try std.testing.expectEqual(@as(u16, single.prompt_h + 2), triple.prompt_h);
    try std.testing.expect(triple.prompt_h <= 48 / 2);
}

test "prompt layout metrics add blank row between chips and input when space allows" {
    const metrics = promptLayoutMetrics(6, true, 1).?;
    try std.testing.expect(metrics.show_context_row);
    try std.testing.expectEqual(@as(u16, 5), metrics.card_h);
    try std.testing.expectEqual(@as(u16, 3), metrics.inner_h);
    try std.testing.expectEqual(@as(u16, 2), metrics.input_row);
    try std.testing.expectEqual(@as(u16, 1), metrics.input_h);
}

test "prompt layout metrics grow input rows when multiline prompt needs them" {
    const metrics = promptLayoutMetrics(8, false, 3).?;
    try std.testing.expect(!metrics.show_context_row);
    try std.testing.expectEqual(@as(u16, 3), metrics.input_h);
    try std.testing.expectEqual(@as(u16, 5), metrics.card_h);
    try std.testing.expectEqual(@as(u16, 0), metrics.input_row);
}

test "session sidebar rows order projects alphabetically and include all sessions" {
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

    try std.testing.expectEqual(.project, rows[0].kind);
    try std.testing.expectEqualStrings("dojo", rows[0].project.?.id);
    try std.testing.expectEqual(.session, rows[1].kind);
    try std.testing.expectEqualStrings("s3", rows[1].session.?.id);
    try std.testing.expectEqual(.project, rows[2].kind);
    try std.testing.expectEqualStrings("pencil", rows[2].project.?.id);
    try std.testing.expectEqual(.project, rows[3].kind);
    try std.testing.expectEqualStrings("sqlv", rows[3].project.?.id);
    try std.testing.expectEqual(.session, rows[4].kind);
    try std.testing.expectEqualStrings("s1", rows[4].session.?.id);
    try std.testing.expectEqual(.session, rows[5].kind);
    try std.testing.expectEqualStrings("s2", rows[5].session.?.id);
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

test "inspector task recap uses latest user prompt and strips slash plan" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 1, .kind = .user, .content = "old task", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .complete, .content = "Turn complete.", .meta = "task complete" },
        .{ .timestamp_ms = 3, .kind = .user, .content = "  /plan   Refactor   auth\nwith details", .meta = "" },
        .{ .timestamp_ms = 4, .kind = .tool, .content = "Running zig build test", .meta = "tool:zig" },
    };
    const recap = try computeTaskRecap(a, testSessionWithLog("s1", "sqlv", "claude", .running, &log), true);
    try std.testing.expectEqualStrings("Refactor auth", recap.title);
    try std.testing.expectEqualStrings("Running zig build test", recap.detail);
    try std.testing.expectEqual(TaskStatus.working, recap.status);
}

test "inspector task recap empty state has no fake task" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const recap = try computeTaskRecap(a, testSession("s1", "sqlv", "claude", .running), false);
    try std.testing.expectEqualStrings("No task yet", recap.title);
    try std.testing.expectEqualStrings("Start by sending a prompt", recap.detail);
    try std.testing.expectEqual(TaskStatus.idle, recap.status);
}

test "inspector parses markdown checklists" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const steps = (try parseChecklistSteps(a,
        \\Plan:
        \\- [x] Parse config
        \\- [ ] Add git data
        \\1. [ ] Update tests
    , true)).?;
    try std.testing.expectEqual(@as(usize, 3), steps.len);
    try std.testing.expectEqualStrings("Parse config", steps[0].text);
    try std.testing.expectEqual(StepStatus.done, steps[0].status);
    try std.testing.expectEqual(StepStatus.running, steps[1].status);
    try std.testing.expectEqualStrings("Update tests", steps[2].text);
    try std.testing.expectEqual(StepSource.markdown_checklist, steps[2].source);
}

test "inspector parses numbered plan sections" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const steps = (try parseNumberedPlanSteps(a,
        \\Intro text
        \\## Implementation plan
        \\1. Add model
        \\2. Wire renderer
        \\- Validate tests
        \\Done
    , true)).?;
    try std.testing.expectEqual(@as(usize, 3), steps.len);
    try std.testing.expectEqualStrings("Add model", steps[0].text);
    try std.testing.expectEqual(StepStatus.running, steps[0].status);
    try std.testing.expectEqualStrings("Validate tests", steps[2].text);
    try std.testing.expectEqual(StepSource.markdown_numbered_plan, steps[2].source);
}

test "inspector git parsers merge porcelain and numstat fixtures" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const porcelain = " M src/screens/session.zig\x00A  src/agents/cli.zig\x00?? PLAN.md\x00 D old.txt\x00";
    const statuses = try parsePorcelainStatus(a, porcelain);
    defer freeStatusEntries(a, statuses);
    try std.testing.expectEqual(@as(usize, 4), statuses.len);
    try std.testing.expectEqual(GitFileStatus.updated, statuses[0].status);
    try std.testing.expectEqual(GitFileStatus.created, statuses[1].status);
    try std.testing.expectEqual(GitFileStatus.created, statuses[2].status);
    try std.testing.expectEqual(GitFileStatus.deleted, statuses[3].status);

    const stats = try parseCombinedNumstat(a, "10\t2\tsrc/screens/session.zig\n-\t-\timage.png\n", "4\t1\tsrc/screens/session.zig\n3\t0\tsrc/agents/cli.zig\n");
    defer freeNumStats(a, stats);
    const session_stat = findNumStat(stats, "src/screens/session.zig").?;
    try std.testing.expectEqual(@as(u32, 14), session_stat.additions.?);
    try std.testing.expectEqual(@as(u32, 3), session_stat.deletions.?);
    try std.testing.expect(findNumStat(stats, "image.png").?.is_binary);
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

test "normalizeDroppedPath handles quoted and escaped shell paths" {
    const quoted = try normalizeDroppedPath(std.testing.allocator, "\"/tmp/Screen Shot 2026-04-22.png\"");
    defer std.testing.allocator.free(quoted);
    try std.testing.expectEqualStrings("/tmp/Screen Shot 2026-04-22.png", quoted);

    const escaped = try normalizeDroppedPath(std.testing.allocator, "/tmp/Screen\\ Shot\\ 2026-04-22.png");
    defer std.testing.allocator.free(escaped);
    try std.testing.expectEqualStrings("/tmp/Screen Shot 2026-04-22.png", escaped);
}

test "handlePaste attaches dropped image paths instead of pasting raw text" {
    var tmp = std.testing.tmpDir(.{});
    defer tmp.cleanup();

    const png_1x1_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+nXxQAAAAASUVORK5CYII=";
    const decoder = std.base64.standard.Decoder;
    const decoded_len = try decoder.calcSizeForSlice(png_1x1_b64);
    const png_1x1 = try std.testing.allocator.alloc(u8, decoded_len);
    defer std.testing.allocator.free(png_1x1);
    try decoder.decode(png_1x1, png_1x1_b64);
    try tmp.dir.writeFile(std.testing.io, .{ .sub_path = "shot.png", .data = png_1x1 });

    const root = try tmp.dir.realPathFileAlloc(std.testing.io, ".", std.testing.allocator);
    defer std.testing.allocator.free(root);
    const full_path = try std.fs.path.join(std.testing.allocator, &.{ root, "shot.png" });
    defer std.testing.allocator.free(full_path);

    var cfg = try testConfig();
    defer cfg.deinit();
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    try typeAscii(&s, &cfg, "inspect this");

    const session = testSession("s1", root, "claude", .running);
    const result = try handlePaste(std.testing.allocator, &s, full_path, session, &.{});
    try std.testing.expectEqual(@as(usize, 1), result.attached_images);
    try std.testing.expect(!result.inserted_text);
    try std.testing.expectEqual(@as(usize, 1), s.attachments.items.len);
    try std.testing.expect(s.attachments.items[0] == .image);

    const prompt = try takePrompt(&s);
    defer std.testing.allocator.free(prompt);
    try std.testing.expectEqualStrings("inspect this", prompt);
}

test "image display labels use filename only" {
    var absolute_path = "/tmp/screens/Screenshot 2026-04-23 at 08.42.58.png".*;
    var label = "screens/Screenshot 2026-04-23 at 08.42.58.png".*;
    const image: ImageAttachment = .{
        .absolute_path = absolute_path[0..],
        .label = label[0..],
        .format = .png,
        .width = 0,
        .height = 0,
        .size_bytes = 0,
    };
    try std.testing.expectEqualStrings("Screenshot 2026-04-23 at 08.42.58.png", imageDisplayLabel(image));
}

test "takeSubmission treats slash plan as universal app-level planning" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-session-plan-command" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try state.JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();

    var s = State.init(std.testing.allocator);
    defer s.deinit();
    try s.prompt.insertSliceAtCursor("/plan refactor auth");

    var submission = try takeSubmission(std.testing.allocator, &s, jp.provider(), testSession("s1", "/tmp", "codex", .running), &.{});
    defer submission.deinit(std.testing.allocator);

    try std.testing.expectEqualStrings("refactor auth", submission.display_prompt);
    try std.testing.expect(std.mem.indexOf(u8, submission.backend_prompt, "universal for every agent backend") != null);
    try std.testing.expect(std.mem.indexOf(u8, submission.backend_prompt, "agent-specific planning mode") != null);
    try std.testing.expect(std.mem.indexOf(u8, submission.backend_prompt, "/plan refactor auth") == null);
    try std.testing.expect(std.mem.indexOf(u8, submission.backend_prompt, "User request:\nrefactor auth") != null);
}

test "takeSubmission keeps display prompt clean while backend prompt includes image context" {
    const tmp_base = try std.fs.path.join(std.testing.allocator, &.{ ".zig-cache", "atelier-test-session-submission" });
    defer std.testing.allocator.free(tmp_base);
    fsDeleteTree(tmp_base);

    var jp = try state.JsonProvider.init(std.testing.allocator, tmp_base);
    defer jp.deinit();

    var s = State.init(std.testing.allocator);
    defer s.deinit();
    try s.prompt.insertSliceAtCursor("How many screenshots are there?");
    _ = try appendAttachment(&s, .{ .image = .{
        .absolute_path = try std.testing.allocator.dupe(u8, "/tmp/screens/Screenshot 2026-04-23 at 09.49.57.png"),
        .label = try std.testing.allocator.dupe(u8, "tmp/screens/Screenshot 2026-04-23 at 09.49.57.png"),
        .format = .png,
        .width = 1298,
        .height = 584,
        .size_bytes = 67800,
    } });

    var submission = try takeSubmission(std.testing.allocator, &s, jp.provider(), testSession("s1", "/tmp", "claude", .running), &.{});
    defer submission.deinit(std.testing.allocator);

    try std.testing.expectEqualStrings("How many screenshots are there?", submission.display_prompt);
    try std.testing.expect(std.mem.indexOf(u8, submission.backend_prompt, "Attached context:") != null);
    try std.testing.expect(std.mem.indexOf(u8, submission.backend_prompt, "Screenshot 2026-04-23 at 09.49.57.png") != null);
    try std.testing.expectEqual(@as(usize, 1), submission.attachments.len);
    try std.testing.expectEqual(state.LogAttachmentKind.image, submission.attachments[0].kind);
    try std.testing.expectEqualStrings("Screenshot 2026-04-23 at 09.49.57.png", submission.attachments[0].label);
    try std.testing.expectEqual(@as(usize, 0), s.attachments.items.len);
}

test "timeline height grows for user attachment pills" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const plain: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .user,
        .content = "How many screenshots are there?",
        .meta = "",
    };
    const with_attachments: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .user,
        .content = "How many screenshots are there?",
        .meta = "",
        .attachments = &[_]state.LogAttachment{
            .{ .kind = .image, .label = "Screenshot 2026-04-23 at 09.49.34.png" },
            .{ .kind = .image, .label = "Screenshot 2026-04-23 at 09.49.57.png" },
        },
    };

    try std.testing.expect(try heightOf(a, with_attachments, 60) > try heightOf(a, plain, 60));
}

test "user timeline entries preserve literal multiline text" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const entry: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .user,
        .content = "first\nsecond\nthird",
        .meta = "",
    };

    try std.testing.expectEqual(@as(u16, 3), try entryLineCount(a, entry, 80));
}

test "user timeline entries render fenced code blocks" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderLiteralLines(a,
        \\Before
        \\```bash
        \\TOOL bash - $args
        \\output
        \\```
        \\After
    , 80);

    try std.testing.expectEqual(@as(usize, 6), lines.len);
    try std.testing.expectEqual(.normal, lines[0].kind);
    try std.testing.expectEqual(.blank, lines[1].kind);
    try std.testing.expectEqual(.code, lines[2].kind);
    try std.testing.expectEqual(.code, lines[3].kind);
    try std.testing.expectEqual(.blank, lines[4].kind);
    try std.testing.expectEqual(.normal, lines[5].kind);
    try std.testing.expectEqualStrings("TOOL bash - $args", lines[2].text);
    try std.testing.expectEqualStrings("output", lines[3].text);
}

test "handlePaste falls back to prompt insertion for non-image text" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    const session = testSession("s1", "/tmp", "claude", .running);
    const result = try handlePaste(std.testing.allocator, &s, "plain pasted text", session, &.{});
    try std.testing.expectEqual(@as(usize, 0), result.attached_images);
    try std.testing.expect(result.inserted_text);

    const prompt = try takePrompt(&s);
    defer std.testing.allocator.free(prompt);
    try std.testing.expectEqualStrings("plain pasted text", prompt);
}

test "handlePaste normalizes carriage return line endings in prompt text" {
    var s = State.init(std.testing.allocator);
    defer s.deinit();

    const session = testSession("s1", "/tmp", "claude", .running);
    const result = try handlePaste(std.testing.allocator, &s, "first\rsecond\r\nthird", session, &.{});
    try std.testing.expectEqual(@as(usize, 0), result.attached_images);
    try std.testing.expect(result.inserted_text);
    try std.testing.expectEqual(@as(u16, 3), promptLineCount(&s));

    const prompt = try takePrompt(&s);
    defer std.testing.allocator.free(prompt);
    try std.testing.expectEqualStrings("first\nsecond\nthird", prompt);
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

test "tool timeline entries stay to one compact row" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const entry: state.LogEntry = .{
        .timestamp_ms = 0,
        .kind = .tool,
        .content = "line one\nline two\nline three",
        .meta = "read",
    };

    try std.testing.expectEqual(@as(u16, 1), try heightOf(a, entry, 80));
    const summary = try compactToolSummary(a, entry.content);
    try std.testing.expectEqualStrings("line one line two line three", summary);
    try std.testing.expectEqualStrings("read - line one line two line three", try toolInlineSummary(a, entry));
    try std.testing.expectEqual(@as(u16, 1), try entryLineCount(a, entry, 80));
}

// Pi emits start/update/end records for a single tool call. The timeline should
// show that as one row like: `TOOL bash - $args output`.
test "timelineEntries compacts pi tool lifecycle into one row" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 0, .kind = .agent, .content = "{\"command\":\"nl -ba src/screens/session.zig\"}", .meta = "stream_chunk" },
        .{ .timestamp_ms = 1, .kind = .tool, .content = "bash — nl -ba src/screens/session.zig", .meta = "tool_execution_start" },
        .{ .timestamp_ms = 2, .kind = .tool, .content = "bash — nl -ba src/screens/session.zig", .meta = "tool_execution_update" },
        .{ .timestamp_ms = 3, .kind = .tool, .content = "bash — 1418 fn drawSidebarSessionRow(", .meta = "tool_execution_end" },
    };

    const entries = try timelineEntries(a, &log);
    try std.testing.expectEqual(@as(usize, 1), entries.len);
    try std.testing.expectEqualStrings("bash", entries[0].meta);
    try std.testing.expectEqualStrings("nl -ba src/screens/session.zig\n1418 fn drawSidebarSessionRow(", entries[0].content);
    try std.testing.expectEqualStrings("bash - nl -ba src/screens/session.zig 1418 fn drawSidebarSessionRow(", try toolInlineSummary(a, entries[0]));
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

test "renderMarkdownLines turns edit payload JSON into unified diff rows" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\{"path":"src/main.zig","edits":[{"oldText":"const a = 1;\nconst b = 2;\n","newText":"const a = 1;\nconst b = 3;\nconst c = 4;\n"}]}
    , 80);

    try std.testing.expect(lines.len >= 6);
    try std.testing.expectEqual(.diff_header, lines[0].kind);
    try std.testing.expectEqualStrings("edit src/main.zig", lines[0].text);
    try std.testing.expectEqual(.diff_hunk, lines[1].kind);
    try std.testing.expectEqual(.diff_context, lines[2].kind);
    try std.testing.expectEqual(.diff_removed, lines[3].kind);
    try std.testing.expectEqual(.diff_added, lines[4].kind);
    try std.testing.expectEqual(.diff_added, lines[5].kind);
    try std.testing.expectEqualStrings("  const a = 1;", lines[2].text);
    try std.testing.expectEqualStrings("- const b = 2;", lines[3].text);
    try std.testing.expectEqualStrings("+ const b = 3;", lines[4].text);
}

test "renderMarkdownLines formats headings lists and inline markers" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\## Atelier
        \\- **3 screens**: `Dashboard` and Session
    , 80);

    try std.testing.expectEqual(@as(usize, 3), lines.len);
    try std.testing.expectEqual(.heading2, lines[0].kind);
    try std.testing.expectEqual(.blank, lines[1].kind);
    try std.testing.expectEqual(.list, lines[2].kind);
    try std.testing.expectEqualStrings("Atelier", lines[0].text);
    try std.testing.expectEqualStrings("• **3 screens**: `Dashboard` and Session", lines[2].text);
}

test "renderMarkdownLines separates headings from surrounding prose" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\First line of prose
        \\
        \\## Section
        \\Second line of prose
    , 80);

    try std.testing.expectEqual(@as(usize, 5), lines.len);
    try std.testing.expectEqual(.normal, lines[0].kind);
    try std.testing.expectEqual(.blank, lines[1].kind);
    try std.testing.expectEqual(.heading2, lines[2].kind);
    try std.testing.expectEqual(.blank, lines[3].kind);
    try std.testing.expectEqual(.normal, lines[4].kind);
    try std.testing.expectEqualStrings("First line of prose", lines[0].text);
    try std.testing.expectEqualStrings("Second line of prose", lines[4].text);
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

test "renderMarkdownLines adds spacing around fenced code blocks" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\Before code
        \\```zig
        \\const x = 1;
        \\```
        \\After code
    , 80);

    try std.testing.expectEqual(@as(usize, 5), lines.len);
    try std.testing.expectEqual(.normal, lines[0].kind);
    try std.testing.expectEqual(.blank, lines[1].kind);
    try std.testing.expectEqual(.code, lines[2].kind);
    try std.testing.expectEqual(.blank, lines[3].kind);
    try std.testing.expectEqual(.normal, lines[4].kind);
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
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, "**") == null);
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, "`main.zig`") != null);
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, "main.zig") != null);
    try std.testing.expect(std.mem.indexOf(u8, lines[2].text, "Entry point") != null);
}

test "renderMarkdownLines formats block quotes" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();

    const lines = try renderMarkdownLines(a,
        \\> Use `zig build`
        \\> before shipping.
    , 80);

    try std.testing.expectEqual(@as(usize, 2), lines.len);
    try std.testing.expectEqual(.quote, lines[0].kind);
    try std.testing.expectEqual(.quote, lines[1].kind);
    try std.testing.expectEqualStrings("Use `zig build`", lines[0].text);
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

test "timelineEntries concatenates inline stream chunks without fake newlines" {
    var arena = std.heap.ArenaAllocator.init(std.testing.allocator);
    defer arena.deinit();
    const a = arena.allocator();
    const log = [_]state.LogEntry{
        .{ .timestamp_ms = 0, .kind = .agent, .content = "Hello ", .meta = "stream_chunk" },
        .{ .timestamp_ms = 1, .kind = .agent, .content = "world", .meta = "" },
        .{ .timestamp_ms = 2, .kind = .agent, .content = "Next line", .meta = "" },
    };
    const entries = try timelineEntries(a, &log);

    try std.testing.expectEqual(@as(usize, 1), entries.len);
    try std.testing.expectEqualStrings("Hello world\nNext line", entries[0].content);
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

fn fsRealPathAlloc(a: std.mem.Allocator, path: []const u8) ![]u8 {
    var threaded = std.Io.Threaded.init(a, .{});
    defer threaded.deinit();
    const io = threaded.io();
    if (std.fs.path.isAbsolute(path)) return try std.Io.Dir.realPathFileAbsoluteAlloc(io, path, a);
    return try std.Io.Dir.cwd().realPathFileAlloc(io, path, a);
}

fn fsReadFileAlloc(a: std.mem.Allocator, path: []const u8, max_bytes: usize) ![]u8 {
    var threaded = std.Io.Threaded.init(a, .{});
    defer threaded.deinit();
    return try std.Io.Dir.cwd().readFileAlloc(threaded.io(), path, a, .limited(max_bytes));
}

fn fsDeleteTree(path: []const u8) void {
    var threaded = std.Io.Threaded.init(std.heap.page_allocator, .{});
    defer threaded.deinit();
    std.Io.Dir.cwd().deleteTree(threaded.io(), path) catch {};
}

fn milliTimestamp() i64 {
    var ts: std.c.timespec = undefined;
    if (std.c.clock_gettime(.REALTIME, &ts) != 0) return 0;
    return @as(i64, @intCast(ts.sec)) * 1000 + @divTrunc(@as(i64, @intCast(ts.nsec)), 1_000_000);
}
