#!/usr/bin/env bash
# Backwards-compatible wrapper for ./install.sh (v2 Rust).
exec "$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/install.sh" "$@"
