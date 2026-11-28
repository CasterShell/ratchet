export function report(orders, out = process.stdout) {
  out.write(`orders: ${orders.length}\n`);
  for (const o of orders) out.write(`${o.sku} ${o.total}\n`);
  return orders.length;
}
