"""Check the actual private loopback getTurnItem witness with pinned codecs."""

import argparse
import json
from pathlib import Path
import subprocess

PINNED = "02d727552763da9f5440b9c96271f8152dae2454"
MARKER = "T3_PINNED_TURN_ITEM_WITNESS "
LIMIT = 512 * 1024

CHECK = r"""
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';
const contracts = join(process.argv[1], 'packages/contracts');
const require = createRequire(join(contracts, 'package.json'));
const Schema = await import(pathToFileURL(require.resolve('effect/Schema')).href);
const {OrchestrationV2RpcSchemas, OrchestrationV2GetThreadProjectionError} =
  await import(pathToFileURL(join(contracts, 'src/orchestrationV2.ts')).href);
const {input, output} = OrchestrationV2RpcSchemas.getTurnItem;
const witness = JSON.parse(readFileSync(0, 'utf8'));
function exact(schema, value) {
  const codec = Schema.toCodecJson(schema);
  assert.deepEqual(
    Schema.encodeSync(codec)(Schema.decodeUnknownSync(codec, {onExcessProperty:'error'})(value)),
    value
  );
}
assert.equal(witness.success.length, 3);
const kinds = [];
for (const row of witness.success) {
  exact(input, row.input);
  exact(output, row.result);
  assert.equal(row.input.threadId, witness.success[0].input.threadId);
  if (row.result.item !== null) {
    assert.equal(row.result.item.id, row.input.itemId);
    assert.equal(row.result.item.threadId, row.input.threadId);
  }
  kinds.push(row.result.item?.type ?? 'missing');
}
assert.deepEqual(kinds.sort(), ['assistant_message', 'missing', 'user_message']);
assert.notEqual(witness.failure.input.threadId, witness.success[0].input.threadId);
exact(input, witness.failure.input);
exact(OrchestrationV2GetThreadProjectionError, witness.failure.error);
assert.equal(witness.failure.error.threadId, witness.failure.input.threadId);
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("witness_log", type=Path)
    parser.add_argument("pinned_source", type=Path)
    args = parser.parse_args()
    source = args.pinned_source.resolve()
    git = ["git", "-C", str(source)]
    head = subprocess.check_output([*git, "rev-parse", "HEAD"], text=True, timeout=5)
    if head.strip() != PINNED:
        raise SystemExit("Use a separate checkout of the pinned original commit.")
    subprocess.run(
        [*git, "diff", "--quiet", "HEAD", "--", "packages/contracts/src"],
        check=True,
        timeout=5,
    )
    with args.witness_log.open("rb") as handle:
        raw = handle.read(LIMIT + 1)
    if len(raw) > LIMIT:
        raise SystemExit("The synthetic test witness log is too large.")
    rows = [
        line[len(MARKER) :]
        for line in raw.decode().splitlines()
        if line.startswith(MARKER)
    ]
    if len(rows) != 1:
        raise SystemExit("Expected one synthetic test witness line.")
    witness = json.loads(rows[0])
    subprocess.run(
        ["node", "--input-type=module", "--eval", CHECK, str(source)],
        input=json.dumps(witness),
        text=True,
        check=True,
        timeout=15,
    )
    print("Pinned original getTurnItem codecs matched the retained loopback witness.")


if __name__ == "__main__":
    main()
