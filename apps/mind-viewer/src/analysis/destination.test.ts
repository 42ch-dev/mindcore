// The destination read and its sanitized form: what a user is shown, and what
// a `get_state` reply has to carry before anything is sent, with no process.
import { expect, test } from "nsh/test";

import {
  destinationFromModel,
  readDestination,
  sanitizeDestination,
  type ResolvedDestination,
} from "./destination";

const LOOPBACK: ResolvedDestination = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "http://127.0.0.1:43117/v1",
};

test("the sanitized destination keeps the host and drops path, query and credentials", () => {
  const sanitized = sanitizeDestination({
    ...LOOPBACK,
    baseUrl: "https://someone:hunter2@api.example.test:8443/v1/messages?api_key=hunter3#part",
  });
  expect(sanitized).toEqual({
    host: "api.example.test:8443",
    provider: "loopback",
    id: "synthetic-model",
    api: "openai-completions",
  });
  const shown = JSON.stringify(sanitized);
  for (const dropped of ["hunter2", "hunter3", "/v1", "/messages", "?api_key", "#part"]) {
    expect(shown.includes(dropped)).toBe(false);
  }
});

test("the local origin keeps its port, which distinguishes two local services", () => {
  const sanitized = sanitizeDestination(LOOPBACK);
  expect(sanitized?.host).toBe("127.0.0.1:43117");
  expect(sanitizeDestination({ ...LOOPBACK, baseUrl: "http://127.0.0.1:43118/v1" })?.host).toBe(
    "127.0.0.1:43118",
  );
});

test("no origin to name is no destination: absent URL, no scheme, empty member", () => {
  expect(sanitizeDestination({ ...LOOPBACK, baseUrl: "" })).toBeNull();
  expect(sanitizeDestination({ ...LOOPBACK, baseUrl: "api.example.test/v1" })).toBeNull();
  expect(sanitizeDestination({ ...LOOPBACK, provider: "" })).toBeNull();
  expect(sanitizeDestination({ ...LOOPBACK, modelId: "" })).toBeNull();
  expect(sanitizeDestination({ ...LOOPBACK, api: "" })).toBeNull();
});

test("the destination is the process's own get_state model member", () => {
  expect(
    destinationFromModel({
      provider: "loopback",
      id: "synthetic-model",
      api: "openai-completions",
      baseUrl: "http://127.0.0.1:43117/v1",
      name: "Synthetic",
    }),
  ).toEqual(LOOPBACK);
  // An unset model, an unreadable member or no state at all is the unknown destination.
  expect(destinationFromModel({ provider: "loopback", id: "synthetic-model" })).toBeNull();
  expect(destinationFromModel({ ...LOOPBACK, id: "" })).toBeNull();
  expect(destinationFromModel({ ...LOOPBACK, baseUrl: {} })).toBeNull();
  expect(destinationFromModel(null)).toBeNull();
  expect(destinationFromModel(["loopback"])).toBeNull();
});

test("a destination cannot be read without the app's own data directory", async () => {
  // The read has nowhere to stage its run directory, so it names no destination
  // instead of starting a process elsewhere.
  expect(await readDestination({ dataDir: "" })).toBeNull();
  expect(await readDestination({ dataDir: "/dev/null/nowhere" })).toBeNull();
}, 60_000);
