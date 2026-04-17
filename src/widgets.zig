//! Small rendering helpers shared across screens. Everything here takes a
//! pre-sized `vaxis.Window` and paints inside it — no layout math leaks
//! between callers.

const std = @import("std");
const vaxis = @import("vaxis");
const theme = @import("theme.zig");

pub const box_rounded: [6][]const u8 = .{ "╭", "─", "╮", "│", "╯", "╰" };

/// Paint a 1-cell rounded border using `fg` with `bg` fill. The window's
/// interior (one cell inside the border) is left untouched so the caller can
/// draw content on top.
pub fn roundedBorder(win: vaxis.Window, fg: theme.Color, bg: theme.Color) void {
    if (win.width < 2 or win.height < 2) return;
    const W = win.width;
    const H = win.height;
    const style: vaxis.Cell.Style = .{ .fg = fg, .bg = bg };

    win.writeCell(0, 0, cell("╭", style));
    win.writeCell(W - 1, 0, cell("╮", style));
    win.writeCell(0, H - 1, cell("╰", style));
    win.writeCell(W - 1, H - 1, cell("╯", style));

    var x: u16 = 1;
    while (x + 1 < W) : (x += 1) {
        win.writeCell(x, 0, cell("─", style));
        win.writeCell(x, H - 1, cell("─", style));
    }
    var y: u16 = 1;
    while (y + 1 < H) : (y += 1) {
        win.writeCell(0, y, cell("│", style));
        win.writeCell(W - 1, y, cell("│", style));
    }
}

fn cell(g: []const u8, style: vaxis.Cell.Style) vaxis.Cell {
    return .{ .char = .{ .grapheme = g, .width = 1 }, .style = style };
}

pub fn fillBg(win: vaxis.Window, bg: theme.Color) void {
    win.fill(.{ .style = .{ .bg = bg } });
}

pub fn hline(win: vaxis.Window, row: u16, fg: theme.Color, bg: theme.Color) void {
    if (row >= win.height) return;
    var x: u16 = 0;
    while (x < win.width) : (x += 1) {
        win.writeCell(x, row, cell("─", .{ .fg = fg, .bg = bg }));
    }
}

/// Print segments anchored to the left edge of `win` at row `row`, padding
/// with `bg` on the right up to `width`.
pub fn printLeft(win: vaxis.Window, row: u16, col: u16, segs: []const vaxis.Segment) void {
    _ = win.print(segs, .{ .col_offset = col, .row_offset = row, .wrap = .none });
}

/// Print segments right-aligned at `row` inside `win`. `total_width` is the
/// rendered width of `segs` (caller must compute it; vaxis doesn't know
/// ahead of time).
pub fn printRight(win: vaxis.Window, row: u16, total_width: u16, segs: []const vaxis.Segment) void {
    const x: u16 = if (win.width > total_width) win.width - total_width else 0;
    _ = win.print(segs, .{ .col_offset = x, .row_offset = row, .wrap = .none });
}

/// Draw a solid progress bar of `width` cells at `(col, row)`, filled to
/// `ratio` (0.0..1.0). Uses `#` in the filled region and `·` for the rest,
/// styled with accent and dim colors.
pub fn progressBar(
    win: vaxis.Window,
    col: u16,
    row: u16,
    width: u16,
    ratio: f32,
    accent: theme.Color,
    dim: theme.Color,
    bg: theme.Color,
) void {
    if (width == 0 or row >= win.height) return;
    const clamped = @max(0.0, @min(1.0, ratio));
    const filled: u16 = @intFromFloat(@as(f32, @floatFromInt(width)) * clamped);
    var i: u16 = 0;
    while (i < width) : (i += 1) {
        const g: []const u8 = if (i < filled) "▬" else "░";
        const fg = if (i < filled) accent else dim;
        win.writeCell(col + i, row, cell(g, .{ .fg = fg, .bg = bg }));
    }
}

/// Status dot helper — "● " with the requested fg color.
pub fn dotSegment(color: theme.Color, bg: theme.Color) vaxis.Segment {
    return .{ .text = "● ", .style = .{ .fg = color, .bg = bg } };
}

/// Mirrors the key patterns handled by vaxis' TextInput widget so screens can
/// give focused text inputs precedence before global shortcuts fire.
pub fn textInputOwnsKey(key: vaxis.Key) bool {
    const plain_text = key.text != null and !key.mods.ctrl and !key.mods.super and !key.mods.meta and !key.mods.hyper;
    return key.matches(vaxis.Key.backspace, .{}) or
        key.matches(vaxis.Key.delete, .{}) or
        key.matches('d', .{ .ctrl = true }) or
        key.matches(vaxis.Key.left, .{}) or
        key.matches('b', .{ .ctrl = true }) or
        key.matches(vaxis.Key.right, .{}) or
        key.matches('f', .{ .ctrl = true }) or
        key.matches('a', .{ .ctrl = true }) or
        key.matches(vaxis.Key.home, .{}) or
        key.matches('e', .{ .ctrl = true }) or
        key.matches(vaxis.Key.end, .{}) or
        key.matches('k', .{ .ctrl = true }) or
        key.matches('u', .{ .ctrl = true }) or
        key.matches('b', .{ .alt = true }) or
        key.matches(vaxis.Key.left, .{ .alt = true }) or
        key.matches('f', .{ .alt = true }) or
        key.matches(vaxis.Key.right, .{ .alt = true }) or
        key.matches(vaxis.Key.backspace, .{ .alt = true }) or
        key.matches('w', .{ .ctrl = true }) or
        key.matches('d', .{ .alt = true }) or
        plain_text;
}
