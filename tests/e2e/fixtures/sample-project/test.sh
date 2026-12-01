#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

node --input-type=module -e '
import assert from "node:assert/strict";
import { add, greet } from "'"$ROOT_DIR"'/src/lib.js";
assert.equal(add(2, 3), 5);
assert.equal(greet("mpa"), "hello, mpa");
console.log("sample-project tests passed");
'
