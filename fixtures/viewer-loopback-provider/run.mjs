#!/usr/bin/env bun
// Stages an ephemeral copy of the shipping app outside this checkout, runs
// the process-boundary test under `nsh test`, and removes the copy. The
// shipping manifest is asserted before its single ${dataDir} write root is
// substituted with the staging data directory and one test-only environment
// read name is added; nothing else in the manifest changes. The real omp
// child is confined to the loopback provider and a synthetic home/agent
// directory. The test-only environment name is never part of the shipping
// grants; the staging wrapper bakes the absolute omp path instead.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { LOOPBACK_PORT, startLoopbackProvider } from "./server.mjs";
import { buildFrame, encodeFrame } from "../../apps/mind-viewer/src/reasoning/frame.ts";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../..");
const appDir = path.join(root, "apps/mind-viewer");
const testFile = "src/reasoning/process-boundary.test.ts";
const testOnlyEnv = "MIND_VIEWER_OMP";
const expectedCapabilities = {
  picker: true,
  process: {
    execute: ["omp"],
    env: ["PI_CODING_AGENT_DIR"],
  },
  fs: {
    write: ["${dataDir}"],
  },
};
const stagedEnvNames = ["PI_CODING_AGENT_DIR", testOnlyEnv];
const skipReason = "MIND_VIEWER_OMP is not configured or granted to this app";

