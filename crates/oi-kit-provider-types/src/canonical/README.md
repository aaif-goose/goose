# Canonical Model System

Provides a unified view of model metadata (pricing, capabilities, context limits) across different LLM providers. 
Normalizes provider-specific model names (e.g., `claude-sonnet-4-5-20250929`)
to canonical IDs (e.g., `anthropic/claude-sonnet-4.5`). Catalog rows retain the
original model ID when it differs from the canonical name so discovery fallback
can return an ID accepted by the provider.

## Build Canonical Models
Fetches the latest model metadata from models.dev and validates provider mappings:
```bash
cargo run -p goose --features build-canonical-models --bin build_canonical_models              # Build and check (default)
cargo run -p goose --features build-canonical-models --bin build_canonical_models --no-check   # Build only, skip checker
```

This script performs two operations by default:
1. **Builds canonical models** - Fetches from the models.dev API and updates the registry
   - Writes to: `crates/oi-kit-provider-types/src/canonical/data/canonical_models.json`
2. **Checks model mappings** (unless `--no-check` is passed) - Tests provider mappings and tracks changes over time
   - Reports unmapped models
   - Compares with previous runs (like a lock file)
   - Shows changed/added/removed mappings
   - Writes to: `crates/oi-kit-provider-types/src/canonical/data/canonical_mapping_report.json`

The script is currently built from `crates/goose/src/bin/build_canonical_models.rs` and writes into this crate's `src/canonical/data` directory.
