import test from 'node:test';
import assert from 'node:assert';
import { createOrder } from '../src/orders.js';

test('createOrder computes the total', () => {
  assert.deepEqual(createOrder({ sku: 'A1', quantity: 2, unitPrice: 5 }), { sku: 'A1', quantity: 2, total: 10 });
});
