#!/usr/bin/env node
"use strict";

const { spawnSync } = require("child_process");
const crypto = require("crypto");
const fs = require("fs");
const https = require("https");
const os = require("os");
const path = require("path");

const pkg = require("../package.json");
const VERSION = pkg.version;
const DEFAULT_RELEASE_REPO = "ravidsrk/open-fleet";
// No download waits, or grows in memory, without a bound (AR-97, #811).
const IDLE_TIMEOUT_MS = 30 * 1000;
const DOWNLOAD_TIMEOUT_MS = 300 * 1000;
const MAX_DOWNLOAD_BYTES = 256 * 1024 * 1024;

const PLATFORM_MAP = {
  "darwin-arm64": { pkg: "@open-fleet/cli-darwin-arm64", asset: "open-fleet-darwin-arm64", bin: "open-fleet" },
  "darwin-x64": { pkg: "@open-fleet/cli-darwin-x64", asset: "open-fleet-darwin-x64", bin: "open-fleet" },
  "linux-arm64": { pkg: "@open-fleet/cli-linux-arm64", asset: "open-fleet-linux-arm64", bin: "open-fleet" },
  "linux-x64": { pkg: "@open-fleet/cli-linux-x64", asset: "open-fleet-linux-x64", bin: "open-fleet" },
  "win32-x64": { pkg: "@open-fleet/cli-windows-x64", asset: "open-fleet-windows-x64.exe", bin: "open-fleet.exe" },
};

function platformKey() {
  return `${process.platform}-${process.arch}`;
}

function isExecutable(filePath) {
  try {
    fs.accessSync(filePath, fs.constants.X_OK);
    return fs.statSync(filePath).isFile();
  } catch {
    return false;
  }
}

function releaseSource() {
  const customUrl = (process.env.OPEN_FLEET_RELEASE_URL || "").trim();
  const repoSlug = (process.env.OPEN_FLEET_RELEASE_REPO || "").trim() || DEFAULT_RELEASE_REPO;
  const baseUrl =
    customUrl || `https://github.com/${repoSlug}/releases/download/engine-v${VERSION}`;
  const isCustom = Boolean(customUrl) || repoSlug !== DEFAULT_RELEASE_REPO;
  const cacheKey = isCustom
    ? `${VERSION}-custom-${crypto.createHash("sha256").update(baseUrl).digest("hex").slice(0, 12)}`
    : VERSION;
  return { baseUrl, cacheKey };
}

function resolveCacheBase() {
  const explicit = (process.env.OPEN_FLEET_CACHE_DIR || "").trim();
  if (explicit) {
    return explicit;
  }
  const home = os.homedir();
  if (!home) {
    throw new Error("HOME is unset and OPEN_FLEET_CACHE_DIR is not specified");
  }
  return path.join(home, ".open-fleet", "bin");
}

function resolveInstalledBinary(entry) {
  if (process.env.OPEN_FLEET_BIN && isExecutable(process.env.OPEN_FLEET_BIN)) {
    return process.env.OPEN_FLEET_BIN;
  }

  // 1. Optional platform npm package
  if (entry) {
    try {
      const pkgJsonPath = require.resolve(`${entry.pkg}/package.json`);
      const candidate = path.join(path.dirname(pkgJsonPath), "bin", entry.bin);
      if (isExecutable(candidate)) {
        return candidate;
      }
    } catch {
      // Optional dependency not installed; fall through to local/cache lookup.
    }
  }

  // 2. Local workspace build (useful in checkouts)
  const localName = process.platform === "win32" ? "open-fleet.exe" : "open-fleet";
  const localRelease = path.resolve(__dirname, "..", "..", "target", "release", localName);
  if (isExecutable(localRelease)) {
    return localRelease;
  }

  // 3. Cached release binary (isolated by custom release URL/repo)
  try {
    const { cacheKey } = releaseSource();
    const cacheBase = resolveCacheBase();
    const cached = path.join(cacheBase, cacheKey, localName);
    if (isExecutable(cached)) {
      return cached;
    }
  } catch {
    // Cache base unavailable; fetchAndCache will surface the error.
  }

  return null;
}

function parseHttpsUrl(rawUrl, context) {
  let parsed;
  try {
    parsed = new URL(rawUrl);
  } catch {
    throw new Error(`invalid ${context} URL: ${rawUrl}`);
  }
  if (parsed.protocol !== "https:") {
    throw new Error(`refusing non-HTTPS ${context} URL: ${parsed.toString()}`);
  }
  return parsed;
}

