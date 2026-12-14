// Incoming RPC frames: one JSON object per line, with protocol v2
// `rpc_chunk` reassembly bounded per frame and across pending frames by the
// protocol's reassembled-frame limit.
export type JsonFrame = Record<string, unknown>;

export const MAX_REASSEMBLED_BYTES = 64 * 1024 * 1024;

export class FrameOverflowError extends Error {}

interface PendingChunk {
  count: number;
  byteLength: number;
  nextIndex: number;
  chunks: Buffer[];
  total: number;
}

function object(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function positive(value: unknown, name: string): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value <= 0) {
    throw new Error(`rpc_chunk ${name} is not a positive integer`);
  }
  return value;
}

function nonNegative(value: unknown, name: string): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value < 0) {
    throw new Error(`rpc_chunk ${name} is not a non-negative integer`);
  }
  return value;
}

export const MAX_LINE_BYTES = 1024 * 1024;
export const MAX_PENDING_CHUNKS = 64;

export class FrameAssembler {
  private readonly maxReassembledBytes: number;
  private readonly maxLineBytes: number;
  private readonly maxPendingChunks: number;
  private readonly pending = new Map<string, PendingChunk>();
  private pendingBytes = 0;

  constructor(options?: {
    maxReassembledBytes?: number;
    maxLineBytes?: number;
    maxPendingChunks?: number;
  }) {
    this.maxReassembledBytes = options?.maxReassembledBytes ?? MAX_REASSEMBLED_BYTES;
    this.maxLineBytes = options?.maxLineBytes ?? MAX_LINE_BYTES;
    this.maxPendingChunks = options?.maxPendingChunks ?? MAX_PENDING_CHUNKS;
  }

  /** Accepts one complete stdout line and returns every frame it completes. */
  pushLine(line: string): JsonFrame[] {
    if (Buffer.byteLength(line, "utf8") > this.maxLineBytes) {
      throw new FrameOverflowError("the RPC line exceeds the byte limit");
    }
    const parsed = object(JSON.parse(line));
    if (parsed === null) {
      throw new Error("an RPC line is not a JSON object");
    }
    if (parsed.type !== "rpc_chunk") {
      return [parsed];
    }
    const chunkId = parsed.chunkId;
    if (typeof chunkId !== "string" || chunkId.length === 0) {
      throw new Error("rpc_chunk has no chunkId");
    }
    const index = nonNegative(parsed.index, "index");
    const count = positive(parsed.count, "count");
    const byteLength = positive(parsed.byteLength, "byteLength");
    if (byteLength > this.maxReassembledBytes) {
      throw new FrameOverflowError("the reassembled frame exceeds the byte limit");
    }
    if (typeof parsed.data !== "string") {
      throw new Error("rpc_chunk has no data");
    }
    let chunk: PendingChunk;
    const existing = this.pending.get(chunkId);
    if (existing) {
      if (existing.count !== count || existing.byteLength !== byteLength) {
        throw new Error("rpc_chunk metadata changed inside one frame");
      }
      if (index !== existing.nextIndex) {
        throw new Error("rpc_chunk indices are missing or out of order");
      }
      chunk = existing;
    } else {
      if (index !== 0) {
        throw new Error("rpc_chunk does not start at index 0");
      }
      if (this.pending.size >= this.maxPendingChunks) {
        throw new FrameOverflowError("too many pending RPC frames");
      }
      chunk = { count, byteLength, nextIndex: 0, chunks: [], total: 0 };
      this.pending.set(chunkId, chunk);
    }
    const bytes = Buffer.from(parsed.data, "base64");
    this.pendingBytes += bytes.length;
    chunk.total += bytes.length;
    if (
      chunk.total > this.maxReassembledBytes ||
      chunk.total > byteLength ||
      this.pendingBytes > this.maxReassembledBytes
    ) {
      this.pendingBytes -= chunk.total;
      this.pending.delete(chunkId);
      throw new FrameOverflowError("the reassembled frame exceeds the byte limit");
    }
    chunk.chunks.push(bytes);
    chunk.nextIndex += 1;
    if (chunk.nextIndex !== count) {
      return [];
    }
    this.pending.delete(chunkId);
    this.pendingBytes -= chunk.total;
    if (chunk.total !== byteLength) {
      throw new Error("the reassembled frame has the wrong byte length");
    }
    const text = Buffer.concat(chunk.chunks).toString("utf8");
    const frame = object(JSON.parse(text));
    if (frame === null) {
      throw new Error("the reassembled frame is not a JSON object");
    }
    return [frame];
  }
}
