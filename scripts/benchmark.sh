#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

echo "==> Building Release workspace (cargo build --release --workspace)..."
cargo build --release --workspace

BIN="$ROOT_DIR/target/release/fyre-ratatui"
if [[ ! -x "$BIN" ]]; then
  echo "ERROR: Release binary not found at $BIN" >&2
  exit 1
fi

SIZE_BYTES=$(wc -c < "$BIN" | tr -d ' ')
SIZE_KB=$((SIZE_BYTES / 1024))
MAX_BYTES=$((15 * 1024 * 1024))
echo "==> Release binary: $BIN (${SIZE_KB} KiB / ${SIZE_BYTES} bytes)"

if (( SIZE_BYTES > MAX_BYTES )); then
  echo "ERROR: Release binary size ${SIZE_BYTES} bytes exceeds 15 MiB budget (${MAX_BYTES} bytes)" >&2
  exit 1
fi

echo "==> Running Release performance budget benchmark..."
"$BIN" --bench

echo "==> Verifying Release headless dumps (/media and /vss)..."
"$BIN" --dump --route /media --cols 120 --rows 36 >/dev/null
"$BIN" --dump --route /vss --cols 120 --rows 36 >/dev/null
echo "==> All Release binary & performance checks PASSED!"
