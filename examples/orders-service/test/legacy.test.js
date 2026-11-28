import test from 'node:test';
import assert from 'node:assert';
import { report } from '../src/legacy.js';

test('report writes one line per order plus a header', () => {
  const lines = [];
  const n = report([{ sku: 'A1', total: 10 }], { write: (s) => lines.push(s) });
  assert.equal(n, 1);
  assert.equal(lines.length, 2);
});
