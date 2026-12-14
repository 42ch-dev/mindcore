// Imported by run.mjs after its independent two-model control. No process
// launcher, manifest, provider or environment of its own.
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { answerCompletion, loadCorpus } from "./responder.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));
export const boundaryCases = ["decline", "interrupt", "settle"];

function check(ok, message) {
  if (!ok) throw new Error(`October boundary: ${message}`);
}

export function stageBoundary(stagedApp, stage, scenario) {
  check(boundaryCases.includes(scenario), "unknown scenario");
  check(path.basename(stage).startsWith("mind-viewer-process-boundary.") &&
    stagedApp === path.join(stage, "apps/mind-viewer"), "expected the confined app copy");
  const corpus = loadCorpus();
  const { name, tags, description, aliases } = corpus.viewsById.get("A");
  const documents = corpus.documents.filter((doc) => doc.batch === "october");
  const source = corpus.documentById.get("D1");
  const quote = source.spans.get("D1.4");
  // Use the picker fixture's exact archive, without granting the app file reads.
  const zip = spawnSync("python3", ["-I", "-B", "-c", [
    "import runpy, sys",
    "fixture = runpy.run_path(sys.argv[1])",
    "sys.stdout.buffer.write(fixture['build_zip'](fixture['corpus']()['october']))",
  ].join("\n"), path.join(here, "../viewer-intake/stage-baseline.py")], {
    env: { PATH: "/usr/bin:/bin", HOME: path.join(stage, "home") },
  });
  if (zip.error) throw zip.error;
  if (zip.signal) check(false, `could not build the approved ZIP: signal ${zip.signal}`);
  check(zip.status === 0, `could not build the approved ZIP: ${zip.stderr.toString().trim()}`);
  const input = {
    scenario, agentDir: path.join(stage, "agent"), profile: { name, tags, description, aliases },
    archive: [...zip.stdout],
    documents: documents.map((doc) => ({ path: doc.path, none: doc.access.A.decision === "none" })),
    citation: { path: source.path, start: quote.start, end: quote.end, text: quote.text },
  };
  const src = path.join(stagedApp, "src");
  fs.writeFileSync(path.join(src, "boundary.input.ts"), `export const input = ${JSON.stringify(input)};\n`);
  fs.copyFileSync(path.join(here, "boundary.runner.ts"), path.join(src, "boundary.runner.ts"));
  const config = fs.readFileSync(path.join(here, "agent-dir/config.yml"), "utf8");
  fs.writeFileSync(path.join(input.agentDir, "config.yml"),
    `${config}\nmodelRoles:\n  default: loopback/synthetic-model\n`);
}

export function assertBoundary(stage, scenario, requests, output) {
  const evidence = path.join(stage, "data", `boundary-${scenario}.json`);
  try {
    check(output.includes("✓ src/boundary.test.ts › drive the annotated October batch through the isolated omp host") &&
      /0 failed/.test(output), "the staged app did not report a pass");
    const hashes = JSON.parse(fs.readFileSync(evidence, "utf8"));
    const posts = requests.filter((request) => request.method === "POST");
    const count = { decline: 0, interrupt: 1, settle: 15 }[scenario];
    check(posts.length === count && hashes.length === count, `${scenario}: expected ${count} POSTs and library frames, got ${posts.length} and ${hashes.length}`);
    const corpus = loadCorpus();
    const access = new Set();
    const extracted = new Set();
    for (const [index, post] of posts.entries()) {
      check(post.path === "/v1/chat/completions" && answerCompletion(corpus, post.body).ok,
        `unexpected destination, context, tools or role at call ${index + 1}`);
      const content = JSON.parse(post.body).messages[0].content;
      const text = typeof content === "string" ? content : content[0].text;
      check(text.startsWith("{") && !text.includes("@") &&
        createHash("sha256").update(text).digest("hex") === hashes[index],
        `the received frame differs from library call ${index + 1}`);
      const frame = JSON.parse(text);
      if (frame.leg === "access") access.add(frame.document_head + frame.document_tail);
      if (frame.leg === "documents") {
        const doc = corpus.documentByPath.get(frame.document.path);
        check(doc.access.A.decision !== "none" && access.has(doc.text), "document call without a receipt");
        if (!frame.claims) extracted.add(doc.path);
      }
    }
    if (scenario === "settle") {
      for (const doc of corpus.documents.filter((item) => item.batch === "october")) {
        check(access.has(doc.text) && extracted.has(doc.path) === (doc.access.A.decision !== "none"),
          `wrong access or extraction for ${doc.id}`);
      }
    }
    console.log(`October ${scenario}: ${posts.length} exact provider POSTs, ${access.size} access windows, ${extracted.size} extracted sources`);
  } finally {
    fs.copyFileSync(path.join(here, "agent-dir/config.yml"), path.join(stage, "agent/config.yml"));
    fs.rmSync(evidence, { force: true });
  }
}
