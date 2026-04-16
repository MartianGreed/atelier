const std = @import("std");
const vaxis = @import("vaxis");
const theme = @import("theme.zig");
const config = @import("config.zig");

pub const std_options: std.Options = .{
    .log_level = .warn,
};

test {
    std.testing.refAllDecls(config);
}

const Event = union(enum) {
    key_press: vaxis.Key,
    winsize: vaxis.Winsize,
    focus_in,
    focus_out,
};

pub fn main() !void {
    var gpa = std.heap.GeneralPurposeAllocator(.{}){};
    defer _ = gpa.deinit();
    const allocator = gpa.allocator();

    const args = try std.process.argsAlloc(allocator);
    defer std.process.argsFree(allocator, args);

    if (args.len >= 2 and std.mem.eql(u8, args[1], "config")) {
        return runConfigSubcommand(allocator, args[2..]);
    }

    var cfg = config.load(allocator) catch |err| {
        std.debug.print("atelier: failed to load config: {s}\n", .{@errorName(err)});
        return err;
    };
    defer cfg.deinit();

    try runTui(allocator, &cfg);
}

fn runConfigSubcommand(allocator: std.mem.Allocator, args: []const [:0]u8) !void {
    if (args.len == 0) {
        std.debug.print("usage: atelier config <path|check>\n", .{});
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

fn runTui(allocator: std.mem.Allocator, cfg: *const config.Config) !void {
    var tty_buffer: [4096]u8 = undefined;
    var tty = try vaxis.Tty.init(&tty_buffer);
    defer tty.deinit();

    var vx = try vaxis.init(allocator, .{});
    defer vx.deinit(allocator, tty.writer());

    var loop: vaxis.Loop(Event) = .{ .tty = &tty, .vaxis = &vx };
    try loop.init();
    try loop.start();
    defer loop.stop();

    try vx.enterAltScreen(tty.writer());
    try vx.queryTerminal(tty.writer(), 1 * std.time.ns_per_s);

    const p = theme.default;

    while (true) {
        const event = loop.nextEvent();
        switch (event) {
            .key_press => |key| {
                if (cfg.lookup(.dashboard, key)) |action| switch (action) {
                    .quit => break,
                    else => {},
                };
            },
            .winsize => |ws| try vx.resize(allocator, tty.writer(), ws),
            else => {},
        }

        const root = vx.window();
        root.clear();
        root.fill(.{ .style = .{ .bg = p.bg } });

        drawTopbar(root, p);
        drawBody(root, p);
        drawFooter(root, p, cfg);

        try vx.render(tty.writer());
    }
}

fn drawTopbar(root: vaxis.Window, p: theme.Palette) void {
    const bar = root.child(.{ .height = 2 });
    bar.fill(.{ .style = .{ .bg = p.bg } });

    const left_segs = [_]vaxis.Segment{
        .{ .text = "● ", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
        .{ .text = "atelier", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
        .{ .text = "  ·  ", .style = .{ .fg = p.border, .bg = p.bg } },
        .{ .text = "agents", .style = .{ .fg = p.muted, .bg = p.bg } },
    };
    _ = bar.print(&left_segs, .{ .col_offset = 2, .row_offset = 0 });

    const border_row = bar.child(.{ .y_off = 1, .height = 1 });
    var col: u16 = 0;
    while (col < border_row.width) : (col += 1) {
        border_row.writeCell(col, 0, .{
            .char = .{ .grapheme = "─", .width = 1 },
            .style = .{ .fg = p.border, .bg = p.bg },
        });
    }
}

fn drawBody(root: vaxis.Window, p: theme.Palette) void {
    const body_height: u16 = if (root.height > 3) root.height - 3 else 0;
    const body = root.child(.{ .y_off = 2, .height = body_height });
    body.fill(.{ .style = .{ .bg = p.bg } });

    const title = [_]vaxis.Segment{
        .{ .text = "hello atelier", .style = .{ .fg = p.text, .bg = p.bg, .bold = true } },
    };
    const title_w: u16 = 13;
    const tx: u16 = if (body.width > title_w) (body.width - title_w) / 2 else 0;
    const ty: u16 = body.height / 2;
    _ = body.print(&title, .{ .col_offset = tx, .row_offset = ty });

    const hint = [_]vaxis.Segment{
        .{ .text = "press q to quit", .style = .{ .fg = p.dim, .bg = p.bg } },
    };
    const hint_w: u16 = 15;
    const hx: u16 = if (body.width > hint_w) (body.width - hint_w) / 2 else 0;
    _ = body.print(&hint, .{ .col_offset = hx, .row_offset = ty + 2 });
}

fn drawFooter(root: vaxis.Window, p: theme.Palette, cfg: *const config.Config) void {
    const y_off: i17 = if (root.height > 0) @intCast(root.height - 1) else 0;
    const foot = root.child(.{ .y_off = y_off, .height = 1 });
    foot.fill(.{ .style = .{ .bg = p.bg } });

    // Show first binding for `quit` so users see live keymap.
    const quit_key = firstDisplayFor(cfg.global, .quit) orelse "q";
    var quit_buf: [32]u8 = undefined;
    const quit_label = std.fmt.bufPrint(&quit_buf, "{s} quit", .{quit_key}) catch "q quit";
    const left = [_]vaxis.Segment{
        .{ .text = quit_label, .style = .{ .fg = p.dim, .bg = p.bg } },
    };
    _ = foot.print(&left, .{ .col_offset = 2, .row_offset = 0 });

    const right = [_]vaxis.Segment{
        .{ .text = "● ", .style = .{ .fg = p.live, .bg = p.bg } },
        .{ .text = "bootstrap", .style = .{ .fg = p.dim, .bg = p.bg } },
    };
    const right_w: u16 = 11;
    const x: u16 = if (foot.width > right_w + 2) foot.width - right_w - 2 else 0;
    _ = foot.print(&right, .{ .col_offset = x, .row_offset = 0 });
}

fn firstDisplayFor(bindings: []const config.Binding, action: config.Action) ?[]const u8 {
    for (bindings) |b| if (b.action == action) return b.display;
    return null;
}
