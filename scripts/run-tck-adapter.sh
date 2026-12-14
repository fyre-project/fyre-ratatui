#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

export FYRE_TCK_DIR="${FYRE_TCK_DIR:-${REPO_ROOT}/../fyre-tck}"

if [[ ! -d "${FYRE_TCK_DIR}/fixtures" ]]; then
  echo "ERROR: FYRE_TCK_DIR (${FYRE_TCK_DIR}) does not contain a fixtures/ directory." >&2
  exit 1
fi

cd "${REPO_ROOT}"
echo "[fyre-ratatui TCK adapter] Running TCK conformance suite against ${FYRE_TCK_DIR}..."
cargo test -p fyre-ratatui --test tck_conformance -- --nocapture
