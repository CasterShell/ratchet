import { calcTotal } from './pricing.js';

export function createOrder({ sku, quantity, unitPrice }) {
  return { sku, quantity, total: calcTotal(unitPrice, quantity, 0) };
}
