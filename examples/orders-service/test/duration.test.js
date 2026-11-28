import test from 'node:test';
import assert from 'node:assert';
import { holdFor } from '../src/duration.js';

test('holdFor parses a duration', () => assert.equal(holdFor('2s'), 2000));
