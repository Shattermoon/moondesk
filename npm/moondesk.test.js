const assert = require("node:assert/strict");
const { EventEmitter } = require("node:events");
const { spawn } = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");

const {
  SUPPORTED_NODE_RANGE,
  cleanManagedUpdateEnv,
  isSupportedNodeVersion,
  orchestrate,
  runNative,
} = require("./moondesk");
const { UNSUPPORTED_RUNTIME_ERROR_CODE } = require("./install-binary");
const { UPDATE_EXIT_CODE, changelogNoticePath, currentVersion } = require("./update-manager");

function tempDir() {
  return fs.mkdtempSync(path.join(os.tmpdir(), "moondesk-wrapper-test-"));
}

function nextVersion() {
  const [major, minor, patch] = currentVersion.split(".").map(Number);
  return `${major}.${minor}.${patch + 1}`;
}

function quietLogger() {
  return { log() {}, warn() {}, error() {} };
}

function orchestrateWithoutRefresh(options) {
  return orchestrate({
    refreshUpdateRequestToLatestImpl: async (request) => request,
    ...options,
  });
}

test("package exposes one MoonDesk CLI and keeps browser as a subcommand", () => {
  const pkg = require("../package.json");
  assert.deepEqual(pkg.bin, { moondesk: "npm/moondesk.js" });
  assert.equal(pkg.files.includes("npm/moondesk-browser.js"), false);
  assert.equal(pkg.files.includes("skills/browser/SKILL.md"), true);
});

test("supported Node runtime matches the npm bootstrap contract", () => {
  const pkg = require("../package.json");
  assert.equal(SUPPORTED_NODE_RANGE, "^20.19.0 || ^22.12.0 || >=23");
  assert.equal(pkg.engines.node, SUPPORTED_NODE_RANGE);
  for (const version of ["20.19.0", "20.99.1", "22.12.0", "22.99.0", "23.0.0", "24.20.0"]) {
    assert.equal(isSupportedNodeVersion(version), true, `expected ${version} to be supported`);
  }
  for (const version of ["18.20.8", "20.18.9", "21.7.3", "22.0.0", "22.11.9", "24.0.0-rc.1", "not-a-version"]) {
    assert.equal(isSupportedNodeVersion(version), false, `expected ${version} to be rejected`);
  }
});

test("unsupported Node exits before MoonDesk performs startup side effects", async () => {
  const errors = [];
  let touchedStartup = false;
  const result = await orchestrate({
    nodeVersion: "22.11.0",
    logger: { log() {}, warn() {}, error(message) { errors.push(message); } },
    createUpdateStatePathImpl: () => {
      touchedStartup = true;
      throw new Error("must not run");
    },
  });
  assert.deepEqual(result, { code: 1, signal: null });
  assert.equal(touchedStartup, false);
  assert.equal(errors.length, 1);
  assert.match(errors[0], /\^20\.19\.0 \|\| \^22\.12\.0 \|\| >=23/);
  assert.match(errors[0], /22\.11\.0/);
});

