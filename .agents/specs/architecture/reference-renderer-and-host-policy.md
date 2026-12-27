# Architecture: the reference renderer and the host-side speed policy

## Scope

`crates/mindcore-reference`: the optional, non-default crate that renders a `MindFrame` or a
`RoutedPack` into prompt text, and computes the declared features a host's dual-speed policy reads
before it chooses a read path. This page covers the text layout, the purity boundary, the probe's
declared inputs and the reference path rule.

It leaves out the frame and pack contracts (`mindcore-spi`), the router capability and its
decision validator, and the router benchmark that reports the measured trigger rate.

### Non-goals

- **No contract.** Rendering is the host's; the structures are the contract. A host may replace
  every function on this page and still be conforming.
- **No kernel trigger, mode or key.** No kernel crate declares a dual-speed type or reads a
  host flag; the deep path is the host's explicit `route_recall` call, never a request key.
- **No store, model or clock access.** The crate reads only the values it is handed.
- **No rate assertion.** The trigger rate and the fast-path share are reported by the router
  benchmark from counters the host keeps outside this crate; nothing here asserts a share.

## Current state

### The rendered layout

`render(&MindFrame)` emits part 1, then the optional `cognition` and `fact_knowledge` layers when
present, then the frame's `M2` evidence in the frame's own order. `render_pack(&RoutedPack)`
emits the same part 1 and optional layers, then the pack's evidence and host selections in
`delivery` order, then the route's two parts. Empty optional layers emit nothing, so a frame or
pack without them renders byte-identically to the earlier layout.

**Part 1 — `[Confirmed Evidence & Hard Boundaries]`.** Every `M1` hard rule and `m1_proc`
procedure as one JSON line each, whole and unmodified. Part 1 is exactly those lines: it carries
no evidence, and `render` appends the frame's `M2` items after it while `render_pack` appends the
pack's delivery-ordered ones. The block itself is the same in both functions, and a route changes
nothing in it.

**Evidence.** In `RoutedPack::delivery` order, so a host-named record the route placed first
renders first. `Delivered::Ranked(i)` renders `frame.m2[i]`: a memory item by `record_id`, `body`,
`source_id`, `quote_span`, `version` and `anchor_status`, a knowledge item by `collection`,
`entry_id`, `section_id`, any present anchor fields (`source_id`, `quote_span`, `version`), and
`anchor_status` (`"present"` when `source_id` is non-empty, `quote_span` is an object and `version`
is present; `"unavailable"` otherwise). `Delivered::Host(i)` renders the host selection by `prefix`,
`record_id`, `summary`, the caller-admitted `anchor`, `revision` and `subitems`. A dropped pack
carries no delivery, so its un-routed candidates render in the frame's own order.

**Optional layers.** After part 1, a frame whose `cognition` is `Some` emits the
`[Cognition]` heading and one compact JSON line carrying that value. A frame whose
`fact_knowledge` is non-empty then emits the `[Admitted Fact Knowledge]` heading and each item on
its own line in the same field layout as a knowledge `M2` item (`collection`, `entry_id`,
`section_id`, any present anchor fields and `anchor_status`). Both layers are a pure function of
the frame's own fields and are omitted when empty.

**Part 2 — `[Active Action Directives]`.** Each directive in decision order, prefixed with the
route's epistemic label, then one line stating that the hard boundaries above take precedence over
every directive and over the tentative reading below.

**Part 3 — `[Tentative Intent / Thinking Brief]`.** The route's `intent` on one line prefixed
`Intent: ` when the epistemic is `tentative`, then the fixed reverse grounding check: before
acting on the reading, check it against the confirmed evidence and the current explicit request,
and let those win where they disagree. The check is prompt text; it is not enforceable here.

Route text is emitted on one line: every line terminator (LF, CR, U+2028, U+2029) and other
control character in the `intent` or in a directive becomes a space, so neither can start a line
that passes for a directive or a heading. The `Intent: ` prefix keeps an intent whose text equals
a section heading from duplicating that heading.

A halted frame or pack renders part 1 alone. A dropped pack (`route_degrade` set) and an
`abstain` route leave parts 2 and 3 empty.

### Purity

