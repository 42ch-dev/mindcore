// The loopback provider fixture: one OpenAI-compatible endpoint bound to
// 127.0.0.1 only. Its default answers fixed JSON, so the process-boundary
// test can prove the real omp child reached this destination without a
// provider, account, credential or external network. The opt-in annotated
// entry answers the real role frames from the author-reviewed corpus instead,
// for the host integration and the native capture; it is test-only, and no
// product code can select it or map a name to a result. Keep LOOPBACK_PORT in
// step with agent-dir/models.yml, runner.ts and boundary.runner.ts.
import process from "node:process";
import { ANNOTATION_ROOT, answerCompletion, loadCorpus, resolveDocuments } from "./responder.mjs";

export const LOOPBACK_PORT = 43119;
export const FIXED_RESPONSE = Object.freeze({ answer: "loopback-ok", echo: true });

function contentChunk(text) {
  return {
    id: "chatcmpl-synthetic",
    object: "chat.completion.chunk",
    created: 1,
    model: "synthetic-model",
    choices: [{ index: 0, delta: { role: "assistant", content: text }, finish_reason: null }],
  };
}

function streamAnswer(text) {
  const chunks = [
    contentChunk(text),
    {
      id: "chatcmpl-synthetic",
      object: "chat.completion.chunk",
      created: 1,
      model: "synthetic-model",
      choices: [{ index: 0, delta: {}, finish_reason: "stop" }],
      usage: { prompt_tokens: 1, completion_tokens: 1, total_tokens: 2 },
    },
  ];
  const sse = `${chunks.map((chunk) => `data: ${JSON.stringify(chunk)}\n\n`).join("")}data: [DONE]\n\n`;
  return new Response(sse, { headers: { "content-type": "text/event-stream" } });
}

/**
 * Starts the loopback endpoint. `port` lets a scoped check take an ephemeral
 * port instead of the shared fixture port. `annotated` switches to the
 * corpus-backed role answers, `uncertainDocuments` names the sources whose
 * access stays unconfirmed (V8), and `failAfter` stops answering after that
 * many completions (V7's failed request). The fixed echo stays the default.
 */
export function startLoopbackProvider(options = {}) {
  const {
    port = LOOPBACK_PORT,
    annotated = false,
    corpusRoot = ANNOTATION_ROOT,
    uncertainDocuments = [],
    failAfter = Number.POSITIVE_INFINITY,
    stall = false,
  } = options;
  if (!Number.isInteger(port) || port < 0 || port > 65535) {
    throw new Error("port must be an integer between 0 and 65535");
  }
  if (failAfter !== Number.POSITIVE_INFINITY && (!Number.isInteger(failAfter) || failAfter < 0)) {
    throw new Error("failAfter must be a non-negative integer");
  }
  const corpus = annotated ? loadCorpus(corpusRoot) : null;
  const uncertain = annotated ? resolveDocuments(corpus, uncertainDocuments) : new Set();
  const requests = [];
  const stalled = new Set();
  let calls = 0;
  // Streams the first content chunk and holds the response open so a turn can
  // be cancelled mid-stream without ever completing.
  function stallAnswer(text) {
    const encoder = new TextEncoder();
    let open;
    const body = new ReadableStream({
      start(controller) {
        open = controller;
        stalled.add(controller);
        controller.enqueue(encoder.encode(`data: ${JSON.stringify(contentChunk(text))}\n\n`));
      },
      cancel() {
        if (open) stalled.delete(open);
      },
    });
    return new Response(body, { headers: { "content-type": "text/event-stream" } });
  }
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port,
    async fetch(request) {
      const url = new URL(request.url);
      const entry = {
        method: request.method,
        path: url.pathname,
        body: null,
      };
      if (requests.length > 64) {
        requests.shift();
      }
      requests.push(entry);
      if (url.pathname === "/v1/models") {
        return Response.json({
          object: "list",
          data: [{ id: "synthetic-model", object: "model" }],
        });
      }
      if (url.pathname.endsWith("/chat/completions")) {
        entry.body = await request.text();
        calls += 1;
        if (calls > failAfter) {
          return new Response("scripted interruption: no further answer", { status: 503 });
        }
        if (!annotated) {
          const text = JSON.stringify({ ...FIXED_RESPONSE, call: calls });
          return stall ? stallAnswer(text) : streamAnswer(text);
        }
        const outcome = answerCompletion(corpus, entry.body, { uncertain });
        if (!outcome.ok) {
          return new Response(outcome.reason, { status: 400 });
        }
        return stall ? stallAnswer(outcome.text) : streamAnswer(outcome.text);
      }
      return new Response("not found", { status: 404 });
    },
  });
  return {
    port: server.port,
    requests,
    stop() {
      for (const controller of stalled) {
        try {
          controller.close();
        } catch {
          // already closed by the client
        }
      }
      stalled.clear();
      server.stop(true);
    },
  };
}

function optionValue(argv, name) {
  const index = argv.indexOf(name);
  return index === -1 ? undefined : argv[index + 1];
}

if (import.meta.main) {
  const argv = process.argv.slice(2);
  const uncertain = optionValue(argv, "--uncertain");
  const failAfter = optionValue(argv, "--fail-after");
  const annotated = argv.includes("--annotated");
  const provider = startLoopbackProvider({
    annotated,
    ...(uncertain === undefined ? {} : { uncertainDocuments: uncertain.split(",").filter(Boolean) }),
    ...(failAfter === undefined ? {} : { failAfter: Number(failAfter) }),
  });
  console.log(
    `${annotated ? "annotated" : "echo"} loopback provider listening on 127.0.0.1:${provider.port}`,
  );
}
