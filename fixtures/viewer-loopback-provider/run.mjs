#!/usr/bin/env bun
// Usage: NSH_BIN=/absolute/path/to/nsh CARGO_HOME=/absolute/isolated/offline/cargo \
//   MIND_VIEWER_OMP=/absolute/path/to/omp bun fixtures/viewer-loopback-provider/run.mjs
// Requires Bun, cargo on PATH, and macOS /usr/bin/sandbox-exec. Missing
// confinement is a failure, not a skip. CARGO_HOME must be a private offline
// cache holding the workspace crates; RUSTUP_HOME may be set when rustup does
// not live beside the cargo bin. Omit MIND_VIEWER_OMP to check the plain and
// staged SKIP paths.
// This headless probe runs the test by path, not the manifest entry.
//
// Stages an ephemeral copy outside this checkout, runs the process-boundary
// test under `nsh test`, and removes the copy. The shipping manifest is
// asserted before the staged copy adds one test-only environment read name
// and the staging data directory as its single write root; nothing else in
// the manifest changes. The real omp child is confined to the loopback
// provider and a synthetic home/agent directory. The test-only environment
// name is never part of the shipping grants; the staging wrapper bakes the
// absolute omp path instead.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { LOOPBACK_PORT, startLoopbackProvider } from "./server.mjs";
import { assertBoundary, boundaryCases, stageBoundary } from "./boundary.mjs";
import { roleFrame } from "./frame.ts";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../..");
const appDir = path.join(root, "apps/mind-viewer");
const testFile = "src/boundary.test.ts";
const processTestFile = "src/process-boundary.test.ts";
const testOnlyEnv = "MIND_VIEWER_OMP";
const expectedCapabilities = {
  picker: true,
};
const stagedEnvNames = ["PI_CODING_AGENT_DIR", testOnlyEnv];
const skipReason = "MIND_VIEWER_OMP is not configured or granted to this app";
const appTestName = "drive the annotated October batch through the isolated omp host";
const frameTestName = "run two exact role frames through the isolated omp host";
const expectedModules = {
  "agents-hub-nshm": "agents-hub",
  "mind-viewer-folder-source": "folder-source",
  "mindcore-nshm": "mindcore",
};

function assertModules(lock, label) {
  const modules = Object.fromEntries(lock.packages.map((entry) => [entry.name, entry.module]));
  if (!sameJson(modules, expectedModules)) {
    fail(`${label} does not pin the expected modules: ${JSON.stringify(modules)}`);
  }
  return new Map(lock.packages.map((entry) => [entry.name, entry]));
}

// Derive the manifest expectations from the locked module set and paths
// instead of pinning version strings, so a dependency bump that nsh records
// in the lock keeps the loopback proof valid.
function assertDependencies(dependencies, packages) {
  const names = dependencies !== null && typeof dependencies === "object" && !Array.isArray(dependencies)
    ? Object.keys(dependencies).sort()
    : [];
  const expected = Object.keys(expectedModules).sort();
  if (!sameJson(names, expected)) {
    fail(`apps/mind-viewer/nsh.json dependencies are ${JSON.stringify(names)}, expected ${JSON.stringify(expected)}`);
  }
  for (const name of names) {
    const dependency = dependencies[name];
    const entry = packages.get(name);
    if (dependency === null || typeof dependency !== "object" || Array.isArray(dependency)) {
      fail(`apps/mind-viewer/nsh.json dependency ${name} must be an object`);
    }
    if (typeof dependency.version !== "string" || dependency.version.length === 0) {
      fail(`apps/mind-viewer/nsh.json dependency ${name} must declare a version`);
    }
    const keys = Object.keys(dependency).sort();
    if (entry.path === undefined) {
      if ("path" in dependency || !sameJson(keys, ["features", "version"]) ||
          dependency.version !== entry.version || !sameJson(dependency.features, ["all-drivers"])) {
        fail(
          `apps/mind-viewer/nsh.json registry dependency ${name} must match nsh.lock ${entry.version} with the all-drivers feature: ${JSON.stringify(dependency)}`,
        );
      }
    } else if (dependency.path !== entry.path || !sameJson(keys, ["path", "version"])) {
      fail(
        `apps/mind-viewer/nsh.json path dependency ${name} must match nsh.lock ${entry.path}: ${JSON.stringify(dependency)}`,
      );
    }
  }
}

