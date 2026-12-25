#!/usr/bin/env bash
# The tests of the page, on any system. build-helper.sh runs the Rust ones.
set -euo pipefail
cd "$(dirname "$0")/.."
npm ci
npm run typecheck
npm run lint
npm test
