// One role call: the library's request becomes the host's frame, the completed
// turn becomes the library's reply. The payload is forwarded verbatim, never
// authored or repaired here; the reply is parsed once and checked against the
// schema the library sent. Every terminal event that is not a completed turn
// answers `failed`, so the library marks the call retryable instead of
// succeeding; a destination that can no longer be verified sends nothing.
import type { RoleReply, RoleRequest } from "mindcore";

import {
  DestinationChanged,
  HubRefusal,
  isPreflightRefusalCode,
  type HostTurn,
  type ResolvedDestination,
  type RoleFrameRequest,
} from "../reasoning/hub";
import { schemaSatisfied } from "./schema";

/** What one turn needs of the host; the real hub adapter satisfies it. */
export type TurnHost = {
  prepare(): Promise<ResolvedDestination>;
  prompt(
    request: RoleFrameRequest,
    callId?: string,
    onWritten?: () => void,
  ): Promise<HostTurn>;
  close(): void | Promise<void>;
};

/** What one role call answered. */
export type TurnResult =
  /** The library's reply: an output the schema admits, or a failure it retries. */
  | { kind: "reply"; reply: RoleReply; written?: boolean; timedOut?: boolean }
  /** The final preflight verified a different destination before writing. */
  | { kind: "destination_changed" }
  /** No replacement could be verified. */
  | { kind: "unknown_destination" };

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

/** Settles for the work, or rejects with a deadline once `ms` passed. */
function withinDeadline<T>(work: Promise<T>, ms: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new Deadline()), ms);
    work.then(resolve, reject).finally(() => clearTimeout(timer));
  });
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
  let written = false;
  try {
    turn = await withinDeadline(
      host.prompt(
        {
          systemPrompt: request.systemPrompt,
          outputSchema: request.outputSchema,
          payload: request.payload,
        },
        request.callId,
        () => { written = true; },
      ),
      deadlineMs,
    );
  } catch (error) {
    if (error instanceof DestinationChanged) {
      return { kind: "destination_changed" };
    }
    if (error instanceof HubRefusal) {
      if (isPreflightRefusalCode(error.code)) {
        return { kind: "unknown_destination" };
      }
      if (error.delivery === "sent") written = true;
      const timedOut = error.code === "TIMEOUT";
      const detail = timedOut ? "the role call timed out" : "the role call failed";
      return { kind: "reply", reply: roleFailure(detail), written, timedOut };
    }
    // Process errors may contain credentials or excerpts from the prompt.
    const timedOut = error instanceof Deadline;
    const detail = timedOut ? "the role call timed out" : "the role call failed";
    return { kind: "reply", reply: roleFailure(detail), written, timedOut };
  }

  let value: unknown;
  try {
    value = JSON.parse(turn.text);
  } catch {
    return { kind: "reply", reply: roleFailure("the reply is not one JSON document"), written: true };
  }
  const problem = schemaSatisfied(value, request.outputSchema);
  if (problem !== null) {
    return { kind: "reply", reply: roleFailure("the reply does not match the schema"), written: true };
  }
  return { kind: "reply", reply: { kind: "output", value, detail: null } };
}
