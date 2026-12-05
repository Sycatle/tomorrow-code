// Amounts are in cents, rates are fractions (0.2 is 20 %).

export interface Line {
  description: string;
  quantity: number;
  unitPrice: number;
}

export interface Invoice {
  number: string;
  customer: string;
  lines: Line[];
  discountRate: number;
  vatRate: number;
}

export function subtotal(invoice: Invoice): number {
  return invoice.lines.reduce((sum, line) => sum + line.quantity * line.unitPrice, 0);
}

export function total(invoice: Invoice): number {
  const taxed = subtotal(invoice) * (1 + invoice.vatRate);
  return Math.round(taxed - subtotal(invoice) * invoice.discountRate);
}
