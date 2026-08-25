# ccost

Token usage and cost for the coding agents on your machine — **Claude Code, Codex, Pi and omp** — per agent, model and project, from their local session logs. One small static binary, no runtime.

```
$ ccost this-month
 Agent    Models                                    Input        Output      Cache Create   Cache Read      Total Tokens   Cost (USD)
──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
 claude   fable-5, opus-5, opus-4-7, haiku-4-5      78,033       6,281,345     60,799,743    1,725,383,635  1,792,542,756    $1642.53
 codex    gpt-5.6-sol, gpt-5.6-terra, gpt-5.6-luna  18,431,877   1,939,626              0      570,788,736    591,160,239     $470.80
 pi       gpt-5.6-sol, gpt-5.6-luna, +3 more        84,279,898   5,178,475      4,150,715    2,523,258,177  2,616,867,265     $136.13
──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
 Total                                              …
```

## Install

```sh
cargo install --path .        # or: cargo build --release && cp target/release/ccost ~/.local/bin/
```

## Usage

```
ccost                                # this month, all agents
ccost today | yesterday | this-week | this-month | all
ccost --since 2026-08-01 --until 2026-08-15
ccost daily --last 14 --breakdown    # per-day rows with per-model sub-rows
ccost --project ccost,api            # adds a Project column and filters to those projects
ccost --agent codex,omp --model gpt-5
ccost --json | jq .totals            # machine-readable (schema v1, summable across hosts)
ccost --hidden                       # dummy project names for screenshots
ccost --offline                      # never fetch prices
ccost config show | init | set output.colored true
ccost this-month --ssh               # also every `Host` in ~/.ssh/config, merged (adds a Host column)
ccost this-month --ssh zapsign,mac   # only these hosts
```

Dates are inclusive calendar days in the system local timezone.

## Sources

| agent | data | notes |
|---|---|---|
| `claude` | `~/.claude/projects/**/*.jsonl` (or `$CLAUDE_CONFIG_DIR`, comma-separated) | dedup on `message.id + requestId`; sidechain replays collapsed; `<synthetic>` tokens counted, not priced |
| `codex` | `${CODEX_HOME:-~/.codex}/{sessions,archived_sessions}/**/rollout-*.jsonl` | per-response `token_count` deltas; forked/subagent rollouts only count usage after their `trigger_turn` marker |
| `pi` | `${PI_AGENT_DIR:-~/.pi/agent/sessions}` | uses Pi's own `usage.cost` when present |
| `omp` | `~/.omp/agent/sessions` (any Pi-format store, see config) | shown as `[omp] <model>` |

Cursor agent transcripts carry no token data and are not read.

## Pricing

Costs recorded by the tool itself (Claude `costUSD`, Pi `usage.cost.total`) are used as-is. Otherwise tokens are priced from [LiteLLM's price table](https://github.com/BerriAI/litellm/blob/main/model_prices_and_context_window.json), fetched at most once per `cache_ttl_hours` into `~/.cache/ccost/litellm.json`, with a small static table as fallback. Model ids are matched exactly, then fuzzily (`claude-opus-5-20260101` → `claude-opus-5`; provider prefixes ignored; `gpt-5.1` never matches `gpt-5`). Unknown models are priced at Sonnet-class rates and listed in a warning.

## Config — `~/.config/ccost/config.toml`

```toml
[output]
colored = true            # unset: color when stdout is a terminal (NO_COLOR / FORCE_COLOR honored)
date_format = "yyyy-mm-dd" # dd-mm-yyyy | mm-dd-yyyy (tables only; JSON is always ISO)
decimal_places = 2
breakdown = false

[pricing]
live = true
cache_ttl_hours = 24
[pricing.overrides]       # USD per million tokens; key is a model id or "[store] model"
# "my-model" = { input = 3.0, output = 15.0, cache_write = 3.75, cache_read = 0.30 }

[sources]
claude = true
codex = true
pi = true
[sources.paths]           # optional overrides
# claude = ["~/.claude"]
# codex = "~/.codex"
# pi = "~/.pi/agent/sessions"
[sources.stores]          # extra Pi-format stores, labelled by name
omp = "~/.omp/agent/sessions"

[ssh]
hosts = []                # for --ssh; empty = every concrete Host in ~/.ssh/config
exclude = ["github.com", "gitlab.com", "bitbucket.org"]
```

Command-line flags override config values.

## Multiple machines

`--ssh` runs `ccost --json` on each host over `ssh -o BatchMode=yes` (so keys must be set up), with the same date range and filters, and merges the rows with the local report. Hosts that are unreachable or lack the binary are reported as warnings and skipped. Remote hosts bucket days in their own local timezone and rows are labelled by the ssh alias. Put `ccost` on each host with `just deploy <host>` (copies the binary when OS/arch match, otherwise syncs the source and builds it there with cargo) — it must end up in `~/.local/bin` or `~/.cargo/bin`.

## JSON

`ccost --json` prints `{ schemaVersion, host, timezone, generatedAt, since, until, rows[], totals, warnings? }` where each row is `{ host, agent, date, project, inputTokens, outputTokens, cacheCreationTokens, cacheReadTokens, totalTokens, totalCost, modelsUsed[], modelBreakdowns[] }`. Rows from several hosts can be concatenated and summed.

## Development

```sh
just build            # release build → ~/.local/bin/ccost
just check            # fmt --check, clippy -D warnings, tests, release build
just run today -v     # debug build + run
just deploy zapsign   # install on another host (copy binary, or build from source there)
just deploy-all       # same for every concrete Host in ~/.ssh/config
just release-build    # static musl binary in dist/
just release 0.4.0    # bump, tag v0.4.0, push (CI attaches binaries)
just parity           # compare this month's totals with ccusage
```
