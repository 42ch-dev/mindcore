// The plain-MCP connection snippets the 连接 AI 助手 modal copies: real `mindcore mcp` fields,
// least-privilege by default and free of every credential or secret.

export const VIEWER_TENANT = "local";
export const VIEWER_PRINCIPAL = "local_viewer";

export interface McpConfigOptions {
  mindId: string;
  authorityRoot: string;
  allowAdminWrites?: boolean;
}

/** The one paste-able MCP server JSON entry for a Mind. */
export function buildMcpConfigJson(options: McpConfigOptions): string {
  const allowAdminWrites = options.allowAdminWrites === true;
  return JSON.stringify(
    {
      mcpServers: {
        [`mindcore-${options.mindId}`]: {
          command: "mindcore",
          args: allowAdminWrites ? ["mcp", "--allow-admin-writes"] : ["mcp"],
          env: {
            MINDCORE_AUTHORITY_ROOT: options.authorityRoot,
            MINDCORE_TENANT: VIEWER_TENANT,
            MINDCORE_MIND_ID: options.mindId,
            MINDCORE_PRINCIPAL_ID: VIEWER_PRINCIPAL,
            MINDCORE_MODE: allowAdminWrites ? "read_write" : "read_only",
          },
        },
      },
    },
    null,
    2,
  );
}

function shellValue(value: string): string {
  return /\s/.test(value) ? `'${value.replace(/'/g, "'\\''")}'` : value;
}

/** The CLI environment snippet that starts the same `mindcore mcp` server. */
export function buildCliEnvSnippet(options: McpConfigOptions): string {
  const allowAdminWrites = options.allowAdminWrites === true;
  return [
    `export MINDCORE_AUTHORITY_ROOT=${shellValue(options.authorityRoot)}`,
    `export MINDCORE_TENANT=${VIEWER_TENANT}`,
    `export MINDCORE_MIND_ID=${shellValue(options.mindId)}`,
    `export MINDCORE_PRINCIPAL_ID=${VIEWER_PRINCIPAL}`,
    `export MINDCORE_MODE=${allowAdminWrites ? "read_write" : "read_only"}`,
    allowAdminWrites ? "mindcore mcp --allow-admin-writes" : "mindcore mcp",
  ].join("\n");
}

export const CONNECT_LIGHTWEIGHT_NOTE =
  "内置的 mindcore 为轻量无网络版，不自带推理或向量模型；自定义宿主请以库方式组合 mindcore-cli 并注入自有模型。";

export function connectWriteOnNote(name: string): string {
  return `已开启写入权限：助手可写入「${name}」的记忆与待审内容，请仅在受信任的本机环境中启用。`;
}

export function connectWriteOffNote(name: string): string {
  return `当前为最小权限：助手仅可读取与检索「${name}」。`;
}
