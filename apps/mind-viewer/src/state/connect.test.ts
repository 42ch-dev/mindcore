// 连接 AI 助手 snippets: real mindcore mcp fields, least-privilege default, explicit admin
// toggle and zero credential or secret fields.
import { expect, test } from "nsh/test";
import {
  CONNECT_LIGHTWEIGHT_NOTE,
  VIEWER_PRINCIPAL,
  VIEWER_TENANT,
  buildCliEnvSnippet,
  buildMcpConfigJson,
  connectWriteOffNote,
  connectWriteOnNote,
} from "./connect";

const OPTIONS = { mindId: "mind_abc", authorityRoot: "/Users/tester/Mind Data" };

test("buildMcpConfigJson defaults to least privilege with no admin flag or credentials", () => {
  const parsed = JSON.parse(buildMcpConfigJson(OPTIONS)) as {
    mcpServers: Record<string, { command: string; args: string[]; env: Record<string, string> }>;
  };
  const server = parsed.mcpServers["mindcore-mind_abc"];
  expect(server.command).toBe("mindcore");
  expect(server.args).toEqual(["mcp"]);
  expect(server.env).toEqual({
    MINDCORE_AUTHORITY_ROOT: OPTIONS.authorityRoot,
    MINDCORE_TENANT: "local",
    MINDCORE_MIND_ID: "mind_abc",
    MINDCORE_PRINCIPAL_ID: "local_viewer",
    MINDCORE_MODE: "read_only",
  });
  expect(VIEWER_TENANT).toBe("local");
  expect(VIEWER_PRINCIPAL).toBe("local_viewer");
  const serialized = JSON.stringify(parsed).toLowerCase();
  for (const forbidden of ["token", "secret", "password", "api_key", "credential", "allow-admin-writes"]) {
    expect(serialized.includes(forbidden)).toBe(false);
  }
});

test("buildMcpConfigJson admin toggle adds the flag and read_write mode", () => {
  const parsed = JSON.parse(
    buildMcpConfigJson({ ...OPTIONS, allowAdminWrites: true }),
  ) as {
    mcpServers: Record<string, { args: string[]; env: Record<string, string> }>;
  };
  const server = parsed.mcpServers["mindcore-mind_abc"];
  expect(server.args).toEqual(["mcp", "--allow-admin-writes"]);
  expect(server.env["MINDCORE_MODE"]).toBe("read_write");
});

test("buildCliEnvSnippet single-quotes every value and emits the matching command", () => {
  const lines = buildCliEnvSnippet(OPTIONS).split("\n");
  expect(lines).toEqual([
    "export MINDCORE_AUTHORITY_ROOT='/Users/tester/Mind Data'",
    "export MINDCORE_TENANT=local",
    "export MINDCORE_MIND_ID='mind_abc'",
    "export MINDCORE_PRINCIPAL_ID=local_viewer",
    "export MINDCORE_MODE=read_only",
    "mindcore mcp",
  ]);
  const admin = buildCliEnvSnippet({ ...OPTIONS, allowAdminWrites: true }).split("\n");
  expect(admin.at(-2)).toBe("export MINDCORE_MODE=read_write");
  expect(admin.at(-1)).toBe("mindcore mcp --allow-admin-writes");

  const plain = buildCliEnvSnippet({ mindId: "mind_abc", authorityRoot: "/tmp/root" }).split("\n");
  expect(plain[0]).toBe("export MINDCORE_AUTHORITY_ROOT='/tmp/root'");
});

test("buildCliEnvSnippet quotes spaces, apostrophes and shell metacharacters literally", () => {
  const cases: [string, string][] = [
    ["/Users/me/R&D/mind", "'/Users/me/R&D/mind'"],
    ["/Users/me/it's", "'/Users/me/it'\\''s'"],
    ["/Users/me/a'b'c", "'/Users/me/a'\\''b'\\''c'"],
    ["/tmp/a;b", "'/tmp/a;b'"],
    ["/tmp/foo$(touch pwned)", "'/tmp/foo$(touch pwned)'"],
    ["/tmp/`id`", "'/tmp/`id`'"],
    ["/tmp/a&b", "'/tmp/a&b'"],
  ];
  for (const [root, expected] of cases) {
    const snippet = buildCliEnvSnippet({ mindId: "mind;id`x`.abc", authorityRoot: root });
    const lines = snippet.split("\n");
    expect(lines[0]).toBe(`export MINDCORE_AUTHORITY_ROOT=${expected}`);
    expect(lines[2]).toBe("export MINDCORE_MIND_ID='mind;id`x`.abc'");
    const json = JSON.parse(buildMcpConfigJson({ mindId: "mind;id`x`.abc", authorityRoot: root })) as {
      mcpServers: Record<string, { env: Record<string, string> }>;
    };
    expect(json.mcpServers["mindcore-mind;id`x`.abc"]?.env["MINDCORE_AUTHORITY_ROOT"]).toBe(root);
    const serialized = snippet.toLowerCase();
    for (const forbidden of ["token", "secret", "password", "api_key", "credential"]) {
      expect(serialized.includes(forbidden)).toBe(false);
    }
  }
});

test("connect notes match the shared plain-language copy", () => {
  expect(CONNECT_LIGHTWEIGHT_NOTE).toBe(
    "内置的 mindcore 为轻量无网络版，不自带推理或向量模型；自定义宿主请以库方式组合 mindcore-cli 并注入自有模型。",
  );
  expect(connectWriteOffNote("白湖科考站")).toBe("当前为最小权限：助手仅可读取与检索「白湖科考站」。");
  expect(connectWriteOnNote("白湖科考站")).toBe(
    "已开启写入权限：助手可写入「白湖科考站」的记忆与待审内容，请仅在受信任的本机环境中启用。",
  );
});
