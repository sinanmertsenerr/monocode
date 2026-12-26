import { execFile } from "node:child_process";
import { mkdtemp, rm } from "node:fs/promises";
import { release, tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const run = promisify(execFile);
const sources = fileURLToPath(new URL("../crates/monocode-gpui/macos/", import.meta.url));

test("macOS wallpaper resolves only the active display and loops an imported movie silently", {
  skip: process.platform !== "darwin" || Number.parseInt(release(), 10) < 23,
}, async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "monocode-wallpaper-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const binary = join(dir, "WallpaperTests");
  const arch = process.arch === "arm64" ? "arm64" : "x86_64";
  await run("xcrun", [
    "swiftc", "-parse-as-library", "-O", "-swift-version", "6", "-warnings-as-errors",
    "-target", arch + "-apple-macosx14.0", "Wallpaper.swift", "WallpaperMedia.swift",
    "WallpaperView.swift", "WallpaperTimeline.swift", "tests/WallpaperTests.swift", "-o", binary,
  ], { cwd: sources, timeout: 120_000 });
  await run(binary, [], { timeout: 40_000 });
});
