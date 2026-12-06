// Type conformance between this package's hand-written mirror and the generated SPOKE 0.20 wire
// types. Each pair must be mutually assignable: neither side may widen or narrow the other.
// `test.mjs` runs the compiler over this file; nothing here reaches JavaScript.

import type {
  HydrationHandle as GeneratedHydrationHandle,
  KnowledgeHydrateResponse as GeneratedKnowledgeHydrateResponse,
  KnowledgeHydrateSpan as GeneratedKnowledgeHydrateSpan,
  KnowledgeViewEntry as GeneratedKnowledgeViewEntry,
  KnowledgeViewLayer as GeneratedKnowledgeViewLayer,
} from '@42ch/spoke-schemas';
import type {
  FrameProcedure,
  FrameRule,
  HydrationHandle,
  KnowledgeHydrateResponse,
  KnowledgeHydrateSpan,
  KnowledgeViewEntry,
  KnowledgeViewLayer,
  ProcedureHandle,
} from './index.js';

type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Assert<T extends true> = T;

export type ViewLayerConformance = Assert<Equal<KnowledgeViewLayer, GeneratedKnowledgeViewLayer>>;
export type ViewEntryConformance = Assert<Equal<KnowledgeViewEntry, GeneratedKnowledgeViewEntry>>;
export type HydrationHandleConformance = Assert<
  Equal<HydrationHandle, GeneratedHydrationHandle>
>;
export type HydrateSpanConformance = Assert<
  Equal<KnowledgeHydrateSpan, GeneratedKnowledgeHydrateSpan>
>;
export type HydrateResponseConformance = Assert<
  Equal<KnowledgeHydrateResponse, GeneratedKnowledgeHydrateResponse>
>;

// The frame declarations mirror mindcore-spi's producers, which have no generated SPOKE
// counterpart: a section rule and a packed procedure carry their section text, an anchored fact
// carries its structured payload, and the oversized procedure descriptor carries `null`.

export const textRule: FrameRule = {
  collection: 'mind:a',
  entry_id: 'spec.frame',
  section_id: 'rule',
  kind: 'rule',
  body: 'Keep this.',
};

export const factRule: FrameRule = {
  collection: 'mind:a',
  entry_id: 'fact.keep',
  section_id: null,
  kind: 'rule',
  body: { predicate: 'keep', asserted_at: '2026-12-07T00:00:00.000Z' },
};

const procedureHandle: ProcedureHandle = {
  collection: 'mind:a',
  entry_id: 'spec.frame',
  version: 1,
  section_id: 'procedure',
  byte_start: 40,
  byte_end: 67,
  span_digest: 'a'.repeat(64),
};

export const packedProcedure: FrameProcedure = {
  collection: 'mind:a',
  entry_id: 'spec.frame',
  section_id: 'procedure',
  kind: 'procedure',
  position: 40,
  byte_size: 27,
  oversized: false,
  body: 'Follow the frame procedure.',
  handle: procedureHandle,
};

export const oversizedProcedure: FrameProcedure = {
  ...packedProcedure,
  oversized: true,
  body: null,
};
