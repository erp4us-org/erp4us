// Read-only reconciliation of the fresh, browser-created NovaMotion scenario.
const { strictEqual } = require("node:assert/strict");
const assertEqual = (expected, actual, label) =>
  strictEqual(actual, expected, label);

const scope = {
  tenantId: "ddcae139-c1e8-47d2-8b48-349cb6f30ce5",
  organizationId: "3e793fb5-75a7-45f6-8f66-45a58fcec674",
};
const warehouse = {
  ...scope,
  warehouseId: "49e7372b-0b8d-4363-b610-99ce38348825",
};
const actors = {
  "purchase-receipt": "cfae7a34-3603-44de-8c78-0e83fb4666e8",
  "production-posting": "77fdd437-656f-4696-9dbb-fc948592ee30",
  "dispatch-posting": "e10bb4e1-669c-46c9-94c9-a5b00b6d6851",
};
const match = (prefix, values) =>
  Object.fromEntries(
    Object.entries(values).map(([field, value]) => [
      `${prefix}.${field}`,
      value,
    ]),
  );
const skuQuantities = {
  "NM-1000": {
    "NM-1000": 10,
    "NM-1100": -10,
    "NM-1200": -10,
    "NM-RAIL": -20,
    "NM-SENSOR": -20,
    "NM-CABLE": -10,
    "NM-PACK": -10,
  },
  "NM-1100": {
    "NM-1100": 10,
    "NM-ENDPLATE": -20,
    "NM-PROFILE": -20,
    "NM-SCREW": -120,
  },
  "NM-1200": {
    "NM-1200": 10,
    "NM-MOTOR": -10,
    "NM-COUPLING": -10,
    "NM-SPINDLE": -10,
  },
};
const skuSet = [...new Set(Object.values(skuQuantities).flatMap(Object.keys))];
const inventory = connect(inventoryUri);
const reservation = inventory.reservations.findOne(match("_id", scope));
assertEqual(1, inventory.reservations.countDocuments(match("_id", scope)));
assertEqual(10, reservation.requested);
assertEqual(0, reservation.reserved);
assertEqual(0, reservation.outstanding);
const posting = inventory.dispatch_stock_postings.findOne({
  _id: reservation._id,
});
assertEqual(
  1,
  inventory.dispatch_stock_postings.countDocuments(match("_id", scope)),
);
assertEqual(reservation.dispatchPostingId, posting.postingId);

const counts = {
  "purchase-receipt": 0,
  "production-posting": 0,
  "dispatch-posting": 0,
};
for (const sku of skuSet) {
  const key = {
    ...warehouse,
    catalogSku: sku,
    productRevision: sku in skuQuantities ? "A" : null,
    unit: "EA",
  };
  const balance = inventory.balances.findOne({ _id: key });
  assertEqual(0, balance.onHand, `${sku}: physical balance`);
  assertEqual(0, balance.available, `${sku}: free balance`);
  const movements = inventory.stock_movements
    .find({ "_id.stock": key })
    .toArray();
  assertEqual(
    0,
    movements.reduce((sum, movement) => sum + Number(movement.quantity), 0),
    `${sku}: ledger`,
  );
  for (const [run, effect] of Object.entries(skuQuantities)) {
    const recorded = movements.filter(
      ({ _id }) => _id.kind === "production-posting" && _id.sku === run,
    );
    const expected = effect[sku];
    assertEqual(
      expected === undefined ? 0 : 1,
      recorded.length,
      `${run}: ${sku} movement count`,
    );
    if (expected !== undefined)
      assertEqual(expected, recorded[0].quantity, `${run}: ${sku} quantity`);
  }
  for (const movement of movements) {
    const kind = movement._id.kind;
    if (Object.hasOwn(counts, kind)) {
      counts[kind]++;
      assertEqual(actors[kind], movement.actor, `${sku}: ${kind} actor`);
    }
    if (kind === "dispatch-posting") {
      assertEqual("NM-1000", sku);
      assertEqual(-10, movement.quantity);
      assertEqual(posting.postingId, movement.postingId);
    }
  }
}
assertEqual(7, counts["purchase-receipt"], "receipt movement count");
assertEqual(15, counts["production-posting"], "production movement count");
assertEqual(1, counts["dispatch-posting"], "dispatch movement count");
assertEqual(
  5,
  inventory.purchase_receipt_lines.countDocuments({
    ...match("_id", scope),
    "allocation.open": 0,
  }),
);
assertEqual(
  5,
  inventory.purchase_receipt_lines.countDocuments(match("_id", scope)),
);
assertEqual(
  3,
  inventory.production_stock_postings.countDocuments(match("_id", scope)),
);
assertEqual(
  2,
  inventory.production_hold_consumptions.countDocuments(match("_id", scope)),
);
assertEqual(
  0,
  inventory.balances.countDocuments({
    ...match("_id", warehouse),
    $or: [{ onHand: { $lt: 0 } }, { available: { $lt: 0 } }],
  }),
);
print(
  "Inventory reconciled: seven receipt lots, three production postings, one dispatch of ten, zero remaining scenario stock or holds.",
);
