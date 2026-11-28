export function reserve(batches, qty) {
  let remaining = qty;
  const taken = [];
  for (const b of batches) {
    if (remaining <= 0) break;
    const n = Math.min(b.available, remaining);
    taken.push({ id: b.id, n });
    remaining -= n;
  }
  if (remaining > 0) throw new Error('insufficient stock');
  return taken;
}

export function stockValue(items) {
  return items.reduce((sum, i) => sum + i.price * i.count, 0);
}
