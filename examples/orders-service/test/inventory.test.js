import test from 'node:test';
import assert from 'node:assert';
import { reserve, stockValue } from '../src/inventory.js';

test('reserve takes from batches in order', () => {
  assert.deepEqual(reserve([{ id: 'b1', available: 2 }, { id: 'b2', available: 5 }], 4), [{ id: 'b1', n: 2 }, { id: 'b2', n: 2 }]);
});
test('reserve throws when stock is short', () => assert.throws(() => reserve([{ id: 'b1', available: 1 }], 2)));
test('stockValue sums price times count', () => assert.equal(stockValue([{ price: 2, count: 3 }]), 6));
