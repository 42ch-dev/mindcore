// The loopback provider fixture: one OpenAI-compatible endpoint bound to
// 127.0.0.1 only. It answers fixed JSON, so the process-boundary test can
// prove the real omp child reached this destination without a provider,
// account, credential or external network. Keep LOOPBACK_PORT in step with
// agent-dir/models.yml, runner.ts and process-boundary.test.ts.
export const LOOPBACK_PORT = 43117;
export const FIXED_RESPONSE = Object.freeze({ answer: "loopback-ok", echo: true });

export function startLoopbackProvider() {
  const requests = [];
  let calls = 0;
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: LOOPBACK_PORT,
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
        const text = JSON.stringify({ ...FIXED_RESPONSE, call: calls });
        const chunks = [
          {
            id: "chatcmpl-synthetic",
            object: "chat.completion.chunk",
            created: 1,
            model: "synthetic-model",
            choices: [{ index: 0, delta: { role: "assistant", content: text }, finish_reason: null }],
          },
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
      return new Response("not found", { status: 404 });
    },
  });
  return {
    port: server.port,
    requests,
    stop() {
      server.stop(true);
    },
  };
}

if (import.meta.main) {
  const provider = startLoopbackProvider();
  console.log(`loopback provider listening on 127.0.0.1:${provider.port}`);
}
