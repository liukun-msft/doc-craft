#!/usr/bin/env bash
set -euo pipefail

DEMO_DIR="/tmp/doc-craft-demo"
rm -rf "${DEMO_DIR}"
doc-craft demo-fixtures "${DEMO_DIR}"
ls -lh "${DEMO_DIR}"
