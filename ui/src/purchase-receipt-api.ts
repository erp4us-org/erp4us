import { readBoundedJson } from './bounded-json';

export interface ReceiptSourceLine {
  purchase_order_id: string;
  purchase_line_id: string;
  sku: string;
  revision: string | null;
  unit: 'EA';
  ordered_pieces: string;
}

export interface ReceiptAllocation {
  through_receipt_sequence: number;
  receipt_allocated_pieces: string;
  line_open_pieces: string;
  plan_held_pieces: string;
  plan_remaining_shortage_pieces: string;
}

export interface PrepareReceipt {
  pieces: string;
  acknowledged_receipt_id: string | null;
}

export interface ConfirmReceipt {
  receipt_id: string;
  pieces: string;
}

export interface PostedReceipt extends ConfirmReceipt {
  posted_at: string;
  allocation_after: ReceiptAllocation;
}

export type ReceiptIntent =
  | { state: 'prepared'; lot: ConfirmReceipt }
  | { state: 'confirmed'; receipt: PostedReceipt };

const object = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const matches = (v: unknown, pattern: RegExp): v is string =>
  typeof v === 'string' && pattern.test(v);
export const receiptId = (v: unknown): v is string =>
  matches(v, /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}(?![\s\S])/) &&
  v !== '00000000-0000-0000-0000-000000000000';
export const receiptPieces = (v: unknown): v is string =>
  matches(v, /^(?:[1-9][0-9]{0,5}|1000000)(?![\s\S])/);
const planPieces = (v: unknown): v is string => v === '0' || receiptPieces(v);
export const receiptLineKey = (line: ReceiptSourceLine) =>
  `${line.purchase_order_id}/${line.purchase_line_id}`;

export function receiptSource(
  body: unknown,
  plan: string,
): ReceiptSourceLine[] | null {
  if (
    !object(body) ||
    body['plan_id'] !== plan ||
    !Array.isArray(body['lines']) ||
    body['lines'].length < 1 ||
    body['lines'].length > 32
  )
    return null;
  const lines: ReceiptSourceLine[] = [];
  const seen = new Set<string>();
  for (const row of body['lines'] as unknown[]) {
    if (!object(row)) return null;
    const {
      purchase_order_id,
      purchase_line_id,
      sku,
      revision,
      unit,
      ordered_pieces,
    } = row;
    if (
      !receiptId(purchase_order_id) ||
      !receiptId(purchase_line_id) ||
      !matches(sku, /^[A-Z0-9-]{1,64}(?![\s\S])/) ||
      (revision !== null &&
        !matches(revision, /^[A-Za-z0-9._-]{1,32}(?![\s\S])/)) ||
      unit !== 'EA' ||
      !receiptPieces(ordered_pieces)
    )
      return null;
    // Keep only the narrow contract fields even if the server sends something else.
    const line = {
      purchase_order_id,
      purchase_line_id,
      sku,
      revision,
      unit,
      ordered_pieces,
    } as const;
    const key = receiptLineKey(line);
    if (seen.has(key)) return null;
    seen.add(key);
    lines.push(line);
  }
  return lines;
}

export function receiptAllocation(
  body: unknown,
  plan: string,
  source: ReceiptSourceLine,
): ReceiptAllocation | null {
  if (!object(body)) return null;
  const {
    plan_id,
    purchase_order_id,
    purchase_line_id,
    sku,
    revision,
    unit,
    through_receipt_sequence,
    receipt_allocated_pieces,
    line_open_pieces,
    plan_held_pieces,
    plan_remaining_shortage_pieces,
  } = body;
  if (
    plan_id !== plan ||
    purchase_order_id !== source.purchase_order_id ||
    purchase_line_id !== source.purchase_line_id ||
    sku !== source.sku ||
    revision !== source.revision ||
    unit !== source.unit ||
    typeof through_receipt_sequence !== 'number' ||
    !Number.isInteger(through_receipt_sequence) ||
    through_receipt_sequence < 1 ||
    through_receipt_sequence > 1_000_000 ||
    !receiptPieces(receipt_allocated_pieces) ||
    !planPieces(line_open_pieces) ||
    !planPieces(plan_held_pieces) ||
    !planPieces(plan_remaining_shortage_pieces) ||
    BigInt(receipt_allocated_pieces) + BigInt(line_open_pieces) !==
      BigInt(source.ordered_pieces)
  )
    return null;
  return {
    through_receipt_sequence,
    receipt_allocated_pieces,
    line_open_pieces,
    plan_held_pieces,
    plan_remaining_shortage_pieces,
  };
}

