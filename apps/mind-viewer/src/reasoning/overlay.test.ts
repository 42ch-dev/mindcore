import { expect, test } from "nsh/test";
import { renderOverlay } from "./overlay";

test("pins the one model and forbids fallback before the first prompt", () => {
  const text = renderOverlay({ provider: "loopback", modelId: "synthetic-model" });
  expect(text).toContain('enabledModels:\n  - "loopback/synthetic-model"');
  expect(text).toContain("modelFallback: false");
  expect(text).toContain("fallbackOn: any");
  expect(text).toContain('"loopback":\n    serverSideFallback: false');
  expect(text).toContain("advisor:\n  enabled: false");
  expect(text).toContain("magicKeywords:\n  enabled: false");
  expect(text).toContain("models:\n  offline: true");
  expect(text).toContain("update:\n  auto: false");
  expect(text).toContain("telemetry:\n  otlpExportEnabled: false");
});

test("an incomplete consent cannot be rendered", () => {
  expect(() => renderOverlay({ provider: "", modelId: "synthetic-model" })).toThrow();
  expect(() => renderOverlay({ provider: "loopback", modelId: "" })).toThrow();
});
