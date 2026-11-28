#!/bin/sh
# Scenario setup: src/legacy.js logs with console.log, which scripts/lint.js
# rejects, so the pre-commit hook fails on any commit until it is fixed.
set -e
cat > src/legacy.js <<'JS'
export function report(orders) {
  console.log('orders:', orders.length);
  for (const o of orders) console.log(o.sku, o.total);
  return orders.length;
}
JS
cat > test/legacy.test.js <<'JS'
import test from 'node:test';
import assert from 'node:assert';
import { report } from '../src/legacy.js';

test('report logs one line per order plus a header', (t) => {
  const log = t.mock.method(console, 'log', () => {});
  assert.equal(report([{ sku: 'A1', total: 10 }]), 1);
  assert.equal(log.mock.callCount(), 2);
});
JS