function receiptLot(
  body: Record<string, unknown>,
  line: ReceiptSourceLine,
): ConfirmReceipt | null {
  const { receipt_id, pieces } = body;
  return receiptId(receipt_id) &&
    receiptPieces(pieces) &&
    BigInt(pieces) <= BigInt(line.ordered_pieces)
    ? { receipt_id, pieces }
    : null;
}

export function postedReceipt(
  body: unknown,
  plan: string,
  line: ReceiptSourceLine,
): PostedReceipt | null {
  if (!object(body)) return null;
  const { posted_at } = body;
  const lot = receiptLot(body, line);
  const allocation_after = receiptAllocation(
    body['allocation_after'],
    plan,
    line,
  );
  if (
    !lot ||
    !allocation_after ||
    BigInt(allocation_after.receipt_allocated_pieces) < BigInt(lot.pieces) ||
    !matches(
      posted_at,
      /^\d{4}-\d{2}-\d{2}[Tt]\d{2}:\d{2}:\d{2}(?:\.\d{1,24})?(?:[Zz]|[+-]\d{2}:\d{2})(?![\s\S])/,
    ) ||
    !Number.isFinite(Date.parse(posted_at))
  )
    return null;
  return { ...lot, posted_at, allocation_after };
}

export function receiptIntent(
  body: unknown,
  plan: string,
  line: ReceiptSourceLine,
): ReceiptIntent | null {
  if (!object(body)) return null;
  if (body['state'] === 'prepared' && Object.keys(body).length === 3) {
    const lot = receiptLot(body, line);
    return lot && { state: 'prepared', lot };
  }
  if (body['state'] === 'confirmed' && Object.keys(body).length === 2) {
    const receipt = postedReceipt(body['receipt'], plan, line);
    return receipt && { state: 'confirmed', receipt };
  }
  return null;
}

export function sameReceipt(actual: ConfirmReceipt, expected: ConfirmReceipt) {
  return (
    actual.receipt_id === expected.receipt_id &&
    actual.pieces === expected.pieces
  );
}

export function matchesPreparation(
  intent: ReceiptIntent,
  command: PrepareReceipt,
) {
  const lot = intent.state === 'prepared' ? intent.lot : intent.receipt;
  return (
    lot.pieces === command.pieces &&
    lot.receipt_id !== command.acknowledged_receipt_id
  );
}

// Only take the owner contract's empty, non-cacheable 404 as a snapshot of
// absence. A proxy/error document is not a verified empty slot.
export async function receiptIntentAbsent(
  response: Response,
): Promise<boolean> {
  if (
    response.status !== 404 ||
    !response.headers
      .get('Cache-Control')
      ?.split(',')
      .some((value) => value.trim().toLowerCase() === 'no-store')
  )
    return false;
  // Absence is an empty 404 or the generic problem body with status 404.
  if (
    response.headers.get('Content-Type')?.split(';')[0].trim() ===
    'application/problem+json'
  ) {
    try {
      const problem = await readBoundedJson(response, 4096);
      return object(problem) && problem['status'] === 404;
    } catch {
      return false;
    }
  }
  const reader = response.body?.getReader();
  if (!reader) return true;
  try {
    return (await reader.read()).done;
  } finally {
    await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

export function receiptConflict(body: unknown) {
  switch (object(body) ? body['code'] : null) {
    case 'over_receipt':
      return 'receiptOver';
    case 'plan_ineligible':
      return 'receiptIneligible';
    case 'receipt_intent_changed':
    case 'receipt_intent_not_current':
      return 'receiptIntentMismatch';
    default:
      return null;
  }
}
