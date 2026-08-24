# ccost Development Notes

## Architecture (v0.3)

Single crate, one pipeline: `sources/*` readers → `UsageRecord` → `aggregate::build` (filters, pricing via `pricing::PricingTable::cost`) → `output::{table,json}`. Timeframes resolve once in `timeframe.rs` (system local timezone). Config in `config.rs` (`~/.config/ccost/config.toml`).

### Source rules (mirror ccusage's Rust adapters)
- **Claude**: only lines containing `"usage":{`; skip non-semver `version` and empty-string ids; dedup key `message.id + requestId`, second lookup on `message.id` alone when either entry `isSidechain` (parent wins, then more tokens); `<synthetic>` → tokens counted, model `None`; project from `cwd`.
- **Codex**: `token_count.info.last_token_usage` is the per-response delta (diff `total_token_usage` when absent); `input = input_tokens − cached_input_tokens`, `cache_read = cached_input_tokens`; model from latest `turn_context`; forked/subagent rollouts count usage only after the first `inter_agent_communication*` event with `trigger_turn: true` (forks without a marker drop events stamped within 1 s of the fork).
- **Pi / omp**: `type == "message"`, `role == "assistant"`, `message.usage`; embedded `usage.cost.total` wins; dedup key = store:project:session:timestamp:model:tokens:cost (ccusage parity: forks are not collapsed across files).

Files whose mtime predates the requested range are skipped (logs are append-only).

## Development Workflow

### Before Committing
Always run these commands before creating any commit:
1. `cargo fmt` - Format code according to Rust standards
2. `cargo clippy` - Check for linting issues and warnings
3. `cargo build` - Ensure code compiles without errors