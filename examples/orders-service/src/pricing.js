export function calcTotal(unitPrice, quantity, discountPct = 0) {
  const gross = unitPrice * quantity;
  return gross - gross * (discountPct / 100);
}
