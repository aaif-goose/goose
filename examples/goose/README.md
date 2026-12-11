# Goose: read the route's own facts from the listing

- Upstream: `block/goose`, mapped at `e70309c4`
  (crates/goose/src/model_config.rs, model_catalog.rs `CATALOG_URL`).
  Deliverables: `client/check.rs` (reference client for a Rust consumer) and
  `server/` (a listing item whose `describedby` carries the model-layer facts
  document `examples/facts/openai.gpt-6.1-sol.model.json` inline, contract H4).
- Integration point: `apply_canonical_limits` in model_config.rs, where catalog
  limits are applied to a provider's model config — facts
  `limit.context`/`limit.output` would feed the same fields, under explicit user
  configuration (C4). Only the `describedby` extension is read; native listing
  members are untouched.
- Behavior: decode `describedby` data, verify size and sha256 over the exact bytes,
  read limits type-checked; any failure is a warning string and behavior is
  unchanged (C1-C5).
- Verification: the checker logic is exercised in TypeScript against the same
  fixture (`bun` twin in integrations/claude-code/client prints context 1050000
  for the equivalent listing); `check.rs` itself was not compiled in the spec
  repo (no cargo workspace here) — it uses only serde_json/base64/sha2, all
  already in Goose's dependency tree.
