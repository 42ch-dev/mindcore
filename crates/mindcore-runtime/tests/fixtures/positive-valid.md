---
canonical_path: mind-notes/why-seams
summary: Why the seams are traits over DTOs
kind: decision
tags: architecture, seams
---

# Why seams

Composition beats a concrete driver.\
A forced line above.

## Decision {#why-seams kind=decision}

Seams are traits over DTOs, never concrete drivers.

```rust
let x = compile(bytes);  
```

Trailing spaces above are content inside a fence.

## Cost {#cost kind=trade-off}

One allocation per call.

### Detail {#cost-detail kind=note}

The cost is paid once per compilation.
