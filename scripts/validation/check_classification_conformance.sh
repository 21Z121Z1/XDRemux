#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

cargo test --locked -p xdremux-classification matches_shared_swift_python_golden_contract

cargo test --locked -p xdremux-classification asset_planning_contract_keeps_validated_live_pair_on_shared_collision_sequence