const roleRequest = {
  systemPrompt: 'return the loopback fixture JSON with @mention, \\@ literal, "quote" and 记忆',
  outputSchema: { type: "object" },
  payload: "{}",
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

function tail(value, limit = 4000) {
  const text = String(value ?? "").trim();
  return text.length > limit ? `…\n${text.slice(-limit)}` : text;
}

function run(command, args, options) {
  const result = spawnSync(command, args, { encoding: "utf8", timeout: 180_000, ...options });
  if (result.error) {
    fail(`${command} could not run: ${result.error.message}`);
  }
  return result;
}

async function runAsync(command, args, options) {
  const { timeout = 300_000, ...rest } = options;
  const child = spawn(command, args, {
    ...rest,
    detached: true,
    stdio: ["ignore", "pipe", "pipe"],
  });
  child.stdout?.setEncoding("utf8");
  child.stderr?.setEncoding("utf8");
  let stdout = "";
  let stderr = "";
  child.stdout?.on("data", (chunk) => {
    stdout += chunk;
  });
  child.stderr?.on("data", (chunk) => {
    stderr += chunk;
  });
  const killTree = (signal) => {
    try {
      process.kill(-child.pid, signal);
    } catch {
      try {
        child.kill(signal);
      } catch {}
    }
  };
  const { promise, resolve } = Promise.withResolvers();
  const timer = setTimeout(() => {
    killTree("SIGTERM");
    setTimeout(() => killTree("SIGKILL"), 5_000);
  }, timeout);
  child.on("close", (status, signal) => {
    clearTimeout(timer);
    resolve({ status, signal, stdout, stderr });
  });
  child.on("error", (error) => {
    clearTimeout(timer);
    resolve({ status: null, error, stdout, stderr });
  });
  return promise;
}


function assertProviderCalls(provider, expectedFrame) {
  const calls = provider.requests.filter(
    (request) => request.method === "POST" && request.path.endsWith("/chat/completions"),
  );
  if (calls.length !== 2) {
    fail(`expected two provider calls, got ${calls.length}`);
  }
  for (const call of calls) {
    if (call.body === null) {
      fail("a provider call carried no body");
    }
    const body = JSON.parse(call.body);
    if (body.model !== "synthetic-model") {
      fail(`a request named model ${JSON.stringify(body.model)}`);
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
    if (part.text !== expectedFrame) {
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
  const output = `${result.stdout ?? ""}${result.stderr ?? ""}`;
  if (result.error) {
    fail(`${label} could not run: ${result.error.message}`);
  }
  if (result.status !== 0) {
    fail(`${label} exited ${result.status}:\n${tail(output)}`);
  }
  if (!/0 passed/.test(output) || !/1 skipped/.test(output)) {
    fail(`${label} did not report one skip and no pass:\n${tail(output)}`);
  }
  if (!output.includes(skipReason)) {
    fail(`${label} did not put the skip reason in the test name:\n${tail(output)}`);
  }
  console.log(`${label}: skipped with the reason in the test name`);
}

const stage = fs.mkdtempSync(path.join(os.tmpdir(), "mind-viewer-process-boundary."));
const nsh = process.env.NSH_BIN || "nsh";
let provider;
let exitCode = 0;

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
  const modelsConfig = fs.readFileSync(path.join(here, "agent-dir", "models.yml"), "utf8");
  if (!modelsConfig.includes(`http://127.0.0.1:${LOOPBACK_PORT}/v1`)) {
    fail(`agent-dir/models.yml does not name the loopback provider at 127.0.0.1:${LOOPBACK_PORT}`);
  }

  fs.mkdirSync(path.join(stage, "home"), { recursive: true });
  fs.mkdirSync(path.join(stage, "tmp"), { recursive: true });
  const baseEnv = {
    PATH: process.env.PATH || "/usr/bin:/bin",
    HOME: path.join(stage, "home"),
    TMPDIR: path.join(stage, "tmp"),
    LANG: "en_US.UTF-8",
  };
  const version = run(nsh, ["--version"], { env: baseEnv, timeout: 30_000 });
  console.log(`nsh: ${(version.stdout || version.stderr).trim()}`);

  const nshDir = path.join(appDir, ".nsh");
  const hadNsh = fs.existsSync(nshDir);
  try {
    const plain = run(nsh, ["test", testFile], { cwd: appDir, env: baseEnv, timeout: 120_000 });
    assertSkip(plain, "plain nsh test without MIND_VIEWER_OMP");
  } finally {
    if (!hadNsh) {
      fs.rmSync(nshDir, { recursive: true, force: true });
    }
  }

  const stagedApp = path.join(stage, "apps/mind-viewer");
  fs.cpSync(appDir, stagedApp, {
    recursive: true,
    filter: (source) => {
      const base = path.basename(source);
      return base !== ".nsh" && base !== "target";
    },
  });
  const dataDir = path.join(stage, "data");
  fs.mkdirSync(path.join(dataDir, "run"), { recursive: true });
  const staged = structuredClone(manifest);
  staged.capabilities.fs.write = [dataDir];
  staged.capabilities.process.env = stagedEnvNames;
  const expectedStaged = {
    picker: true,
    process: {
      execute: ["omp"],
      env: stagedEnvNames,
    },
    fs: {
      write: [dataDir],
    },
  };
  if (!sameJson(staged.capabilities, expectedStaged)) {
    fail("staging changed more than the write root and the test-only environment read name");
  }
  fs.writeFileSync(path.join(stagedApp, "nsh.json"), `${JSON.stringify(staged, null, 2)}\n`);
  copyFile(path.join(here, "runner.ts"), path.join(stagedApp, "src", "reasoning", "process-boundary.runner.ts"));
  fs.cpSync(path.join(here, "agent-dir"), path.join(stage, "agent"), { recursive: true });

  const noBinary = await runAsync(nsh, ["test", testFile], {
    cwd: stagedApp,
    env: baseEnv,
    timeout: 120_000,
  });
  assertSkip(noBinary, "staged nsh test without MIND_VIEWER_OMP");

  const marker = path.join(stage, "sandbox.used");
  const ompPath = process.env.MIND_VIEWER_OMP;
  if (!ompPath) {
    throw new Skip(
      `${skipReason}; the plain and staged skip checks passed, not a pass`,
    );
  }

  fs.accessSync(ompPath, fs.constants.X_OK);
  const binDir = path.join(stage, "bin");
  fs.mkdirSync(binDir, { recursive: true });
  const profile = path.join(stage, "sandbox.sb");
  fs.writeFileSync(
    profile,
    [
      "(version 1)",
      "(allow default)",
      "(deny network-outbound (remote ip))",
      `(allow network-outbound (remote ip "localhost:${LOOPBACK_PORT}"))`,
      "",
    ].join("\n"),
  );
  const wrapper = path.join(binDir, "omp");
  fs.writeFileSync(
    wrapper,
    [
      "#!/bin/sh",
      `printf 'used\\n' > ${shellQuote(marker)}`,
      `exec /usr/bin/sandbox-exec -f ${shellQuote(profile)} ${shellQuote(ompPath)} "$@"`,
      "",
    ].join("\n"),
  );
  fs.chmodSync(wrapper, 0o755);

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
  const negative = run(
    "/usr/bin/sandbox-exec",
    ["-f", profile, "python3", "-c", negativeScript],
    { env: baseEnv, timeout: 30_000 },
  );
  const negativeOutput = `${negative.stdout ?? ""}${negative.stderr ?? ""}`.trim();
  if (!negativeOutput.includes(`${deniedPort} ERR 1 Operation not permitted`)) {
    fail(`the confinement did not deny 127.0.0.1:${deniedPort}: ${tail(negativeOutput)}`);
  }
  if (!negativeOutput.includes(`${LOOPBACK_PORT} ERR 61 Connection refused`)) {
    fail(`the confinement did not permit the allowlisted 127.0.0.1:${LOOPBACK_PORT}: ${tail(negativeOutput)}`);
  }
  console.log(
    `confinement negative: 127.0.0.1:${deniedPort} denied with EPERM; allowlisted 127.0.0.1:${LOOPBACK_PORT} permitted`,
  );

  const missingStage = await runAsync(nsh, ["test", testFile], {
    cwd: stagedApp,
    env: { ...baseEnv, [testOnlyEnv]: ompPath },
    timeout: 120_000,
  });
  const missingOutput = `${missingStage.stdout ?? ""}${missingStage.stderr ?? ""}`;
  if (missingStage.status === 0) {
    fail(`the missing-stage check passed instead of failing:\n${tail(missingOutput)}`);
  }
  if (!missingOutput.includes("PI_CODING_AGENT_DIR is not set")) {
    fail(`the missing-stage check did not name the missing staging:\n${tail(missingOutput)}`);
  }
  if (fs.existsSync(marker)) {
    fail("the missing-stage check launched the omp wrapper");
  }
  console.log("staged missing-stage: failed before launching omp (reason asserted)");

  const expectedFrame = encodeFrame(buildFrame(roleRequest));

  const runProbe = async (label, extraEnv) => {
    fs.rmSync(marker, { force: true });
    provider = startLoopbackProvider();
    const probeEnv = {
      ...baseEnv,
      PATH: `${binDir}:${baseEnv.PATH}`,
      [testOnlyEnv]: ompPath,
      PI_CODING_AGENT_DIR: path.join(stage, "agent"),
      ...extraEnv,
    };
    const probe = await runAsync(nsh, ["test", testFile], {
      cwd: stagedApp,
      env: probeEnv,
      timeout: 480_000,
    });
    const output = `${probe.stdout ?? ""}${probe.stderr ?? ""}`;
    console.log(tail(output, 2000));
    if (probe.error) {
      fail(`${label} could not run: ${probe.error.message}`);
    }
    if (probe.status !== 0) {
      fail(`${label} exited ${probe.status}`);
    }
    if (!/1 passed/.test(output)) {
      fail(`${label} did not report one pass`);
    }
    if (!fs.existsSync(marker)) {
      fail(`${label} did not resolve omp to the loopback-only wrapper`);
    }
    assertProviderCalls(provider, expectedFrame);
    console.log(`${label}: 2 provider calls, one exact user frame, no system message, no tools`);
    provider.stop();
    provider = undefined;
  };

  await runProbe("staged success (inherited NULL_PROMPT=false)", { NULL_PROMPT: "false" });
  await runProbe("staged success (inherited NULL_PROMPT unset)", {});
  console.log("confinement: /usr/bin/sandbox-exec loopback-only profile; wrapper marker present");
} catch (error) {
  if (error instanceof Skip) {
    console.log(`SKIP: ${error.message}`);
    exitCode = 0;
  } else {
    console.error(`FAIL: ${error?.stack ?? String(error)}`);
    if (provider) {
      console.error(
        `loopback requests: ${provider.requests.map((request) => `${request.method} ${request.path}`).join(", ") || "none"}`,
      );
    }
    exitCode = 1;
  }
} finally {
  if (provider) {
    provider.stop();
  }
  if (process.env.KEEP_STAGE === "1") {
    console.log(`staging kept at ${stage}`);
  } else {
    fs.rmSync(stage, { recursive: true, force: true });
  }
}

process.exitCode = exitCode;
