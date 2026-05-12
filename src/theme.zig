const vaxis = @import("vaxis");

pub const Color = vaxis.Color;

fn rgb(comptime r: u8, comptime g: u8, comptime b: u8) Color {
    return .{ .rgb = .{ r, g, b } };
}

pub const Palette = struct {
    bg: Color,
    surface: Color,
    surface_select: Color,
    border: Color,
    text: Color,
    muted: Color,
    dim: Color,
    label: Color,
    inactive: Color,
    live: Color,
    warn: Color,
    err: Color,
    accent_purple: Color,
    diff_add: Color,
    new_badge: Color,
    terminal_bg: Color,
    terminal_border: Color,
    code_bg: Color,
    inline_code_bg: Color,
    quote_bg: Color,
    quote_border: Color,
};

pub const default: Palette = .{
    .bg = rgb(0x0E, 0x0E, 0x12),
    .surface = rgb(0x17, 0x17, 0x1C),
    .surface_select = rgb(0x1C, 0x1C, 0x22),
    .border = rgb(0x26, 0x26, 0x2C),
    .text = rgb(0xF5, 0xF2, 0xEC),
    .muted = rgb(0xA2, 0x9D, 0x90),
    .dim = rgb(0x8A, 0x85, 0x78),
    .label = rgb(0x60, 0x5C, 0x54),
    .inactive = rgb(0x44, 0x41, 0x47),
    .live = rgb(0x2E, 0xD0, 0x7B),
    .warn = rgb(0xF5, 0x9E, 0x0B),
    .err = rgb(0xEF, 0x44, 0x44),
    .accent_purple = rgb(0xB1, 0x4D, 0xFF),
    .diff_add = rgb(0x4A, 0xDE, 0x80),
    .new_badge = rgb(0xFB, 0xBF, 0x24),
    .terminal_bg = rgb(0x05, 0x05, 0x08),
    .terminal_border = rgb(0x1A, 0x1A, 0x22),
    .code_bg = rgb(0x0B, 0x0C, 0x11),
    .inline_code_bg = rgb(0x22, 0x25, 0x2E),
    .quote_bg = rgb(0x12, 0x14, 0x18),
    .quote_border = rgb(0x4B, 0x55, 0x63),
};

pub const Glyphs = struct {
    dot_filled: []const u8,
    dot_outline: []const u8,
    check: []const u8,
    chevron_down: []const u8,
    chevron_right: []const u8,
    arrow_right: []const u8,
    enter_key: []const u8,
    cmd_key: []const u8,
    bullet: []const u8,
};

pub const unicode_glyphs: Glyphs = .{
    .dot_filled = "●",
    .dot_outline = "○",
    .check = "✓",
    .chevron_down = "▾",
    .chevron_right = "›",
    .arrow_right = "→",
    .enter_key = "↵",
    .cmd_key = "⌘",
    .bullet = "·",
};

pub const ascii_glyphs: Glyphs = .{
    .dot_filled = "*",
    .dot_outline = "o",
    .check = "v",
    .chevron_down = "v",
    .chevron_right = ">",
    .arrow_right = "->",
    .enter_key = "<CR>",
    .cmd_key = "Ctrl",
    .bullet = ".",
};
