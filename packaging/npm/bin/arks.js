#!/usr/bin/env node
"use strict";

const fs = require("node:fs");
const { spawnSync } = require("node:child_process");

const PLATFORM_MAP = {
  "linux:x64:glibc": { pkg: "@modootoday/arks-linux-x64-gnu", bin: "bin/arks" },
  "linux:x64:musl": { pkg: "@modootoday/arks-linux-x64-musl", bin: "bin/arks" },
  "linux:arm64:glibc": { pkg: "@modootoday/arks-linux-arm64-gnu", bin: "bin/arks" },
  "linux:arm64:musl": { pkg: "@modootoday/arks-linux-arm64-musl", bin: "bin/arks" },
  "darwin:x64": { pkg: "@modootoday/arks-darwin-x64", bin: "bin/arks" },
  "darwin:arm64": { pkg: "@modootoday/arks-darwin-arm64", bin: "bin/arks" },
  "win32:x64": { pkg: "@modootoday/arks-win32-x64", bin: "bin/arks.exe" },
  "win32:arm64": { pkg: "@modootoday/arks-win32-arm64", bin: "bin/arks.exe" },
};

function detectLinuxLibc() {
  try {
    const glibcVersion = process.report?.getReport?.()?.header?.glibcVersionRuntime;
    if (glibcVersion) {
      return "glibc";
    }
  } catch {
    // Fall through to ld-musl filesystem probe.
  }

  for (const dir of ["/lib", "/usr/lib"]) {
    try {
      if (!fs.existsSync(dir)) continue;
      const entries = fs.readdirSync(dir);
      if (entries.some((name) => name.startsWith("ld-musl-"))) {
        return "musl";
      }
    } catch {
      // Ignore unreadable directories during libc probe.
    }
  }

  return "glibc";
}

function resolveCandidates(platform, arch, libcOverride) {
  if (platform === "linux") {
    const libc = libcOverride || detectLinuxLibc();
    const primary = PLATFORM_MAP[`linux:${arch}:${libc}`];
    const muslFallback = PLATFORM_MAP[`linux:${arch}:musl`];
    const candidates = [];
    if (primary) candidates.push(primary);
    if (muslFallback && (!primary || muslFallback.pkg !== primary.pkg)) {
      candidates.push(muslFallback);
    }
    return candidates;
  }
  const entry = PLATFORM_MAP[`${platform}:${arch}`];
  return entry ? [entry] : [];
}

function run() {
  const candidates = resolveCandidates(process.platform, process.arch);

  if (candidates.length === 0) {
    console.error(
      `arks: unsupported platform ${process.platform}/${process.arch}. ` +
        `Prebuilt npm binaries are available for linux/{x64,arm64} (glibc/musl), ` +
        `darwin/{x64,arm64}, and win32/{x64,arm64}. ` +
        `Install from source via cargo or download a release binary from https://github.com/modootoday/arks/releases.`
    );
    process.exit(1);
  }

  let binPath = null;
  for (const entry of candidates) {
    try {
      binPath = require.resolve(`${entry.pkg}/${entry.bin}`);
      break;
    } catch {
      // Try next fallback candidate if present.
    }
  }

  if (!binPath) {
    const tried = candidates.map((c) => `"${c.pkg}"`).join(", ");
    console.error(
      `arks: none of the platform binary packages (${tried}) are installed. ` +
        `Reinstall without --omit=optional, or download from https://github.com/modootoday/arks/releases.`
    );
    process.exit(1);
  }

  const result = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });
  if (result.error) {
    console.error(`arks: failed to execute ${binPath}: ${result.error.message}`);
    process.exit(1);
  }
  if (result.signal) {
    process.kill(process.pid, result.signal);
  }
  process.exit(result.status ?? 1);
}

if (require.main === module) {
  run();
} else {
  module.exports = { PLATFORM_MAP, detectLinuxLibc, resolveCandidates };
}
