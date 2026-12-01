#!/usr/bin/env bash
# Compatibility entrypoint: inspect all dictionaries and owned packages.
set -euo pipefail
I18N_REPO_ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
exec node "$I18N_REPO_ROOT/scripts/check-i18n.mjs" "$@"
