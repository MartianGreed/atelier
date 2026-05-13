//! Shared project/session working-directory helpers.
//!
//! Atelier stores the user-entered Project field in `Session.project_id`.
//! When that value looks like a path, agent backends and project-local
//! features should run from that directory. Plain project slugs such as
//! `scratch` keep the historical behavior and resolve to Atelier's current
//! process directory.

const std = @import("std");

pub fn looksLikePath(project_id: []const u8) bool {
    const path = std.mem.trim(u8, project_id, " \t\r\n");
    if (path.len == 0) return false;
    return std.mem.eql(u8, path, "~") or
        std.mem.eql(u8, path, ".") or
        std.mem.eql(u8, path, "..") or
        std.mem.startsWith(u8, path, "~/") or
        std.mem.startsWith(u8, path, "./") or
        std.mem.startsWith(u8, path, "../") or
        std.fs.path.isAbsolute(path) or
        std.mem.indexOfScalar(u8, path, '/') != null;
}

/// Resolve a session/project id into the working directory Atelier should use
/// for backend execution.
///
/// Path-like ids are expanded, made absolute, and verified to be directories.
/// Non-path slugs resolve to the current process cwd, preserving the old
/// behavior while still returning a concrete cwd for callers.
pub fn resolveProjectWorkingDir(a: std.mem.Allocator, io: std.Io, project_id: []const u8) ![]u8 {
    const path = std.mem.trim(u8, project_id, " \t\r\n");
    if (!looksLikePath(path)) return try currentPathOwned(a, io);

    const candidate = try absoluteProjectPath(a, io, path);
    defer a.free(candidate);
    return try canonicalExistingDir(a, io, candidate);
}

fn absoluteProjectPath(a: std.mem.Allocator, io: std.Io, path: []const u8) ![]u8 {
    if (std.mem.eql(u8, path, "~")) return try homeDir(a);
    if (std.mem.startsWith(u8, path, "~/")) {
        const home = try homeDir(a);
        defer a.free(home);
        return try std.fs.path.join(a, &.{ home, path[2..] });
    }
    if (std.fs.path.isAbsolute(path)) return try a.dupe(u8, path);

    const cwd = try currentPathOwned(a, io);
    defer a.free(cwd);
    return try std.fs.path.join(a, &.{ cwd, path });
}

fn currentPathOwned(a: std.mem.Allocator, io: std.Io) ![]u8 {
    const cwd_z = try std.process.currentPathAlloc(io, a);
    defer a.free(cwd_z);
    return try a.dupe(u8, cwd_z);
}

fn canonicalExistingDir(a: std.mem.Allocator, io: std.Io, absolute_path: []const u8) ![]u8 {
    var dir = try std.Io.Dir.openDirAbsolute(io, absolute_path, .{});
    defer dir.close(io);

    const real_z = std.Io.Dir.realPathFileAbsoluteAlloc(io, absolute_path, a) catch |err| switch (err) {
        error.OutOfMemory => return error.OutOfMemory,
        else => return try a.dupe(u8, absolute_path),
    };
    defer a.free(real_z);
    return try a.dupe(u8, real_z);
}

fn homeDir(a: std.mem.Allocator) ![]u8 {
    const home = if (std.c.getenv("HOME")) |h| std.mem.span(h) else return error.HomeUnavailable;
    if (home.len == 0) return error.HomeUnavailable;
    return try a.dupe(u8, home);
}

test "looksLikePath distinguishes paths from project slugs" {
    try std.testing.expect(!looksLikePath("scratch"));
    try std.testing.expect(!looksLikePath("dojo"));
    try std.testing.expect(looksLikePath("~"));
    try std.testing.expect(looksLikePath("~/workspace/atelier"));
    try std.testing.expect(looksLikePath("./atelier"));
    try std.testing.expect(looksLikePath("../atelier"));
    try std.testing.expect(looksLikePath("workspace/atelier"));
    try std.testing.expect(looksLikePath("/tmp/atelier"));
}

test "resolveProjectWorkingDir resolves slugs and path-like project ids" {
    const a = std.testing.allocator;
    const io = std.testing.io;

    const cwd = try currentPathOwned(a, io);
    defer a.free(cwd);

    const slug = try resolveProjectWorkingDir(a, io, "scratch");
    defer a.free(slug);
    try std.testing.expectEqualStrings(cwd, slug);

    const rel = try resolveProjectWorkingDir(a, io, "./src");
    defer a.free(rel);
    const expected_rel = try std.fs.path.join(a, &.{ cwd, "src" });
    defer a.free(expected_rel);
    const real_expected_rel = try canonicalExistingDir(a, io, expected_rel);
    defer a.free(real_expected_rel);
    try std.testing.expectEqualStrings(real_expected_rel, rel);

    const home_env = std.c.getenv("HOME") orelse return error.SkipZigTest;
    const home = std.mem.span(home_env);
    if (home.len == 0) return error.SkipZigTest;
    const tilde = try resolveProjectWorkingDir(a, io, "~");
    defer a.free(tilde);
    const real_home = try canonicalExistingDir(a, io, home);
    defer a.free(real_home);
    try std.testing.expectEqualStrings(real_home, tilde);
}

test "resolveProjectWorkingDir rejects missing path-like directories" {
    const a = std.testing.allocator;
    const io = std.testing.io;
    if (resolveProjectWorkingDir(a, io, "./.atelier-definitely-missing-dir-9f6adf")) |path| {
        defer a.free(path);
        return error.ExpectedMissingDirectoryError;
    } else |err| switch (err) {
        error.FileNotFound => {},
        else => return err,
    }
}
