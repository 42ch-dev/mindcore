// One role call: the library's request becomes the host's frame, the completed
// turn becomes the library's reply. The payload is forwarded verbatim, never
// authored or repaired here; the reply is parsed once and checked against the
// schema the library sent. Every terminal event that is not a completed turn
// answers `failed`, so the library marks the call retryable instead of
// succeeding; a destination that can no longer be verified sends nothing.
import type { RoleReply, RoleRequest } from "mindcore";

import type { RoleFrameRequest } from "../reasoning/frame";
import { HostRefusal, type PreparedDestination } from "../reasoning/prelude";
import type { HostTurn } from "../reasoning/process";
import { schemaSatisfied } from "./schema";

/** What one turn needs of the host; the real omp adapter satisfies it. */
export interface TurnHost {
  /** Clears context and verifies the destination before a prompt. */
  prepare(): Promise<PreparedDestination>;
  /** Sends one exact frame and answers the completed turn. */
  prompt(request: RoleFrameRequest, callId?: string): Promise<HostTurn>;
  /** Releases the process, whatever happened. */
  close(): void;
}

/** What one role call answered. */
export type TurnResult =
  /** The library's reply: an output the schema admits, or a failure it retries. */
  | { kind: "reply"; reply: RoleReply }
  /** The destination could not be verified; nothing was written to the process. */
  | { kind: "destination"; reason: string };

/** The longest one role call may take before the run is interrupted; 10 minutes. */
export const DEFAULT_DEADLINE_MS = 600_000;

/** The longest failure detail the library is given, in characters. */
const MAX_DETAIL_CHARS = 500;

class Deadline extends Error {}

/** The library's failed reply: no checkpoint is written, so the call is asked again. */
export function roleFailure(detail: string): RoleReply {
  const text = [...detail].slice(0, MAX_DETAIL_CHARS).join("");
  return { kind: "failed", value: null, detail: text };
}

/** The reason one failed turn carries; a host message, never a header or a raw state. */
function reasonOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Settles for the work, or rejects with a deadline once `ms` passed. */
function withinDeadline<T>(work: Promise<T>, ms: number): Promise<T> {
  const { promise, resolve, reject } = Promise.withResolvers<T>();
  const timer = setTimeout(
    () => reject(new Deadline("the role call did not answer in time")),
    ms,
  );
  work.then(
    (value) => {
      clearTimeout(timer);
      resolve(value);
    },
    (error: unknown) => {
      clearTimeout(timer);
      reject(error);
    },
  );
  return promise;
}

/**
 * Answers one `RoleRequest` through one turn.
 *
 * The frame is the request's own system prompt, schema and payload; the call id
 * is the library's, so a retry of the same call is a fresh wire attempt under
 * the same identity. A destination the host refuses sends nothing and is
 * reported apart from a failed call.
 */
export async function answerRequest(
  host: TurnHost,
  request: RoleRequest,
  deadlineMs = DEFAULT_DEADLINE_MS,
): Promise<TurnResult> {
  let turn: HostTurn;
  try {
    turn = await withinDeadline(
      host.prompt(
        {
          systemPrompt: request.systemPrompt,
          outputSchema: request.outputSchema,
          payload: request.payload,
        },
        request.callId,
      ),
      deadlineMs,
    );
  } catch (error) {
    if (error instanceof HostRefusal) {
      return { kind: "destination", reason: reasonOf(error) };
    }
    return { kind: "reply", reply: roleFailure(reasonOf(error)) };
  }

  let value: unknown;
  try {
    value = JSON.parse(turn.text);
  } catch {
    return { kind: "reply", reply: roleFailure("the reply is not one JSON document") };
  }
  const problem = schemaSatisfied(value, request.outputSchema);
  if (problem !== null) {
    return { kind: "reply", reply: roleFailure(problem) };
  }
  return { kind: "reply", reply: { kind: "output", value, detail: null } };
}