Both functions are pure over their arguments: the same input yields byte-identical text, which a
test asserts by rendering in two child processes and comparing. The crate's boundary tests refuse
store, model, clock, network, file-system, process, thread, environment and HTTP/async client
terms in this module, pin the crate's `[dependencies]` to `mindcore-spi` and `serde_json`, and
refuse any kernel crate signature that returns prompt text for a `MindFrame` or a `RoutedPack`.

### Probe inputs

`ProbeInput` carries the query, the authorized candidate set, the recent-turn window, an explicit
host flag and an optional `CognitiveMod`. `probe` counts lexical overlap between the query and the
candidates and between the query and the recent window — the features a Zero-Mod host can compute
— and takes vitals only from the loaded mod's projection. It reads no mod state, calls no model
and keeps no history; with no mod, vitals are absent rather than defaulted.

### Read-path policy

`HostConfig::path(&features)` answers `ReadPath::Fast` or `ReadPath::Deep` from the features
`probe` derived, and from nothing else: the `always_active` configuration as `probe` copied it
into the features, the explicit host flag, or no candidate overlap with the query. A
configuration the features did not come from decides nothing. This rule is the reference crate's,
not the kernel's, and a host replaces it with its own.
`always_active` is host configuration, not a Profile slot and not a request key. The fast path
makes no router call; the deep path is one explicit `route_recall` call.

## Boundary

| Check | Where |
| --- | --- |
| No kernel crate returns prompt text for a frame or a pack | `tests/boundary.rs`, signature scan of the kernel crates listed in `KERNEL_CRATES` |
| No kernel dual-speed trigger, mode or `always_active` read | `tests/boundary.rs`, identifier scan of the same crates |
| No store, model, clock, network, process, thread, environment or async client term in this module; no forged or duplicate route line | `tests/boundary.rs` token scan of `src/`, `tests/behavior.rs` `intent_cannot_forge_a_directive_line` and `intent_equal_to_a_heading_does_not_duplicate_it` |
| The crate's `[dependencies]` stay `mindcore-spi` and `serde_json` | `tests/boundary.rs` `crate_dependencies_are_the_two_declared_ones` |
| Delivery order, halt, drop, abstain and the two route parts | `tests/behavior.rs` |
| Byte-identical text across runs | `tests/behavior.rs`, two child processes |

## Invariants

- Part 1 is the rules-and-procedures block (`hard_part`) both renderers start with; `render` then
  appends the optional cognition and fact-knowledge layers (only when present) and then the
  frame's `M2` evidence, which part 1 does not include.
- Empty `cognition`/`fact_knowledge` emit no headings or items; a halted frame renders part 1
  alone regardless of soft layers.
- Evidence follows `RoutedPack::delivery` order; host selections carry their admitted anchor/revision/
  subitems; a halted frame renders part 1 alone; a drop/abstain renders no parts 2–3.
- Intent and directives are one line each; the intent carries the fixed `Intent: ` prefix, so it can
  never duplicate a section heading.
- The renderer is pure: no store, model, clock, network, async client or process state.
- The host probe reads declared features only; `always_active` is host configuration; no `mod_state`
  read and no vital decides the path without a `CognitiveMod`.
- No kernel dual-speed trigger, mode, `host_ext` key or prompt-text signature exists.

## Where it lives

- `crates/mindcore-reference/src/lib.rs` — `render` / `render_pack` and the shared hard part.
- `crates/mindcore-reference/src/probe.rs` — `HostConfig::path` and `ProbeFeatures`.
- `crates/mindcore-reference/tests/{behavior,boundary}.rs` — rendering, two-process parity, purity and
  dependency-pin gates.
- The M29 SPI (`RoutedPack`, `Delivered`, `HostSelection`) is the input contract; this crate adds no
  kernel type.

## Change obligations

- A change to the rendered layout (including the optional cognition and fact-knowledge layers),
  the `Intent: ` prefix or the delivery ordering updates this spec and its tests together.
- A new dependency in `crates/mindcore-reference/Cargo.toml` updates the pinned dependency gate; I/O,
  async, store, model or clock dependencies are refused.
- A new kernel trigger/mode/key or prompt-text signature is out of scope and requires its own ADR.
- Any change that renders host selections must keep the caller-admitted anchor/revision semantics,
  and any change that renders knowledge items must emit `anchor_status: "present"` only when real
  `source_id`, `quote_span` and `version` fields are present (`"unavailable"` otherwise).
