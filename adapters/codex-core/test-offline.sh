#!/usr/bin/env bash
# Require real Core, not the lightweight JSONL peer. No account required.
set -euo pipefail
cd -- "$(dirname -- "$0")/../.."
: "${NODE_PATH:?set NODE_PATH to the directory containing Playwright}"
adapter=$PWD/adapters/codex-core
(cd "$adapter" && cargo +1.100.1 build --offline --locked --features offline-test)
export BRIDLE_TEST_CODEX_CORE="$adapter/target/debug/bridle-codex-core"
pin=$(sha256sum "$BRIDLE_TEST_CODEX_CORE")
export BRIDLE_TEST_CODEX_CORE_SHA256=${pin%% *}
unset BRIDLE_TEST_CORE_CASE
preview() {
    printf 'Core fixture: %s\n' "${BRIDLE_TEST_CORE_CASE:-preview}"
    cargo test --offline --locked -p bridled --lib confined_codex_preview -- --ignored --exact |
        awk '{print} /^test result: ok[.] 1 passed; 0 failed;/ {ran=1} END {exit !ran}'
}
preview
BRIDLE_TEST_CORE_CASE=protocol preview
BRIDLE_TEST_CORE_CASE=reject preview
BRIDLE_TEST_CORE_CASE=model_not_found preview
BRIDLE_TEST_CORE_CASE=invalid_prompt preview