function downloadBuffer(rawUrl, redirectsLeft = 5) {
  return new Promise((resolve, reject) => {
    let parsed;
    try {
      parsed = parseHttpsUrl(rawUrl, "download");
    } catch (err) {
      reject(err);
      return;
    }
    const stop = (why) => {
      reject(new Error(`${why} fetching ${parsed.toString()}`));
      req.destroy();
    };
    const deadline = setTimeout(
      () => stop(`no complete answer within ${DOWNLOAD_TIMEOUT_MS / 1000} s`),
      DOWNLOAD_TIMEOUT_MS
    );
    const done = (settle) => (value) => {
      clearTimeout(deadline);
      settle(value);
    };
    resolve = done(resolve);
    reject = done(reject);
    const options = {
      headers: { "User-Agent": `open-fleet-cli/${VERSION}` },
      timeout: IDLE_TIMEOUT_MS,
    };
    const req = https
      .get(parsed, options, (res) => {
        if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location) {
          if (redirectsLeft <= 0) {
            res.resume();
            reject(new Error(`too many redirects fetching ${parsed.toString()}`));
            return;
          }
          res.resume();
          let nextUrl;
          try {
            const resolved = new URL(res.headers.location, parsed);
            nextUrl = parseHttpsUrl(resolved.toString(), "redirect").toString();
          } catch (err) {
            reject(err);
            return;
          }
          resolve(downloadBuffer(nextUrl, redirectsLeft - 1));
          return;
        }
        if (res.statusCode !== 200) {
          res.resume();
          reject(new Error(`HTTP ${res.statusCode} fetching ${parsed.toString()}`));
          return;
        }
        const chunks = [];
        let size = 0;
        res.on("data", (c) => {
          size += c.length;
          if (size > MAX_DOWNLOAD_BYTES) {
            stop(`more than ${MAX_DOWNLOAD_BYTES} bytes`);
            return;
          }
          chunks.push(c);
        });
        res.on("end", () => resolve(Buffer.concat(chunks)));
        res.on("error", reject);
      })
      .on("timeout", () => stop(`nothing received for ${IDLE_TIMEOUT_MS / 1000} s`))
      .on("error", reject);
  });
}

async function fetchAndCache(entry) {
  const { baseUrl, cacheKey } = releaseSource();
  parseHttpsUrl(baseUrl, "release base");
  const binBuf = await downloadBuffer(`${baseUrl}/${entry.asset}`);
  const shaBuf = await downloadBuffer(`${baseUrl}/${entry.asset}.sha256`);

  const expected = shaBuf.toString("utf8").trim().split(/\s+/)[0].toLowerCase();
  const actual = crypto.createHash("sha256").update(binBuf).digest("hex").toLowerCase();
  if (!expected || expected !== actual) {
    throw new Error(
      `SHA-256 verification failed for ${entry.asset} (expected ${expected || "<empty>"}, got ${actual})`
    );
  }

  const cacheBase = resolveCacheBase();
  const cacheDir = path.join(cacheBase, cacheKey);
  fs.mkdirSync(cacheDir, { recursive: true });
  const target = path.join(cacheDir, entry.bin);
  const nonce = crypto.randomBytes(8).toString("hex");
  const tmp = path.join(cacheDir, `.${entry.bin}.tmp.${process.pid}.${nonce}`);
  let promoted = false;
  try {
    fs.writeFileSync(tmp, binBuf, { mode: 0o755, flag: "wx" });
    fs.renameSync(tmp, target);
    promoted = true;
  } finally {
    if (!promoted) {
      fs.rmSync(tmp, { force: true });
    }
  }
  return target;
}

function runBinary(binPath, args) {
  const res = spawnSync(binPath, args, { stdio: "inherit" });
  if (res.error) {
    process.stderr.write(`open-fleet: failed to exec ${binPath}: ${res.error.message}\n`);
    process.exit(2);
  }
  if (res.status === null) {
    // Ended by a signal: it reached no verdict, and 1 would name one (AR-91, #811).
    process.stderr.write(`open-fleet: ${binPath} was ended by ${res.signal} before it finished\n`);
    process.exit(2);
  }
  process.exit(res.status);
}

async function main() {
  const key = platformKey();
  const entry = PLATFORM_MAP[key];
  const existing = resolveInstalledBinary(entry);
  if (existing) {
    runBinary(existing, process.argv.slice(2));
    return;
  }

  if (!entry) {
    process.stderr.write(
      `open-fleet: unsupported platform '${key}'; build from source with 'cargo build --release -p of-cli'\n`
    );
    process.exit(2);
  }

  try {
    const fetched = await fetchAndCache(entry);
    runBinary(fetched, process.argv.slice(2));
  } catch (err) {
    process.stderr.write(`open-fleet: ${err.message}\n`);
    process.exit(2);
  }
}

main();
