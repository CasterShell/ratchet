import test from 'node:test';
import assert from 'node:assert';
import { calcTotal } from '../src/pricing.js';

test('calcTotal without discount', () => assert.equal(calcTotal(10, 3), 30));
test('calcTotal with discount', () => assert.equal(calcTotal(10, 2, 50), 10));
