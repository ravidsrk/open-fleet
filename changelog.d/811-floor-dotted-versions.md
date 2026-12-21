- **`threshold-lowered` compares dotted versions part by part** (#811). A version was read as a
  decimal: `python >= 3.11` -> `>= 3.9` was clean, `8.9.1` -> `8.10.0` was flagged as `8.9 -> 8.1`,
  and `pinned 8.30.1` -> `8.4.0` was flagged by one engine only. Both engines now compare a token
  of three or more parts component-wise (a downgrade is flagged, an upgrade is clean), and flag a
  two-part change whose decimal and part orders disagree (`3.9` -> `3.10`, `3.11` -> `3.9`) as
  ambiguous rather than guess; such a change needs a recorded decision, as any lowering does.