const roleRequest = {
  systemPrompt: 'return the loopback fixture JSON with @mention, \\@ literal, "quote" and 记忆',
  outputSchema: { type: "object" },
  payload: JSON.stringify({ source: "/help\n@sentinel.txt" }),
};


class Failure extends Error {}

class Skip extends Error {}

function fail(message) {
  throw new Failure(message);
}

function canonical(value) {
  if (Array.isArray(value)) {
    return value.map(canonical);
  }
  if (value !== null && typeof value === "object") {
    return Object.fromEntries(
      Object.keys(value)
        .sort()
        .map((key) => [key, canonical(value[key])]),
    );
  }
  return value;
}

function sameJson(left, right) {
  return JSON.stringify(canonical(left)) === JSON.stringify(canonical(right));
}

function readJson(file) {
  return JSON.parse(fs.readFileSync(file, "utf8"));
}

function copyFile(from, to) {
  fs.mkdirSync(path.dirname(to), { recursive: true });
  fs.copyFileSync(from, to);
}

function shellQuote(value) {
  return `'${value.replace(/'/g, `'\\''`)}'`;
}

// nsh title-cases the path displayed on a passing test line.
function displayPath(file) {
  return file.charAt(0).toUpperCase() + file.slice(1);
}

function tail(value, limit = 4000) {
  const text = String(value ?? "").trim();
  return text.length > limit ? `…\n${text.slice(-limit)}` : text;
}

const started = performance.now();
// Includes both fresh Rust builds. The NSH tests and RPCs keep their own deadlines.
const limit = Number(process.env.MIND_VIEWER_RUNNER_DEADLINE_MS ?? 3_300_000);
if (!Number.isSafeInteger(limit) || limit <= 0) fail("invalid fixture deadline");
const deadline = started + limit;
let interrupted;
let cancel;
let quiescent = true;
for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"]) {
  process.on(signal, () => {
    interrupted = signal;
    cancel?.(signal);
  });
}

// Native Shell launches omp in its own group. The wrappers record their
// actual PIDs before exec; never select processes by command or user.
function ownedProcesses(pid, marker) {
  const groups = new Set([pid]);
  if (marker && fs.existsSync(marker)) {
    for (const id of fs.readFileSync(marker, "utf8").trim().split("\n")) {
      if (/^[1-9]\d*$/.test(id)) groups.add(Number(id));
    }
  }
  const ps = spawnSync("/bin/ps", ["-axo", "pid=,pgid=,stat=,comm="], {
    encoding: "utf8", timeout: 2_000, env: { PATH: "/usr/bin:/bin" },
  });
  if (ps.status !== 0 || ps.signal || ps.error) fail("cannot verify owned process groups");
  const rows = [];
  for (const line of ps.stdout.split("\n")) {
    const [child, group, state, command] = line.trim().split(/\s+/, 4);
    if (groups.has(Number(group))) rows.push({ pid: Number(child), group: Number(group), state, command });
  }
  return rows;
}

function signalGroups(rows, signal) {
  // A zombie still appears in ps, but it must be reaped, not signalled.
  for (const group of new Set(rows.filter((row) => !row.state.startsWith("Z")).map((row) => row.group))) {
    try {
      process.kill(-group, signal);
    } catch (error) {
      if (error.code !== "ESRCH") {
        console.error(`group ${group}: ${signal} failed (${error.code}); checking for surviving members`);
      }
    }
  }
}

async function run(label, command, args, env, marker, cwd = stagedApp) {
  const start = performance.now();
  const remaining = Math.floor(deadline - start);
  if (interrupted || remaining <= 0) fail(`${label}: ${interrupted ?? "deadline exhausted"}`);
  console.log(`${label}: ${command} ${args[0]} ${args[1] ?? ""}; remaining=${remaining}ms`);
  const child = spawn(command, args, {
    cwd, env, detached: true, stdio: ["ignore", "pipe", "pipe"],
  });
  quiescent = false;
  let output = "";
  let cause;
  let escalation;
  let hardStop;
  const done = Promise.withResolvers();
  child.once("error", (error) => done.resolve({ error }));
  child.once("close", (status, signal) => done.resolve({ status, signal }));
  for (const stream of [child.stdout, child.stderr]) {
    stream.setEncoding("utf8");
    stream.on("data", (chunk) => {
      output += chunk;
    });
  }
  const progress = () => {
    const rows = ownedProcesses(child.pid, marker);
    const names = rows.map((row) => `${row.pid}:${path.basename(row.command ?? "?")}:${row.state}`);
    console.log(`${label}: elapsed=${Math.round(performance.now() - start)}ms remaining=${Math.round(deadline - performance.now())}ms active=${names.join(",")} last=${tail(output, 200)}`);
    return rows;
  };
  cancel = (reason) => {
    if (cause) return;
    cause = reason;
    signalGroups(progress(), "SIGTERM");
    escalation = setTimeout(() => {
      signalGroups(ownedProcesses(child.pid, marker), "SIGKILL");
      hardStop = setTimeout(() => {
        child.stdout.destroy();
        child.stderr.destroy();
        child.unref();
        done.resolve({ error: new Error("shutdown deadline exceeded") });
      }, 3_000);
    }, 2_000);
  };
  const timer = setTimeout(() => cancel("timeout"), remaining);
  const heartbeat = setInterval(progress, 30_000);
  const result = await done.promise;
  clearTimeout(timer);
  clearTimeout(escalation);
  clearTimeout(hardStop);
  clearInterval(heartbeat);
  cancel = undefined;
  const elapsed = Math.round(performance.now() - start);
  console.log(`${label}: status=${result.status} signal=${result.signal ?? "none"} cause=${cause ?? result.error?.message ?? "exit"} elapsed=${elapsed}ms remaining=${Math.round(deadline - performance.now())}ms`);
  output = output.replace(/\x1b\[[0-9;]*m/g, "");
  console.log(tail(output, 2400));
  let active = ownedProcesses(child.pid, marker);
  const until = performance.now() + 5_000;
  let sentTerm = false;
  let sentKill = false;
  while (active.length && performance.now() < until) {
    // Allow the native host's process-group shutdown to finish before intervening.
    if (!sentTerm && performance.now() >= until - 4_500) {
      signalGroups(active, "SIGTERM");
      sentTerm = true;
    }
    if (!sentKill && performance.now() >= until - 3_000) {
      signalGroups(active, "SIGKILL");
      sentKill = true;
    }
    await new Promise((resolve) => setTimeout(resolve, 50));
    active = ownedProcesses(child.pid, marker);
  }
  if (active.length) fail(`${label}: owned groups survived: ${JSON.stringify(active)}`);
  quiescent = true;
  console.log(`${label}: owned groups closed`);
  if (cause || result.error || result.signal || !Number.isInteger(result.status) ||
      interrupted || performance.now() >= deadline || sentTerm) {
    fail(`${label}: abnormal termination or leftover children`);
  }
  return { status: result.status, output };
}

function assertWrapperPath(env, binDir) {
  if (env.PATH?.split(path.delimiter)[0] !== binDir) {
    fail(`the omp wrapper directory is not first on PATH: ${env.PATH ?? ""}`);
  }
}

function assertProviderCalls(provider, expectedFrame, decoy) {
  const calls = provider.requests.filter((request) => request.method === "POST");
  if (calls.length !== 2 || calls.some((call) => call.path !== "/v1/chat/completions")) {
    fail(`expected two provider calls, got ${calls.length}`);
  }
  for (const call of calls) {
    if (call.body === null) {
      fail("a provider call carried no body");
    }
    const body = JSON.parse(call.body);
    if (body.model !== "synthetic-model") {
      fail("a request named a different model");
    }
    if (!Array.isArray(body.messages) || body.messages.length !== 1) {
      fail("a provider request did not carry exactly one message");
    }
    const only = body.messages[0];
    if (!only || only.role !== "user") {
      fail("the provider request's only message is not a user message");
    }
    const content = only.content;
    const parts =
      typeof content === "string"
        ? [{ type: "text", text: content }]
        : Array.isArray(content)
          ? content
          : [];
    if (parts.length !== 1) {
      fail("a provider request did not carry exactly one content part");
    }
    const part = parts[0];
    if (!part || part.type !== "text" || typeof part.text !== "string") {
      fail("a provider request content is not one text part");
    }
    if (part.text !== expectedFrame || call.body.includes(decoy) ||
        JSON.parse(part.text).source !== "/help\n@sentinel.txt") {
      fail("the prompt frame differs from the synthetic frame");
    }
    if (body.tools !== undefined && (!Array.isArray(body.tools) || body.tools.length !== 0)) {
      fail("a provider request carried tools");
    }
    if (body.tool_choice !== undefined) {
      fail("a provider request carried tool_choice");
    }
  }
}

function assertSkip(result, label) {
  const { output } = result;
  if (result.status !== 0) {
    fail(`${label} exited ${result.status}:\n${tail(output)}`);
  }
  // The app's own test skips; the registered crates' unit tests still run.
  if (!output.includes(`○ ${testFile} › ${appTestName} — skipped: ${skipReason}`) || !/\b1 skipped\b/.test(output)) {
    fail(`${label} did not report the app test as one skip:\n${tail(output)}`);
  }
  if (output.includes(`✓ ${testFile} › ${appTestName}`)) {
    fail(`${label} reported the app test as a pass:\n${tail(output)}`);
  }
  if (!/\b0 failed\b/.test(output)) {
    fail(`${label} reported a failed test:\n${tail(output)}`);
  }
  console.log(`${label}: the app test skipped with the reason in the test name`);
}

const stage = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "mind-viewer-process-boundary.")));
// NSH installs registry nshms under $HOME; keep that home outside the stage
// workspace so cargo does not treat an installed nshm as a workspace member.
const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "mind-viewer-process-boundary-home.")));
const stagedApp = path.join(stage, "apps/mind-viewer");
const nsh = process.env.NSH_BIN;
let provider;
let exitCode = 0;

function closeProvider() {
  provider.stop();
  provider = undefined;
  const closed = spawnSync("/usr/bin/python3", ["-I", "-c", [
    "import errno, socket",
    "s = socket.socket()",
    `assert s.connect_ex(("127.0.0.1", ${LOOPBACK_PORT})) == errno.ECONNREFUSED`,
  ].join("\n")], { env: { PATH: "/usr/bin:/bin" }, timeout: 3_000 });
  if (closed.status !== 0 || closed.error || closed.signal) fail("loopback listener shutdown was not confirmed");
  console.log("loopback listener closed");
}

try {
  if (typeof Bun === "undefined") {
    fail("run this fixture with bun");
  }
  if (!fs.existsSync("/usr/bin/sandbox-exec")) {
    fail(
      "this host has no /usr/bin/sandbox-exec, so omp cannot be confined to the loopback provider; refusing to run it",
    );
  }

  const manifest = readJson(path.join(appDir, "nsh.json"));
  if (!sameJson(manifest.capabilities, expectedCapabilities)) {
    fail(
      `apps/mind-viewer/nsh.json capabilities changed:\nactual:   ${JSON.stringify(manifest.capabilities)}\nexpected: ${JSON.stringify(expectedCapabilities)}`,
    );
  }
  assertDependencies(
    manifest.dependencies,
    assertModules(readJson(path.join(appDir, "nsh.lock")), "apps/mind-viewer/nsh.lock"),
  );
  const modelsConfig = fs.readFileSync(path.join(here, "agent-dir", "models.yml"), "utf8");
  if (!modelsConfig.includes(`http://127.0.0.1:${LOOPBACK_PORT}/v1`)) {
    fail(`agent-dir/models.yml does not name the loopback provider at 127.0.0.1:${LOOPBACK_PORT}`);
  }

  if (!nsh || !path.isAbsolute(nsh)) fail("set NSH_BIN to the absolute installed nsh binary");
  const ompPath = process.env.MIND_VIEWER_OMP;
  if (ompPath && !path.isAbsolute(ompPath)) fail("MIND_VIEWER_OMP must be absolute");
  const cargoHome = process.env.CARGO_HOME;
  if (!cargoHome || !path.isAbsolute(cargoHome)) fail("provide an isolated offline CARGO_HOME");
  const explicitRustupHome = process.env.RUSTUP_HOME;
  if (explicitRustupHome && !path.isAbsolute(explicitRustupHome)) fail("RUSTUP_HOME must be absolute");
  const cargoBin = path.dirname(Bun.which("cargo") ?? fail("cargo is unavailable"));
  // An explicit caller home wins; otherwise the cargo bin at <cargo-home>/bin
  // derives rustup's sibling home.
  const rustupHome = explicitRustupHome || path.join(path.dirname(path.dirname(cargoBin)), ".rustup");
  const baseEnv = {
    PATH: `${cargoBin}:/usr/bin:/bin`,
    HOME: home,
    TMPDIR: path.join(stage, "tmp"),
    LANG: "en_US.UTF-8",
    CARGO_HOME: cargoHome,
    RUSTUP_HOME: rustupHome,
    CARGO_NET_OFFLINE: "true",
    CARGO_TARGET_DIR: path.join(stage, "target"),
    SQLX_OFFLINE: "true",
  };
  fs.mkdirSync(path.join(stage, "home"));
  fs.mkdirSync(baseEnv.TMPDIR);

  // The app, intake entry and explicit test can each have their own declarations.
  const generated = [
    path.join(appDir, ".nsh"),
    path.join(appDir, "src", "intake", ".nsh"),
    path.join(appDir, path.dirname(testFile), ".nsh"),
  ];
  const hadGenerated = generated.map((dir) => [dir, fs.existsSync(dir)]);
  try {
    const plain = await run("plain-directory", nsh, ["test", testFile], baseEnv, undefined, appDir);
    assertSkip(plain, "plain nsh test without MIND_VIEWER_OMP");
  } finally {
    for (const [dir, existed] of hadGenerated) {
      if (!existed) {
        fs.rmSync(dir, { recursive: true, force: true });
      }
    }
  }

  // The generated app workspace optimizes dependencies for interactive
  // development. This proof needs a single cold test build, not an optimized UI.
  fs.mkdirSync(path.join(stage, ".cargo"));
  fs.writeFileSync(path.join(stage, ".cargo/config.toml"), [
    '[profile.dev.package."*"]',
    "opt-level = 0",
    "debug = false",
    "[profile.dev]",
    "debug = false",
    "incremental = false",
  ].join("\n"));
  // All cases share one fresh NSH project, including its generated Rust
  // workspace. Only the two source directories are links, not build outputs.
  // NSH builds under TMPDIR, which is inside this stage, so the workspace root
  // must not exist until the app copy is in place.
  for (const file of ["Cargo.toml", "Cargo.lock"]) copyFile(path.join(root, file), path.join(stage, file));
  fs.symlinkSync(path.join(root, "crates"), path.join(stage, "crates"));

  const stagedApp = path.join(stage, "apps/mind-viewer");
  fs.cpSync(appDir, stagedApp, {
    recursive: true,
    filter: (source) => ![".nsh", "target", "ext"].includes(path.basename(source)),
  });
  fs.symlinkSync(path.join(appDir, "ext"), path.join(stagedApp, "ext"));
  const version = await run("version", nsh, ["--version"], baseEnv);
  if (version.status !== 0) fail("cannot identify nsh");
  const testArgs = ["test", testFile, "--verbose"];
  const sentinel = path.join(stage, "negative/bin/omp");
  const forbidden = path.join(stage, "negative.used");
  fs.mkdirSync(path.dirname(sentinel), { recursive: true });
  fs.writeFileSync(sentinel, `#!/bin/sh\nprintf '%s\\n' "$$" >> ${shellQuote(forbidden)}\nexit 97\n`, { mode: 0o700 });
  const negativeEnv = { ...baseEnv, PATH: `${path.dirname(sentinel)}:${baseEnv.PATH}` };
  const plain = await run("plain", nsh, testArgs, negativeEnv, forbidden);
  assertSkip(plain, "plain nsh test without MIND_VIEWER_OMP");

  const dataDir = path.join(stage, "data");
  manifest.capabilities.process = { env: stagedEnvNames };
  manifest.capabilities.fs = { write: [dataDir] };
  fs.writeFileSync(path.join(stagedApp, "nsh.json"), JSON.stringify(manifest));
  copyFile(path.join(here, "runner.ts"), path.join(stagedApp, "src/process-boundary.runner.ts"));
  copyFile(path.join(here, "process-boundary.test.ts"), path.join(stagedApp, processTestFile));
  copyFile(path.join(here, "frame.ts"), path.join(stagedApp, "src/frame.ts"));
  const noBinary = await run("staged", nsh, testArgs, negativeEnv, forbidden);
  assertSkip(noBinary, "staged nsh test without MIND_VIEWER_OMP");
  assertModules(readJson(path.join(stagedApp, "nsh.lock")), "the staged lock");
  if (fs.existsSync(forbidden)) fail("a skipped test invoked omp");
  if (!ompPath) throw new Skip(`${skipReason}; both checks skipped`);
  fs.accessSync(ompPath, fs.constants.X_OK);

  const profile = path.join(stage, "sandbox.sb");
  fs.writeFileSync(profile, [
    "(version 1)",
    "(allow default)",
    "(deny network-outbound (remote ip))",
    `(allow network-outbound (remote ip "localhost:${LOOPBACK_PORT}"))`,
  ].join("\n"));
  const deniedPort = LOOPBACK_PORT + 1;
  const negativeScript = [
    "import socket",
    `for port in (${deniedPort}, ${LOOPBACK_PORT}):`,
    "    sock = socket.socket()",
    "    try:",
    '        sock.connect(("127.0.0.1", port))',
    '        print(f"{port} CONNECTED")',
    "    except OSError as error:",
    '        print(f"{port} ERR {error.errno} {error.strerror}")',
  ].join("\n");
  const negative = await run(
    "confinement", "/usr/bin/sandbox-exec",
    ["-f", profile, "/usr/bin/python3", "-I", "-c", negativeScript], baseEnv,
  );
  if (negative.status !== 0) fail("the confinement probe failed");
  const negativeOutput = negative.output;
  if (!negativeOutput.includes(`${deniedPort} ERR 1 Operation not permitted`)) {
    fail(`the confinement did not deny 127.0.0.1:${deniedPort}: ${tail(negativeOutput)}`);
  }
  if (!negativeOutput.includes(`${LOOPBACK_PORT} ERR 61 Connection refused`)) {
    fail(`the confinement did not permit the allowlisted 127.0.0.1:${LOOPBACK_PORT}: ${tail(negativeOutput)}`);
  }
  console.log(
    `confinement negative: 127.0.0.1:${deniedPort} denied with EPERM; allowlisted 127.0.0.1:${LOOPBACK_PORT} permitted`,
  );

  for (const label of ["missing", "foreign"]) {
    const env = { ...negativeEnv, [testOnlyEnv]: sentinel };
    if (label === "foreign") env.PI_CODING_AGENT_DIR = path.join(stage, "foreign/agent");
    const result = await run(label, nsh, testArgs, env, forbidden);
    const failures = result.output.split("\n").filter((line) => line.startsWith("✗ "));
    const reason = "synthetic staging is not configured; refusing to launch omp; run fixtures/viewer-loopback-provider/run.mjs";
    if (result.status === 0 || failures.length !== 1 ||
        !failures[0].startsWith(`✗ ${testFile} › ${appTestName} (`) ||
        !result.output.split(`${failures[0]}\n`)[1]?.split("\n")[0].includes(reason) ||
        !/\b1 failed\b/.test(result.output)) {
      fail(`${label}: expected the named staging refusal and normal failure`);
    }
    if (fs.existsSync(forbidden)) fail(`${label}: the fail-stop sentinel was invoked`);
    console.log(`${label}: staging refused; sentinel not invoked`);
  }

  const expectedFrame = roleFrame(roleRequest);
  const decoy = "fixture file contents must not enter the prompt";
  for (const label of ["wrong", "false", "unset", "unconfigured", ...boundaryCases]) {
    const annotated = boundaryCases.includes(label);
    const frameProbe = label === "false" || label === "unset";
    const dir = path.join(stage, label);
    const agent = path.join(annotated ? stage : dir, "agent");
    const marker = path.join(dir, "launched");
    const wrapper = path.join(dir, "bin/omp");
    fs.mkdirSync(path.dirname(wrapper), { recursive: true });
    fs.mkdirSync(path.join(dir, "home"));
    fs.mkdirSync(dataDir, { recursive: true });
    if (label === "unconfigured") {
      fs.mkdirSync(agent);
    } else {
      fs.cpSync(path.join(here, "agent-dir"), agent, { recursive: true });
    }
    if (frameProbe) fs.writeFileSync(path.join(dataDir, "sentinel.txt"), decoy);
    if (annotated) stageBoundary(stagedApp, stage, label);
    provider = startLoopbackProvider({ annotated, stall: label === "interrupt" });
    // The kernel spawns the harness directly, so the wrapper only checks the
    // agent directory it received and, for the frame probes, that the harness
    // never ran inside the app data directory holding the decoy.
    fs.writeFileSync(wrapper, [
      "#!/bin/sh",
      "set -eu",
      `test "$PI_CODING_AGENT_DIR" = ${shellQuote(agent)}`,
      ...(frameProbe ? [
        `test "$(/bin/pwd -P)" != ${shellQuote(dataDir)}`,
        "test ! -e sentinel.txt",
      ] : []),
      `printf '%s\\n' "$$" >> ${shellQuote(marker)}`,
      `exec /usr/bin/env -i PATH=/usr/bin:/bin HOME=${shellQuote(path.join(dir, "home"))} ` +
        `TMPDIR=${shellQuote(baseEnv.TMPDIR)} LANG=en_US.UTF-8 PI_CODING_AGENT_DIR=${shellQuote(agent)} ` +
        `/usr/bin/sandbox-exec -f ${shellQuote(profile)} ${shellQuote(ompPath)} "$@"`,
      "",
    ].join("\n"), { mode: 0o700 });
    const env = {
      ...baseEnv,
      // agents-hub prepends known login dirs that are missing from PATH, so
      // keep the real omp directory after the wrapper to keep it first.
      PATH: `${path.dirname(wrapper)}:${baseEnv.PATH}:/opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/usr/local/sbin`,
      [testOnlyEnv]: wrapper,
      PI_CODING_AGENT_DIR: agent,
    };
    if (label === "false") env.NULL_PROMPT = "false";
    const file = annotated ? testFile : processTestFile;
    const args = ["test", file, "--verbose"];
    const probe = await run(label, nsh, args, env, marker);
    const launches = fs.existsSync(marker) ? fs.readFileSync(marker, "utf8").trim().split("\n").length : 0;
    const posts = provider.requests.filter((request) => request.method === "POST").length;
    console.log(`${label}: ${launches} isolated launches; ${posts} provider POSTs`);
    if (provider.requests.length >= 65) fail(`${label}: request history may have been truncated`);
    if (!frameProbe && !annotated && posts !== 0) fail("unexpected POST");
    const expectedLaunches = {
      wrong: 1,
      false: 2,
      unset: 2,
      unconfigured: 1,
      decline: 2,
      interrupt: 4,
      settle: 18,
    };
    if (probe.status !== 0 || !/\b1 passed, 0 failed\b/.test(probe.output)) {
      // A cleanly reaped assertion failure still fails this invocation. Collect
      // the other independent scenarios with fresh homes and listeners.
      console.error(`FAIL: ${label}: the app test did not pass`);
      exitCode = 1;
    } else if (launches !== expectedLaunches[label]) {
      fail(`${label}: unexpected wrapper count ${launches}, expected ${expectedLaunches[label]}`);
    } else if (annotated) {
      assertBoundary(stage, label, provider.requests, probe.output);
    } else {
      const name = label === "wrong" ? "refuse a mismatched destination"
        : label === "unconfigured" ? "close without a configured provider" : frameTestName;
      if (!probe.output.includes(`✓ ${displayPath(file)} › ${name} (`)) fail(`${label}: missing named test`);
      if (frameProbe) {
        assertProviderCalls(provider, expectedFrame, decoy);
        console.log(`frame probe ${label}: two exact ${Buffer.byteLength(expectedFrame)}-byte frames, literal /help and @sentinel.txt, no decoy, system message or tools`);
      } else {
        console.log(`${label}: refused; zero POSTs`);
      }
    }
    closeProvider();
    fs.rmSync(agent, { recursive: true, force: true });
    fs.rmSync(dataDir, { recursive: true, force: true });
  }
} catch (error) {
  if (error instanceof Skip) {
    console.log(`SKIP: ${error.message}`);
    exitCode = 0;
  } else {
    console.error(`FAIL: ${error?.stack ?? String(error)}`);
    if (provider) {
      console.error(
        `loopback: ${provider.requests.length} requests, ${provider.requests.filter((request) => request.method === "POST").length} POSTs`,
      );
    }
    exitCode = 1;
  }
} finally {
  if (provider) {
    try {
      closeProvider();
    } catch (error) {
      console.error(error.message);
      exitCode = 1;
    }
  }
  if (quiescent) {
    fs.rmSync(stage, { recursive: true, force: true });
    fs.rmSync(home, { recursive: true, force: true });
    if (fs.existsSync(stage) || fs.existsSync(home)) fail("staging removal failed");
    console.log("private stage removed");
  } else {
    console.error(`owned processes not confirmed stopped; preserving ${stage} and ${home}`);
    exitCode = 1;
  }
}

process.exitCode = exitCode;
