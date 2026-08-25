# ccost task runner — `just --list` shows everything.

binary := "ccost"
bin_dir := env_var_or_default("BIN_DIR", env_var("HOME") + "/.local/bin")
dist := "dist"
musl_target := "x86_64-unknown-linux-musl"
version := `grep -m1 '^version' Cargo.toml | cut -d'"' -f2`
commit := `git rev-parse --short HEAD 2>/dev/null || echo unknown`

[private]
default:
    @just --list

# Build the optimized binary and copy it to ~/.local/bin (override with BIN_DIR)
build:
    cargo build --release
    mkdir -p {{bin_dir}}
    cp target/release/{{binary}} {{bin_dir}}/{{binary}}
    @echo "installed {{bin_dir}}/{{binary}} (v{{version}} {{commit}})"

# Same as build
install: build

# Fast debug build
build-dev:
    cargo build

# Build (debug) and run with arguments, e.g. `just run this-week --breakdown`
run *ARGS:
    cargo run -q -- {{ARGS}}

# Rebuild on change and re-run the given command (needs cargo-watch)
watch *ARGS:
    cargo watch -q -x 'run -q -- {{ARGS}}'

# Run the test suite
test:
    cargo test

# Format the code
fmt:
    cargo fmt --all

# Clippy with warnings denied
lint:
    cargo clippy --all-targets -- -D warnings

# Everything CI runs: formatting, lint, tests, release build
check:
    cargo fmt --all --check
    cargo clippy --all-targets -- -D warnings
    cargo test
    cargo build --release

# Build a fully static Linux binary into dist/ (installs the musl target if needed; C deps
# such as `ring` are compiled with `zig cc`, so zig must be on PATH)
release-build:
    #!/usr/bin/env bash
    set -euo pipefail
    rustup target list --installed | grep -q {{musl_target}} || rustup target add {{musl_target}}
    mkdir -p target/zig-cc
    # cc-rs detects zig as clang and passes --target=<rust triple>, which zig rejects; drop it.
    cat > target/zig-cc/cc <<'SH'
    #!/bin/sh
    for a in "$@"; do shift; case "$a" in --target=*) ;; *) set -- "$@" "$a";; esac; done
    exec zig cc -target x86_64-linux-musl "$@"
    SH
    printf '#!/bin/sh\nexec zig ar "$@"\n' > target/zig-cc/ar
    chmod +x target/zig-cc/cc target/zig-cc/ar
    CC_x86_64_unknown_linux_musl="$PWD/target/zig-cc/cc" AR_x86_64_unknown_linux_musl="$PWD/target/zig-cc/ar" \
        cargo build --release --target {{musl_target}}
    mkdir -p {{dist}}
    cp target/{{musl_target}}/release/{{binary}} {{dist}}/{{binary}}-linux-x86_64
    (cd {{dist}} && sha256sum {{binary}}-linux-x86_64 > checksums.txt)
    ls -l {{dist}}

# Cut a release: bump Cargo.toml to VERSION, commit, tag vVERSION and push (CI builds the assets)
release VERSION:
    #!/usr/bin/env bash
    set -euo pipefail
    [[ "{{VERSION}}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || { echo "version must be X.Y.Z"; exit 1; }
    [[ -z "$(git status --porcelain)" ]] || { echo "working tree not clean"; exit 1; }
    just check
    sed -i 's/^version = ".*"/version = "{{VERSION}}"/' Cargo.toml
    cargo generate-lockfile --offline >/dev/null 2>&1 || cargo update -p {{binary}} --offline
    git add Cargo.toml Cargo.lock
    git commit -qm "chore: release v{{VERSION}}"
    git tag -a "v{{VERSION}}" -m "ccost v{{VERSION}}"
    git push origin HEAD "v{{VERSION}}"
    echo "pushed v{{VERSION}}; GitHub Actions will attach the binaries"

# Install ccost on another machine: copies this binary when the OS/arch match, otherwise
# syncs the source and builds there with its cargo. e.g. `just deploy zapsign`
deploy HOST: build
    #!/usr/bin/env bash
    set -euo pipefail
    remote=$(ssh -o BatchMode=yes {{HOST}} 'uname -sm')
    ssh -o BatchMode=yes {{HOST}} 'mkdir -p ~/.local/bin'
    if [ "$remote" = "$(uname -sm)" ]; then
        scp -q target/release/{{binary}} {{HOST}}:~/.local/bin/{{binary}}
    else
        echo "{{HOST}} is $remote; building from source there"
        rsync -aq --delete --exclude target --exclude dist --exclude .git ./ {{HOST}}:.cache/ccost-src/
        ssh -o BatchMode=yes {{HOST}} 'export PATH="$HOME/.cargo/bin:$PATH"; cd ~/.cache/ccost-src && cargo build --release -q && cp target/release/{{binary}} ~/.local/bin/{{binary}}'
    fi
    ssh -o BatchMode=yes {{HOST}} '~/.local/bin/{{binary}} --version'

# Deploy to every concrete Host in ~/.ssh/config
deploy-all: build
    #!/usr/bin/env bash
    set -euo pipefail
    for host in $(awk '/^Host /{for(i=2;i<=NF;i++) if ($i !~ /[*?!]/) print $i}' ~/.ssh/config | sort -u); do
        echo "== $host"
        just deploy "$host" || echo "   skipped $host"
    done

# Compare this month's totals per agent against ccusage (needs npx)
parity:
    #!/usr/bin/env bash
    set -euo pipefail
    since=$(date +%Y-%m-01); ccu_since=${since//-/}
    for agent in claude codex pi; do
        ours=$(cargo run -q --release -- --since "$since" --agent "$agent" --json --offline | jq -r '.totals | "\(.inputTokens) in  \(.cacheReadTokens) cache  $\(.totalCost)"')
        theirs=$(npx -y ccusage@latest "$agent" daily --json --since "$ccu_since" --offline 2>/dev/null | jq -r '.totals | "\(.inputTokens) in  \(.cacheReadTokens) cache  $\(.totalCost)"')
        printf '%-7s ccost:   %s\n        ccusage: %s\n' "$agent" "$ours" "$theirs"
    done

# Remove build artifacts
clean:
    cargo clean
    rm -rf {{dist}}

# Print version, commit and binary size
info:
    @echo "ccost v{{version}} ({{commit}})"
    @[ -f target/release/{{binary}} ] && stat -c '  release binary: %s bytes' target/release/{{binary}} || echo "  release binary: not built"
    @echo "  install dir:    {{bin_dir}}"
