# expect: rule=metadata_unterminated span=0..3
# expect: rule=content_before_h1 span=0..4
# expect: rule=content_before_h1 span=4..35
---
canonical_path: a/b
summary: s

# Title

## Sec {#sec kind=note}

Body text.
