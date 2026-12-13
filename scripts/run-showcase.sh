#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

cmd="${1:-run}"
if [[ $# -gt 0 ]]; then
  shift
fi

case "$cmd" in
  test)
    cargo test --workspace "$@"
    ;;
  build)
    cargo build --workspace "$@"
    ;;
  clippy)
    cargo clippy --workspace --all-targets -- -D warnings "$@"
    ;;
  run)
    cargo run -p fyre-showcase-cli --bin fyre-ratatui -- "$@"
    ;;
  dump)
    cargo run -q -p fyre-showcase-cli --bin fyre-ratatui -- --dump "$@"
    ;;
  help|-h|--help)
    cat <<'EOF'
Usage: ./scripts/run-showcase.sh <command> [args...]

Commands:
  test                 Run the full workspace test suite
  build                Build all workspace crates and the fyre-ratatui binary
  clippy               Run strict workspace clippy (-D warnings)
  run [cli-args...]    Launch the interactive 16-screen TUI showcase
  dump [cli-args...]   Render a headless TestBackend frame to stdout

Examples:
  ./scripts/run-showcase.sh run --route /vss
  ./scripts/run-showcase.sh dump --route /charts --cols 120 --rows 36
  ./scripts/run-showcase.sh dump --route /vss --cols 64 --rows 22 --ansi
EOF
    ;;
  *)
    echo "Unknown command: $cmd" >&2
    echo "Run './scripts/run-showcase.sh help' for usage." >&2
    exit 1
    ;;
esac