test("unsupported native runtime reports compatibility without misleading network advice", async () => {
  const dir = tempDir();
  const errors = [];
  try {
    const result = await orchestrate({
      logger: { log() {}, warn() {}, error(message) { errors.push(message); } },
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      startUpdateMonitorImpl: () => () => {},
      ensureBinaryImpl: async () => {
        const error = new Error("MoonDesk prebuilt Linux binaries require glibc 2.34 or newer");
        error.code = UNSUPPORTED_RUNTIME_ERROR_CODE;
        throw error;
      },
    });

    assert.deepEqual(result, { code: 1, signal: null });
    assert.equal(errors.length, 1);
    assert.match(errors[0], /require glibc 2\.34 or newer/);
    assert.doesNotMatch(errors[0], /network/i);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("browser subcommand arguments are forwarded unchanged to native MoonDesk", async () => {
  const child = new EventEmitter();
  const expected = ["browser", "emulate", "--viewport=390x844x1,mobile,touch"];
  const running = runNative("/fake/moondesk", expected, {
    signalTarget: new EventEmitter(),
    spawnImpl: (binary, args) => {
      assert.equal(binary, "/fake/moondesk");
      assert.deepEqual(args, expected);
      return child;
    },
  });
  child.emit("exit", 0, null);
  assert.deepEqual(await running, { code: 0, signal: null });
});

test("native launch keeps the npm wrapper alive across parent SIGINT until the child exits", async () => {
  const child = new EventEmitter();
  const signalTarget = new EventEmitter();
  let settled = false;
  const running = runNative("/fake/moondesk", [], {
    signalTarget,
    spawnImpl: () => child,
  }).then((result) => {
    settled = true;
    return result;
  });

  assert.equal(signalTarget.listenerCount("SIGINT"), 1);
  signalTarget.emit("SIGINT");
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(settled, false, "parent SIGINT must not terminate the wrapper while native MoonDesk owns shutdown");

  child.emit("exit", 0, null);
  assert.deepEqual(await running, { code: 0, signal: null });
  assert.equal(signalTarget.listenerCount("SIGINT"), 0, "SIGINT listener must be removed after native exit");
});

test("native launch removes the parent SIGINT listener when spawn fails", async () => {
  const child = new EventEmitter();
  const signalTarget = new EventEmitter();
  const running = runNative("/fake/moondesk", [], {
    signalTarget,
    spawnImpl: () => child,
  });

  assert.equal(signalTarget.listenerCount("SIGINT"), 1);
  child.emit("error", new Error("spawn failed"));
  await assert.rejects(running, /spawn failed/);
  assert.equal(signalTarget.listenerCount("SIGINT"), 0);
});

test("Unix native termination forwards the first signal once and waits for cleanup", async () => {
  for (const firstSignal of ["SIGTERM", "SIGHUP"]) {
    const child = new EventEmitter();
    const signals = [];
    child.kill = (signal) => { signals.push(signal); return true; };
    const signalTarget = new EventEmitter();
    let settled = false;
    const running = runNative("/fake/moondesk", [], {
      platform: "darwin",
      signalTarget,
      spawnImpl: () => child,
    }).then((result) => { settled = true; return result; });
    signalTarget.emit(firstSignal);
    signalTarget.emit("SIGTERM");
    signalTarget.emit("SIGHUP");
    await new Promise((resolve) => setImmediate(resolve));
    assert.deepEqual(signals, [firstSignal], "repeated requests must not interrupt native cleanup");
    assert.equal(settled, false);
    child.emit("exit", 0, null);
    assert.deepEqual(await running, { code: 0, signal: null, terminationSignal: firstSignal });
    for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) assert.equal(signalTarget.listenerCount(signal), 0);
  }
});

test("Unix termination listeners are removed on a native spawn error", async () => {
  const child = new EventEmitter();
  const signalTarget = new EventEmitter();
  const running = runNative("/fake/moondesk", [], {
    platform: "darwin", signalTarget, spawnImpl: () => child,
  });
  child.emit("error", new Error("spawn failed"));
  await assert.rejects(running, /spawn failed/);
  for (const signal of ["SIGINT", "SIGTERM", "SIGHUP"]) assert.equal(signalTarget.listenerCount(signal), 0);
});

test("termination prevents an update restart even if native exited with the update code", async () => {
  const dir = tempDir();
  const requestPath = path.join(dir, "request.json");
  fs.writeFileSync(requestPath, "{}");
  let monitorStopped = false;
  try {
    const result = await orchestrate({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: requestPath,
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => { monitorStopped = true; },
      runNativeImpl: async () => ({ code: UPDATE_EXIT_CODE, signal: null, terminationSignal: "SIGTERM" }),
      readUpdateRequestImpl: () => { throw new Error("termination must not enter updater"); },
      installExactVersionImpl: async () => { throw new Error("termination must not install"); },
      restartUpdatedWrapperImpl: async () => { throw new Error("termination must not restart"); },
    });
    assert.deepEqual(result, { code: 0, signal: null });
    assert.equal(monitorStopped, true);
    assert.equal(fs.existsSync(requestPath), false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("Unix launcher TERM and HUP wait for owned native and worker cleanup", {
  skip: process.platform === "win32",
  timeout: 60_000,
}, async (t) => {
  for (const signal of ["SIGTERM", "SIGHUP"]) {
    const dir = tempDir();
    const gate = path.join(dir, "finish-cleanup");
    const workerPath = path.join(dir, "worker-日本語.js");
    const nativePath = path.join(dir, "native-λ.js");
    const launcherPath = path.join(dir, "launcher.js");
    fs.writeFileSync(workerPath, [
      'const fs = require("node:fs");',
      'const keepAlive = setInterval(() => {}, 1000);',
      'process.once("SIGTERM", () => {',
      '  process.stdout.write(JSON.stringify({kind:"cleanup-pending"}) + "\\n");',
      '  const cleanup = setInterval(() => {',
      '    if (!fs.existsSync(process.argv[2])) return;',
      '    clearInterval(cleanup); clearInterval(keepAlive);',
      '    process.stdout.write(JSON.stringify({kind:"worker-cleaned"}) + "\\n", () => process.exit(0));',
      '  }, 10);',
      '});',
      'process.send("ready");',
    ].join("\n"));
    fs.writeFileSync(nativePath, [
      'const { spawn } = require("node:child_process");',
      'const worker = spawn(process.execPath, [process.argv[2], process.argv[3]], {stdio:["ignore","inherit","inherit","ipc"]});',
      'let stopping = false;',
      'for (const signal of ["SIGTERM","SIGHUP"]) process.on(signal, () => {',
      '  if (stopping) return; stopping = true;',
      '  process.stdout.write(JSON.stringify({kind:"native-signal",signal}) + "\\n");',
      '  worker.kill("SIGTERM");',
      '});',
      'worker.once("message", () => process.stdout.write(JSON.stringify({kind:"ready",native:process.pid,worker:worker.pid}) + "\\n"));',
      'worker.once("close", (code) => process.stdout.write(JSON.stringify({kind:"native-cleaned"}) + "\\n", () => process.exit(code || 0)));',
    ].join("\n"));
    fs.writeFileSync(launcherPath, [
      `const { runNative } = require(${JSON.stringify(path.join(__dirname, "moondesk.js"))});`,
      'runNative(process.execPath, process.argv.slice(2)).then(result => {',
      '  process.stdout.write(JSON.stringify({kind:"launcher-cleaned",result}) + "\\n");',
      '  process.exitCode = result.code;',
      '}).catch(error => { console.error(error); process.exitCode = 1; });',
    ].join("\n"));

    // This new group contains only this disposable fixture family. All normal
    // signals go to the launcher PID; failure cleanup targets only its own group.
    const launcher = spawn(process.execPath, [launcherPath, nativePath, workerPath, gate], {
      detached: true,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let output = "", buffered = "", closed = false;
    const records = [];
    const seen = new Map();
    const waiting = new Map();
    const observe = (kind) => seen.has(kind) ? Promise.resolve(seen.get(kind)) :
      new Promise((resolve, reject) => { waiting.set(kind, {resolve, reject}); });
    const rejectWaiting = (error) => {
      for (const pending of waiting.values()) pending.reject(error);
      waiting.clear();
    };
    launcher.stdout.on("data", (chunk) => {
      output += chunk;
      buffered += chunk;
      let newline;
      while ((newline = buffered.indexOf("\n")) >= 0) {
        const line = buffered.slice(0, newline);
        buffered = buffered.slice(newline + 1);
        let message;
        try { message = JSON.parse(line); } catch { continue; }
        records.push(message);
        seen.set(message.kind, message);
        waiting.get(message.kind)?.resolve(message);
        waiting.delete(message.kind);
      }
    });
    launcher.stderr.on("data", (chunk) => { output += chunk; });
    const completed = new Promise((resolve, reject) => {
      launcher.once("error", (error) => { rejectWaiting(error); reject(error); });
      launcher.once("close", (code, childSignal) => {
        closed = true;
        rejectWaiting(new Error(`fixture closed before its expected event: ${output}`));
        resolve({code, signal:childSignal});
      });
    });
    completed.catch(() => {});
    const bounded = async (promise, label, timeout = 15_000) => {
      let timer;
      try {
        return await Promise.race([promise, new Promise((_, reject) => {
          timer = setTimeout(() => reject(new Error(`${label}: ${output}`)), timeout);
        })]);
      } finally { clearTimeout(timer); }
    };
    let bodyFailed = false;
    try {
      const ready = await bounded(observe("ready"), "fixture readiness timed out");
      assert.ok(launcher.pid > 0);
      process.kill(launcher.pid, signal);
      await bounded(observe("cleanup-pending"), "termination did not reach owned worker");
      assert.equal(launcher.exitCode, null, "wrapper exited before native cleanup completed");
      assert.equal(launcher.signalCode, null);
      fs.writeFileSync(gate, "finish");
      assert.deepEqual(await bounded(completed, "fixture cleanup timed out"), {code:0, signal:null});
      assert.deepEqual(records.filter(record => record.kind.endsWith("-cleaned")).map(record => record.kind),
        ["worker-cleaned", "native-cleaned", "launcher-cleaned"]);
      assert.equal(seen.get("native-signal").signal, signal);
      assert.equal(seen.get("launcher-cleaned").result.terminationSignal, signal);
      for (const pid of [ready.native, ready.worker]) {
        assert.throws(() => process.kill(pid, 0), error => error.code === "ESRCH",
          "owned descendant must be reaped before launcher completes");
      }
    } catch (error) {
      bodyFailed = true;
      throw error;
    } finally {
      const cleanupErrors = [];
      try {
        if (!closed && launcher.pid > 0) {
          try { process.kill(-launcher.pid, "SIGKILL"); } catch (error) {
            if (error.code !== "ESRCH") cleanupErrors.push(error);
          }
          await bounded(completed, "fixture emergency cleanup timed out", 2000);
        }
      } catch (error) {
        cleanupErrors.push(error);
      } finally {
        try { fs.rmSync(dir, {recursive:true, force:true}); } catch (error) {
          cleanupErrors.push(error);
        }
      }
      for (const error of cleanupErrors) {
        t.diagnostic(`Signal fixture cleanup (${signal}): ${error.stack || error.message || String(error)}`);
      }
      if (!bodyFailed && cleanupErrors.length) {
        throw new AggregateError(cleanupErrors, "Signal fixture cleanup failed");
      }
    }
  }
});

test("managed update environment variables never leak into npm or the restarted wrapper", () => {
  assert.deepEqual(
    cleanManagedUpdateEnv({
      PATH: "/bin",
      HOME: "shell-home",
      USERPROFILE: "user-profile",
      HOMEDRIVE: "home-drive",
      HOMEPATH: "home-path",
      MOONDESK_NPM_MANAGED: "stale",
      MOONDESK_UPDATE_REQUEST_PATH: "stale-request",
      MOONDESK_UPDATE_STATE_PATH: "stale-state",
      MOONDESK_CHANGELOG_NOTICE_PATH: "stale-changelog",
    }),
    {
      PATH: "/bin",
      HOME: "shell-home",
      USERPROFILE: "user-profile",
      HOMEDRIVE: "home-drive",
      HOMEPATH: "home-path",
    },
  );
});

test("startup repaints native binary download progress without contaminating stdout", async () => {
  const dir = tempDir();
  const stdoutLogs = [];
  const progressWrites = [];
  try {
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: {
        log(message) {
          stdoutLogs.push(message);
        },
        warn() {},
        error() {},
      },
      progressWriter: {
        isTTY: true,
        write(chunk) {
          progressWrites.push(chunk);
        },
      },
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async ({ onDownloadProgress }) => {
        const totalBytes = 8 * 1024 * 1024;
        onDownloadProgress({ downloadedBytes: 0, totalBytes });
        onDownloadProgress({ downloadedBytes: totalBytes / 2, totalBytes });
        onDownloadProgress({ downloadedBytes: totalBytes, totalBytes, done: true });
        return "/fake/moondesk";
      },
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: 0, signal: null }),
    });

    assert.deepEqual(result, { code: 0, signal: null });
    assert.deepEqual(stdoutLogs, []);
    assert.equal(progressWrites[0], "\rMoonDesk [░░░░░░░░░░]   0%  0.0 MiB / 8.0 MiB");
    assert.equal(progressWrites[1], "\rMoonDesk [█████░░░░░]  50%  4.0 MiB / 8.0 MiB");
    assert.equal(progressWrites[2], "\rMoonDesk [██████████] 100%  8.0 MiB / 8.0 MiB\n");
    assert.equal(progressWrites.join("").split("\n").length, 2);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("normal native exit leaves npm untouched and stops the update monitor", async () => {
  const dir = tempDir();
  const requestPath = path.join(dir, "request.json");
  const sequence = [];
  try {
    const result = await orchestrateWithoutRefresh({
      args: ["--example"],
      cwd: dir,
      env: { PATH: "/bin" },
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: requestPath,
      ensureBinaryImpl: async () => {
        sequence.push("ensure");
        return "/fake/moondesk";
      },
      cleanupOldBinaryVersionsImpl: () => sequence.push("cleanup"),
      cleanupOldUpdateVersionsImpl: () => sequence.push("update-cleanup"),
      startUpdateMonitorImpl: () => {
        sequence.push("monitor-start");
        return () => sequence.push("monitor-stop");
      },
      runNativeImpl: async (_binary, args, options) => {
        sequence.push("native");
        assert.deepEqual(args, ["--example"]);
        assert.equal(options.cwd, dir);
        assert.equal(options.env.MOONDESK_NPM_MANAGED, "1");
        assert.equal(options.env.MOONDESK_UPDATE_REQUEST_PATH, requestPath);
        return { code: 0, signal: null };
      },
      readUpdateRequestImpl: () => {
        throw new Error("normal exit must not consume an update request");
      },
      installExactVersionImpl: async () => {
        throw new Error("normal exit must not update npm");
      },
    });

    assert.deepEqual(result, { code: 0, signal: null });
    assert.deepEqual(sequence, ["monitor-start", "ensure", "cleanup", "update-cleanup", "native", "monitor-stop"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("validated update exit installs the exact version, verifies it, and restarts in place", async () => {
  const dir = tempDir();
  const targetVersion = nextVersion();
  const requestPath = path.join(dir, "request.json");
  const statePath = path.join(dir, "state.json");
  const sequence = [];
  const baseEnv = {
    PATH: "/bin",
    KEEP_ME: "yes",
    HOME: "shell-home",
    USERPROFILE: "user-profile",
    HOMEDRIVE: "home-drive",
    HOMEPATH: "home-path",
    MOONDESK_NPM_MANAGED: "stale",
    MOONDESK_UPDATE_REQUEST_PATH: "stale-request",
    MOONDESK_UPDATE_STATE_PATH: "stale-state",
  };
  try {
    const result = await orchestrateWithoutRefresh({
      args: ["arg-one"],
      cwd: dir,
      env: baseEnv,
      wrapperPath: "/global/node_modules/moondesk/npm/moondesk.js",
      logger: quietLogger(),
      updateStatePath: statePath,
      updateRequestPath: requestPath,
      ensureBinaryImpl: async () => {
        sequence.push("ensure");
        return "/cache/moondesk";
      },
      cleanupOldBinaryVersionsImpl: () => sequence.push("cleanup"),
      cleanupOldUpdateVersionsImpl: () => sequence.push("update-cleanup"),
      startUpdateMonitorImpl: (options) => {
        sequence.push("monitor-start");
        assert.equal(options.statePath, statePath);
        return () => sequence.push("monitor-stop");
      },
      runNativeImpl: async (_binary, args, options) => {
        sequence.push("native");
        assert.deepEqual(args, ["arg-one"]);
        assert.equal(options.cwd, dir);
        assert.equal(options.env.KEEP_ME, "yes");
        assert.equal(options.env.HOME, "shell-home");
        assert.equal(options.env.USERPROFILE, "user-profile");
        assert.equal(options.env.HOMEDRIVE, "home-drive");
        assert.equal(options.env.HOMEPATH, "home-path");
        assert.equal(options.env.MOONDESK_NPM_MANAGED, "1");
        assert.equal(options.env.MOONDESK_UPDATE_STATE_PATH, statePath);
        assert.equal(options.env.MOONDESK_UPDATE_REQUEST_PATH, requestPath);
        assert.equal(options.env.MOONDESK_CHANGELOG_NOTICE_PATH, changelogNoticePath());
        return { code: UPDATE_EXIT_CODE, signal: null };
      },
      readUpdateRequestImpl: (seenPath) => {
        sequence.push("request");
        assert.equal(seenPath, requestPath);
        return { schemaVersion: 1, currentVersion, targetVersion };
      },
      acquireUpdateLockImpl: async () => {
        sequence.push("lock");
        return () => sequence.push("unlock");
      },
      installedWrapperVersionImpl: () => currentVersion,
      installExactVersionImpl: async (version, options) => {
        sequence.push("install");
        assert.equal(version, targetVersion);
        assert.equal(options.cwd, dir);
        assert.equal(options.env.KEEP_ME, "yes");
        assert.equal(options.env.HOME, "shell-home");
        assert.equal(options.env.USERPROFILE, "user-profile");
        assert.equal(options.env.HOMEDRIVE, "home-drive");
        assert.equal(options.env.HOMEPATH, "home-path");
        assert.equal(options.env.MOONDESK_NPM_MANAGED, undefined);
        assert.equal(options.env.MOONDESK_UPDATE_REQUEST_PATH, undefined);
        assert.equal(options.env.MOONDESK_UPDATE_STATE_PATH, undefined);
      },
      verifyInstalledWrapperVersionImpl: (version) => {
        sequence.push("verify");
        assert.equal(version, targetVersion);
      },
      writePostUpdateNoticeImpl: (request, version, options) => {
        sequence.push("changelog");
        assert.equal(request.targetVersion, targetVersion);
        assert.equal(version, targetVersion);
        assert.equal(options, undefined);
      },
      restartUpdatedWrapperImpl: async (wrapperPath, args, options) => {
        sequence.push("restart");
        assert.equal(wrapperPath, "/global/node_modules/moondesk/npm/moondesk.js");
        assert.deepEqual(args, ["arg-one"]);
        assert.equal(options.cwd, dir);
        assert.equal(options.env.KEEP_ME, "yes");
        assert.equal(options.env.HOME, "shell-home");
        assert.equal(options.env.USERPROFILE, "user-profile");
        assert.equal(options.env.HOMEDRIVE, "home-drive");
        assert.equal(options.env.HOMEPATH, "home-path");
        assert.equal(options.env.MOONDESK_NPM_MANAGED, undefined);
        return { code: 0, signal: null };
      },
    });

    assert.deepEqual(result, { code: 0, signal: null });
    assert.deepEqual(sequence, [
      "monitor-start",
      "ensure",
      "cleanup",
      "update-cleanup",
      "native",
      "monitor-stop",
      "request",
      "lock",
      "install",
      "verify",
      "unlock",
      "changelog",
      "restart",
    ]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("a stale pending update jumps directly to a newer version before installing", async () => {
  const dir = tempDir();
  const staleTarget = nextVersion();
  const [major, minor, patch] = staleTarget.split(".").map(Number);
  const latestTarget = `${major}.${minor}.${patch + 1}`;
  const sequence = [];
  try {
    const result = await orchestrate({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: UPDATE_EXIT_CODE, signal: null }),
      readUpdateRequestImpl: () => ({
        schemaVersion: 1,
        currentVersion,
        targetVersion: staleTarget,
        releaseNotes: ["Cached intermediate release"],
        releaseUrl: `https://github.com/Shattermoon/moondesk/releases/tag/v${staleTarget}`,
      }),
      acquireUpdateLockImpl: async () => {
        sequence.push("lock");
        return () => sequence.push("unlock");
      },
      refreshUpdateRequestToLatestImpl: async (request) => {
        sequence.push("refresh");
        assert.equal(request.targetVersion, staleTarget);
        return {
          ...request,
          targetVersion: latestTarget,
          releaseNotes: [
            `v${latestTarget}: Newest release`,
            `v${staleTarget}: Intermediate release`,
          ],
          releaseUrl: `https://github.com/Shattermoon/moondesk/releases/tag/v${latestTarget}`,
        };
      },
      installedWrapperVersionImpl: () => currentVersion,
      installExactVersionImpl: async (version) => {
        sequence.push(`install:${version}`);
        assert.equal(version, latestTarget);
      },
      verifyInstalledWrapperVersionImpl: (version) => {
        sequence.push(`verify:${version}`);
        assert.equal(version, latestTarget);
      },
      writePostUpdateNoticeImpl: (request, version) => {
        sequence.push("notice");
        assert.equal(request.targetVersion, latestTarget);
        assert.equal(version, latestTarget);
        assert.deepEqual(request.releaseNotes, [
          `v${latestTarget}: Newest release`,
          `v${staleTarget}: Intermediate release`,
        ]);
      },
      restartUpdatedWrapperImpl: async () => {
        sequence.push("restart");
        return { code: 0, signal: null };
      },
    });

    assert.deepEqual(result, { code: 0, signal: null });
    assert.deepEqual(sequence, [
      "lock",
      "refresh",
      `install:${latestTarget}`,
      `verify:${latestTarget}`,
      "unlock",
      "notice",
      "restart",
    ]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("a failed last-second refresh still installs the validated cached target", async () => {
  const dir = tempDir();
  const targetVersion = nextVersion();
  const installed = [];
  try {
    const result = await orchestrate({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: UPDATE_EXIT_CODE, signal: null }),
      readUpdateRequestImpl: () => ({ schemaVersion: 1, currentVersion, targetVersion }),
      acquireUpdateLockImpl: async () => () => {},
      refreshUpdateRequestToLatestImpl: async () => {
        throw new Error("simulated registry outage");
      },
      installedWrapperVersionImpl: () => currentVersion,
      installExactVersionImpl: async (version) => installed.push(version),
      verifyInstalledWrapperVersionImpl: (version) => assert.equal(version, targetVersion),
      writePostUpdateNoticeImpl: () => {},
      restartUpdatedWrapperImpl: async () => ({ code: 0, signal: null }),
    });

    assert.deepEqual(result, { code: 0, signal: null });
    assert.deepEqual(installed, [targetVersion]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("post-update notice failure never blocks a successful restart", async () => {
  const dir = tempDir();
  const targetVersion = nextVersion();
  let restartCalled = false;
  try {
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: UPDATE_EXIT_CODE, signal: null }),
      readUpdateRequestImpl: () => ({ schemaVersion: 1, currentVersion, targetVersion }),
      acquireUpdateLockImpl: async () => () => {},
      installedWrapperVersionImpl: () => currentVersion,
      installExactVersionImpl: async () => {},
      verifyInstalledWrapperVersionImpl: () => {},
      writePostUpdateNoticeImpl: () => {
        throw new Error("simulated notice write failure");
      },
      restartUpdatedWrapperImpl: async () => {
        restartCalled = true;
        return { code: 0, signal: null };
      },
    });

    assert.deepEqual(result, { code: 0, signal: null });
    assert.equal(restartCalled, true);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("post-update notice is persisted before restart so manual relaunch can still show it", async () => {
  const dir = tempDir();
  const targetVersion = nextVersion();
  const sequence = [];
  try {
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: UPDATE_EXIT_CODE, signal: null }),
      readUpdateRequestImpl: () => ({
        schemaVersion: 1,
        currentVersion,
        targetVersion,
        releaseNotes: ["Persistent changelog"],
      }),
      acquireUpdateLockImpl: async () => () => {},
      installedWrapperVersionImpl: () => currentVersion,
      installExactVersionImpl: async () => {},
      verifyInstalledWrapperVersionImpl: () => {},
      writePostUpdateNoticeImpl: () => sequence.push("notice"),
      restartUpdatedWrapperImpl: async () => {
        sequence.push("restart");
        throw new Error("simulated restart failure");
      },
    });

    assert.deepEqual(result, { code: 1, signal: null });
    assert.deepEqual(sequence, ["notice", "restart"]);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("special exit without a valid request cannot trigger npm", async () => {
  const dir = tempDir();
  let installCalled = false;
  try {
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: UPDATE_EXIT_CODE, signal: null }),
      readUpdateRequestImpl: () => null,
      installExactVersionImpl: async () => {
        installCalled = true;
      },
    });
    assert.deepEqual(result, { code: 1, signal: null });
    assert.equal(installCalled, false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("failed npm update never restarts MoonDesk", async () => {
  const dir = tempDir();
  const targetVersion = nextVersion();
  let restartCalled = false;
  try {
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: UPDATE_EXIT_CODE, signal: null }),
      readUpdateRequestImpl: () => ({ schemaVersion: 1, currentVersion, targetVersion }),
      acquireUpdateLockImpl: async () => () => {},
      installedWrapperVersionImpl: () => currentVersion,
      installExactVersionImpl: async () => {
        throw new Error("simulated npm failure");
      },
      restartUpdatedWrapperImpl: async () => {
        restartCalled = true;
        return { code: 0, signal: null };
      },
    });
    assert.deepEqual(result, { code: 1, signal: null });
    assert.equal(restartCalled, false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("old-cache cleanup failure is non-fatal but native startup failure is fatal", async () => {
  const dir = tempDir();
  try {
    const normal = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state-a.json"),
      updateRequestPath: path.join(dir, "request-a.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {
        throw new Error("locked old cache");
      },
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: 0, signal: null }),
    });
    assert.deepEqual(normal, { code: 0, signal: null });

    let stopped = false;
    const failed = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state-b.json"),
      updateRequestPath: path.join(dir, "request-b.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {
        stopped = true;
      },
      runNativeImpl: async () => {
        throw new Error("spawn failed");
      },
    });
    assert.deepEqual(failed, { code: 1, signal: null });
    assert.equal(stopped, true);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("Windows quarantine between verification and spawn reports actionable security guidance", async () => {
  const dir = tempDir();
  const binaryPath = path.join(dir, "moondesk.exe");
  const errors = [];
  try {
    fs.writeFileSync(binaryPath, "verified-native-binary");
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      platform: "win32",
      logger: {
        log() {},
        warn() {},
        error(message) {
          errors.push(message);
        },
      },
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => binaryPath,
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => {
        fs.rmSync(binaryPath, { force: true });
        const error = new Error("spawn UNKNOWN");
        error.code = "UNKNOWN";
        throw error;
      },
    });

    assert.deepEqual(result, { code: 1, signal: null });
    const text = errors.join("\n");
    assert.match(text, /MoonDesk failed to start: spawn UNKNOWN/);
    assert.match(text, /native binary disappeared before Windows could launch it/);
    assert.match(text, /Windows Security or another antivirus may have quarantined/);
    assert.match(text, /Protection history/);
    assert.match(text, new RegExp(binaryPath.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("Windows ENOENT with an existing binary does not blame endpoint security", async () => {
  const dir = tempDir();
  const binaryPath = path.join(dir, "moondesk.exe");
  const errors = [];
  try {
    fs.writeFileSync(binaryPath, "verified-native-binary");
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      platform: "win32",
      logger: {
        log() {},
        warn() {},
        error(message) {
          errors.push(message);
        },
      },
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => binaryPath,
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => {
        const error = new Error("spawn ENOENT");
        error.code = "ENOENT";
        throw error;
      },
    });

    assert.deepEqual(result, { code: 1, signal: null });
    const text = errors.join("\n");
    assert.match(text, /MoonDesk failed to start: spawn ENOENT/);
    assert.doesNotMatch(text, /Windows Security|antivirus|endpoint security|Protection history/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("another process installing the requested version skips duplicate npm work and restarts", async () => {
  const dir = tempDir();
  const targetVersion = nextVersion();
  let installCalled = false;
  let restartCalled = false;
  try {
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: UPDATE_EXIT_CODE, signal: null }),
      readUpdateRequestImpl: () => ({ schemaVersion: 1, currentVersion, targetVersion }),
      acquireUpdateLockImpl: async () => () => {},
      installedWrapperVersionImpl: () => targetVersion,
      installExactVersionImpl: async () => {
        installCalled = true;
      },
      writePostUpdateNoticeImpl: () => {},
      restartUpdatedWrapperImpl: async () => {
        restartCalled = true;
        return { code: 0, signal: null };
      },
    });
    assert.deepEqual(result, { code: 0, signal: null });
    assert.equal(installCalled, false);
    assert.equal(restartCalled, true);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("a newer already-installed version is never downgraded by a stale updater", async () => {
  const dir = tempDir();
  const targetVersion = nextVersion();
  const [major, minor, patch] = targetVersion.split(".").map(Number);
  const newerVersion = `${major}.${minor}.${patch + 1}`;
  let installCalled = false;
  try {
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: UPDATE_EXIT_CODE, signal: null }),
      readUpdateRequestImpl: () => ({ schemaVersion: 1, currentVersion, targetVersion }),
      acquireUpdateLockImpl: async () => () => {},
      installedWrapperVersionImpl: () => newerVersion,
      installExactVersionImpl: async () => {
        installCalled = true;
      },
      restartUpdatedWrapperImpl: async () => ({ code: 0, signal: null }),
    });
    assert.deepEqual(result, { code: 0, signal: null });
    assert.equal(installCalled, false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("failure to acquire the npm update lock touches neither npm nor restart", async () => {
  const dir = tempDir();
  const targetVersion = nextVersion();
  let installCalled = false;
  let restartCalled = false;
  try {
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: quietLogger(),
      updateStatePath: path.join(dir, "state.json"),
      updateRequestPath: path.join(dir, "request.json"),
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => () => {},
      runNativeImpl: async () => ({ code: UPDATE_EXIT_CODE, signal: null }),
      readUpdateRequestImpl: () => ({ schemaVersion: 1, currentVersion, targetVersion }),
      acquireUpdateLockImpl: async () => {
        throw new Error("simulated lock timeout");
      },
      installExactVersionImpl: async () => {
        installCalled = true;
      },
      restartUpdatedWrapperImpl: async () => {
        restartCalled = true;
        return { code: 0, signal: null };
      },
    });
    assert.deepEqual(result, { code: 1, signal: null });
    assert.equal(installCalled, false);
    assert.equal(restartCalled, false);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});


test("self-update path failures disable updates without blocking MoonDesk startup", async () => {
  const dir = tempDir();
  const warnings = [];
  let monitorStarted = false;
  try {
    const result = await orchestrateWithoutRefresh({
      cwd: dir,
      logger: { log() {}, error() {}, warn(message) { warnings.push(message); } },
      createUpdateStatePathImpl: () => {
        const error = new Error("read-only home");
        error.code = "EROFS";
        throw error;
      },
      createUpdateRequestPathImpl: () => {
        throw new Error("request path should not be attempted after state path failure");
      },
      ensureBinaryImpl: async () => "/fake/moondesk",
      cleanupOldBinaryVersionsImpl: () => {},
      cleanupOldUpdateVersionsImpl: () => {},
      startUpdateMonitorImpl: () => {
        monitorStarted = true;
        return () => {};
      },
      runNativeImpl: async (_binary, _args, options) => {
        assert.equal(options.env.MOONDESK_NPM_MANAGED, undefined);
        assert.equal(options.env.MOONDESK_UPDATE_STATE_PATH, undefined);
        assert.equal(options.env.MOONDESK_UPDATE_REQUEST_PATH, undefined);
        assert.equal(options.env.MOONDESK_CHANGELOG_NOTICE_PATH, undefined);
        return { code: 0, signal: null };
      },
    });
    assert.deepEqual(result, { code: 0, signal: null });
    assert.equal(monitorStarted, false);
    assert.equal(warnings.length, 1);
    assert.match(warnings[0], /disabled in-app self-update/);
    assert.match(warnings[0], /read-only home/);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
