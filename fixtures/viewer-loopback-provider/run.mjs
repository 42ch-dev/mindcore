#!/usr/bin/env bun
// Stages an ephemeral copy of the shipping app outside this checkout, runs
// the process-boundary test under `nsh test`, and removes the copy. The
// shipping manifest is asserted before its single ${dataDir} write root is
// substituted with the staging data directory; nothing else in the manifest
// changes. The real omp child is confined to the loopback provider and a
// synthetic home/agent directory.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawn, spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import { LOOPBACK_PORT, startLoopbackProvider } from "./server.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "../..");
const appDir = path.join(root, "apps/mind-viewer");
const testFile = "src/reasoning/process-boundary.test.ts";
const expectedCapabilities = {
  picker: true,
  process: {
    execute: ["omp"],
    env: ["MIND_VIEWER_OMP", "PI_CODING_AGENT_DIR"],
  },
  fs: {
    write: ["${dataDir}"],
  },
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
  const { timeout = 180_000, ...rest } = options;
  const child = spawn(command, args, { ...rest, stdio: ["ignore", "pipe", "pipe"] });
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
  const { promise, resolve } = Promise.withResolvers();
  const timer = setTimeout(() => {
    child.kill("SIGTERM");
    setTimeout(() => child.kill("SIGKILL"), 5_000);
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
  if (manifest.entry !== testFile) {
    fail(
      `apps/mind-viewer/nsh.json entry is ${JSON.stringify(manifest.entry)}; this fixture expects ${JSON.stringify(testFile)}`,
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
    const preflight = run(nsh, ["test"], { cwd: appDir, env: baseEnv, timeout: 120_000 });
    const output = `${preflight.stdout ?? ""}${preflight.stderr ?? ""}`;
    if (preflight.status !== 0) {
      fail(`plain nsh test exited ${preflight.status}:\n${tail(output)}`);
    }
    if (!/skipped/.test(output)) {
      fail(`plain nsh test did not report the expected skip:\n${tail(output)}`);
    }
    console.log("preflight: plain nsh test without MIND_VIEWER_OMP -> skipped");
  } finally {
    if (!hadNsh) {
      fs.rmSync(nshDir, { recursive: true, force: true });
    }
  }

  const ompPath = process.env.MIND_VIEWER_OMP;
  if (!ompPath) {
    throw new Skip(
      "MIND_VIEWER_OMP is not configured; the plain nsh test reported a skip, not a pass",
    );
  }

  fs.accessSync(ompPath, fs.constants.X_OK);
  const stagedApp = path.join(stage, "apps/mind-viewer");
  const stagedReasoning = path.join(stagedApp, "src", "reasoning");
  fs.mkdirSync(stagedReasoning, { recursive: true });
  const dataDir = path.join(stage, "data");
  fs.mkdirSync(path.join(dataDir, "run"), { recursive: true });

  const staged = structuredClone(manifest);
  staged.capabilities.fs.write = [dataDir];
  const expectedStaged = { ...expectedCapabilities, fs: { write: [dataDir] } };
  if (!sameJson(staged.capabilities, expectedStaged)) {
    fail("staging changed more than the fs.write root");
  }
  fs.writeFileSync(path.join(stagedApp, "nsh.json"), `${JSON.stringify(staged, null, 2)}\n`);
  copyFile(path.join(appDir, "tsconfig.json"), path.join(stagedApp, "tsconfig.json"));
  copyFile(path.join(appDir, testFile), path.join(stagedApp, testFile));
  copyFile(path.join(here, "runner.ts"), path.join(stagedReasoning, "process-boundary.runner.ts"));
  fs.cpSync(path.join(here, "agent-dir"), path.join(stage, "agent"), { recursive: true });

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
  const marker = path.join(stage, "sandbox.used");
  const wrapper = path.join(binDir, "omp");
  fs.writeFileSync(
    wrapper,
    [
      "#!/bin/sh",
      `printf 'used\\n' > ${shellQuote(marker)}`,
      `exec /usr/bin/sandbox-exec -f ${shellQuote(profile)} "$MIND_VIEWER_OMP" "$@"`,
      "",
    ].join("\n"),
  );
  fs.chmodSync(wrapper, 0o755);

  provider = startLoopbackProvider();
  const probeEnv = {
    ...baseEnv,
    PATH: `${binDir}:${baseEnv.PATH}`,
    MIND_VIEWER_OMP: ompPath,
    PI_CODING_AGENT_DIR: path.join(stage, "agent"),
  };
  const probe = await runAsync(nsh, ["test"], { cwd: stagedApp, env: probeEnv, timeout: 180_000 });
  const output = `${probe.stdout ?? ""}${probe.stderr ?? ""}`;
  console.log(tail(output, 2000));
  if (probe.error) {
    fail(`staged nsh test could not run: ${probe.error.message}`);
  }
  if (probe.status !== 0) {
    fail(`staged nsh test exited ${probe.status}`);
  }
  if (!/1 passed/.test(output)) {
    fail("the staged test did not report one pass");
  }
  if (!fs.existsSync(marker)) {
    fail("the omp command did not resolve to the loopback-only wrapper");
  }
  const post = provider.requests.find(
    (request) => request.method === "POST" && request.path.endsWith("/chat/completions"),
  );
  if (!post || post.body === null) {
    fail("the loopback provider received no chat completion request");
  }
  const frameBody = JSON.parse(post.body);
  const user = Array.isArray(frameBody.messages)
    ? frameBody.messages.find((message) => message?.role === "user")
    : undefined;
  const content = user?.content;
  const parts = Array.isArray(content) ? content : [{ text: content }];
  // omp may prepend an ambient system reminder; the host's frame is the one
  // text part that starts with a JSON document.
  const frame =
    parts
      .map((part) => (part && typeof part.text === "string" ? part.text : ""))
      .find((text) => text.startsWith("{")) ?? "";
  if (frameBody.model !== "synthetic-model") {
    fail(`the request named model ${JSON.stringify(frameBody.model)}`);
  }
  if (!frame.startsWith("{")) {
    fail("the prompt carried no JSON frame part");
  }
  if (!frame.includes('"instructions"')) {
    fail("the prompt did not carry the synthetic frame");
  }
  console.log(
    `loopback: POST /v1/chat/completions model=${frameBody.model}, frame=${frame.length} bytes, starts with {`,
  );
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
