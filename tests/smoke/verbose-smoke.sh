#!/usr/bin/env bash
# Manual smoke for `nuci deploy --verbose`.
#
#   verbose-smoke.sh                  # delegate to the integration test, which
#                                     # spins its own container via tests/common
#   verbose-smoke.sh TARGET IDENTITY  # deploy tests/smoke/demo.json to a real box,
#                                     # once quiet and once with --verbose
set -euo pipefail

cd "$(dirname "$0")/../.."

TARGET="${1:-}"
IDENTITY="${2:-}"

if [[ -z $TARGET ]]; then
  # The container lifecycle, image probe, key injection, and both deploy modes
  # live in the harness; duplicating them here is what let a stale image pass.
  exec cargo test --test deploy_test verbose_echoes_remote_stdout -- --exact --nocapture
fi

echo ">> Building nuci binary ..."
cargo build --bin nuci >/dev/null 2>&1
BIN="$(cargo metadata --format-version=1 --no-deps 2>/dev/null | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p')/debug/nuci"

echo
echo "==================================================================="
echo ">> DEPLOY WITHOUT --verbose (remote stdout is discarded)"
echo "==================================================================="
"$BIN" deploy tests/smoke/demo.json --target "$TARGET" --port 22 --identity "$IDENTITY" --force

echo
echo "==================================================================="
echo ">> DEPLOY WITH --verbose (stage banners + set -x command trace)"
echo "==================================================================="
"$BIN" deploy tests/smoke/demo.json --target "$TARGET" --port 22 --identity "$IDENTITY" --force --verbose

echo
echo ">> Done. Under --verbose you should see '[nuci] stage: …' banners and"
echo "   '+' traced commands; without it, the same remote output is silent."
