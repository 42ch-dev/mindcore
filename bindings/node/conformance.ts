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
  HydrationHandle,
  KnowledgeHydrateResponse,
  KnowledgeHydrateSpan,
  KnowledgeViewEntry,
  KnowledgeViewLayer,
  MindView,
} from './index.js';

type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
type Assert<T extends true> = T;

export type ViewLayerConformance = Assert<Equal<KnowledgeViewLayer, GeneratedKnowledgeViewLayer>>;
export type ViewRequestLayerConformance = Assert<
  Equal<Parameters<MindView['knowledgeView']>[1][number], 'l0' | 'l1'>
>;
export type ViewListRequestLayerConformance = Assert<
  Equal<Parameters<MindView['knowledgeViewList']>[0][number], 'l0' | 'l1'>
>;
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
