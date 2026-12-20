#!/usr/bin/env bash
# Activa los hooks de .githooks/ (pre-push: formato, clippy y pruebas como el CI).
# Desactivar: git config --unset core.hooksPath
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
git config core.hooksPath .githooks
echo "hooks activados (core.hooksPath=.githooks). Saltar uno: SKIP_PREPUSH=1 git push"
