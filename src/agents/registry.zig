//! Detect installed coding-agent CLIs (claude, codex, …) via a cheap
//! `<bin> --version` probe. Results are cached in memory with a TTL; the
//! TUI can surface "not installed" hints based on the cache.

const std = @import("std");

pub const Availability = struct {
    installed: bool,
    version: []const u8,
    checked_at_ms: i64,
};

pub const Registry = struct {
    gpa: std.mem.Allocator,
    /// TTL for each cached availability in milliseconds. Defaults to 5 min
    /// per the t3code pattern (rarely refresh; users rarely uninstall).
    ttl_ms: i64 = 5 * 60 * 1000,
    entries: std.StringHashMap(Availability),

    pub fn init(gpa: std.mem.Allocator) Registry {
        return .{ .gpa = gpa, .entries = std.StringHashMap(Availability).init(gpa) };
    }

    pub fn deinit(self: *Registry) void {
        var it = self.entries.iterator();
        while (it.next()) |e| {
            self.gpa.free(e.key_ptr.*);
            self.gpa.free(e.value_ptr.version);
        }
        self.entries.deinit();
    }

    /// Return the cached availability of `bin`, or run a fresh probe if the
    /// cache is missing or expired.
    pub fn probe(self: *Registry, bin: []const u8) !Availability {
        const now = std.time.milliTimestamp();
        if (self.entries.get(bin)) |a| {
            if (now - a.checked_at_ms < self.ttl_ms) return a;
        }

        const fresh = try runProbe(self.gpa, bin, now);
        try self.put(bin, fresh);
        return fresh;
    }

    fn put(self: *Registry, bin: []const u8, a: Availability) !void {
        if (self.entries.getEntry(bin)) |e| {
            self.gpa.free(e.value_ptr.version);
            e.value_ptr.* = a;
            return;
        }
        const key = try self.gpa.dupe(u8, bin);
        try self.entries.put(key, a);
    }
};

fn runProbe(gpa: std.mem.Allocator, bin: []const u8, now: i64) !Availability {
    const argv = [_][]const u8{ bin, "--version" };
    const result = std.process.Child.run(.{
        .allocator = gpa,
        .argv = &argv,
        .max_output_bytes = 4096,
    }) catch |err| switch (err) {
        error.FileNotFound => return .{
            .installed = false,
            .version = try gpa.dupe(u8, ""),
            .checked_at_ms = now,
        },
        else => return err,
    };
    defer gpa.free(result.stderr);

    const trimmed = std.mem.trim(u8, result.stdout, " \t\r\n");
    const owned = try gpa.dupe(u8, trimmed);
    gpa.free(result.stdout);

    const installed = switch (result.term) {
        .Exited => |code| code == 0,
        else => false,
    };

    return .{
        .installed = installed,
        .version = owned,
        .checked_at_ms = now,
    };
}

// ─── tests ────────────────────────────────────────────────────────────────

test "missing binary reports not-installed" {
    var reg = Registry.init(std.testing.allocator);
    defer reg.deinit();
    const a = try reg.probe("definitely-not-a-real-binary-xyz-zzz");
    try std.testing.expect(!a.installed);
}
