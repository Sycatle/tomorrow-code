import assert from "node:assert/strict";
import { test } from "node:test";
import { type Invoice, subtotal, total } from "./invoice.ts";

const invoice = (discountRate: number): Invoice => ({
  number: "INV-0042",
  customer: "Larkspur Bakery",
  lines: [
    { description: "Design sprint", quantity: 2, unitPrice: 5000 },
    { description: "Hosting, one month", quantity: 1, unitPrice: 2000 },
  ],
  discountRate,
  vatRate: 0.2,
});

test("subtotal adds every line", () => {
  assert.equal(subtotal(invoice(0)), 12000);
});

test("total adds VAT", () => {
  assert.equal(total(invoice(0)), 14400);
});

test("discount applies before VAT", () => {
  assert.equal(total(invoice(0.1)), 12960);
});

test("total rounds to the cent", () => {
  assert.equal(total({ ...invoice(0.15), vatRate: 0.055 }), 10761);
});
