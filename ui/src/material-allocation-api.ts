import { readBoundedJson } from './bounded-json';

export interface OrderLine {
  order: string;
  line: string;
}

export interface MaterialHold {
  sku: string;
  required: string;
  held: string;
  missing: string;
}

export interface AllocationSnapshot {
  plan: string;
  product: string;
  productRevision: string;
  revision: string;
  asOf: string;
  materials: MaterialHold[];
}

interface Segment {
  sku: string;
  revision: string | null;
}

export interface ShortagePaths {
  attribution: 'single_affected_path' | 'contributing_paths';
  paths: { reference: string; segments: Segment[] }[];
}

export type OwnerRead<T> =
  | { status: 'ok'; data: T }
  | { status: 'denied' | 'unknown' | 'unavailable' | 'stale' };

const ownObject = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);
const matches = (value: unknown, pattern: RegExp): value is string =>
  typeof value === 'string' && pattern.test(value);
const skuPattern = /^[A-Z0-9-]{1,64}(?![\s\S])/;
const revisionPattern = /^[A-Za-z0-9._-]{1,32}(?![\s\S])/;
const balancePattern = /^(?:0|[1-9][0-9]{0,5}|1000000)(?![\s\S])/;
const uuid = (value: unknown): value is string =>
  matches(value, /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}(?![\s\S])/) &&
  value !== '00000000-0000-0000-0000-000000000000';

export function validOrderLine(target: OrderLine): boolean {
  return uuid(target.order) && uuid(target.line);
}

function utc(value: unknown): value is string {
  if (
    !matches(
      value,
      /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?Z(?![\s\S])/,
    )
  )
    return false;
  const instant = new Date(value);
  return (
    Number.isFinite(instant.getTime()) &&
    instant.toISOString().slice(0, 19) === value.slice(0, 19)
  );
}

export function decodeAllocation(
  body: unknown,
  target: OrderLine,
): AllocationSnapshot | null {
  if (!ownObject(body)) return null;
  const {
    order_id,
    line_id,
    plan_id,
    warehouse_id,
    product_sku,
    product_revision,
    allocation_revision,
    snapshot_at,
    unit,
    materials,
  } = body;
  if (
    order_id !== target.order ||
    line_id !== target.line ||
    !uuid(plan_id) ||
    !uuid(warehouse_id) ||
    !matches(product_sku, skuPattern) ||
    !matches(product_revision, revisionPattern) ||
    !matches(allocation_revision, /^[A-Za-z0-9._-]{1,64}(?![\s\S])/) ||
    !utc(snapshot_at) ||
    unit !== 'EA' ||
    !Array.isArray(materials) ||
    materials.length > 256
  )
    return null;
  const heldRows: MaterialHold[] = [];
  let previous = '';
  for (const value of materials as unknown[]) {
    if (!ownObject(value)) return null;
    const { sku, required, held, missing } = value;
    if (
      !matches(sku, skuPattern) ||
      sku <= previous ||
      !matches(required, balancePattern) ||
      required === '0' ||
      !matches(held, balancePattern) ||
      !matches(missing, balancePattern) ||
      BigInt(required) !== BigInt(held) + BigInt(missing)
    )
      return null;
    previous = sku;
    heldRows.push({ sku, required, held, missing });
  }
  return {
    plan: plan_id,
    product: product_sku,
    productRevision: product_revision,
    revision: allocation_revision,
    asOf: snapshot_at,
    materials: heldRows,
  };
}

export function decodePaths(
  body: unknown,
  allocation: AllocationSnapshot,
  sku: string,
): ShortagePaths | null {
  if (!ownObject(body)) return null;
  const { plan_id, allocation_revision, attribution, paths } = body;
  if (
    plan_id !== allocation.plan ||
    allocation_revision !== allocation.revision ||
    body['sku'] !== sku ||
    (attribution !== 'single_affected_path' &&
      attribution !== 'contributing_paths') ||
    !Array.isArray(paths) ||
    paths.length > 256 ||
    (attribution === 'single_affected_path'
      ? paths.length !== 1
      : paths.length < 2)
  )
    return null;
  const references = new Set<string>();
  const evidence: ShortagePaths['paths'] = [];
  for (const value of paths as unknown[]) {
    if (!ownObject(value)) return null;
    const { reference, segments } = value;
    if (
      !matches(reference, /^[A-Za-z0-9._-]{1,80}(?![\s\S])/) ||
      references.has(reference) ||
      !Array.isArray(segments) ||
      segments.length < 2 ||
      segments.length > 17
    )
      return null;
    const items: Segment[] = [];
    for (const [i, item] of (segments as unknown[]).entries()) {
      if (!ownObject(item) || !matches(item['sku'], skuPattern)) return null;
      const revision = item['revision'];
      if (i === segments.length - 1) {
        if (item['sku'] !== sku || revision !== null) return null;
        items.push({ sku, revision: null });
      } else {
        if (!matches(revision, revisionPattern)) return null;
        if (
          i === 0 &&
          (item['sku'] !== allocation.product ||
            revision !== allocation.productRevision)
        )
          return null;
        items.push({ sku: item['sku'], revision });
      }
    }
    references.add(reference);
    evidence.push({ reference, segments: items });
  }
  return { attribution, paths: evidence };
}

type ReadAccess = { headers: Record<string, string>; signal: AbortSignal };
const url = (target: OrderLine) =>
  `/v1/inventory/reservations/${target.order}/${target.line}/material-allocation`;

async function read<T>(
  path: string,
  access: ReadAccess,
  limit: number,
  decode: (body: unknown) => T | null,
  checkObsolete = false,
): Promise<OwnerRead<T>> {
  try {
    const response = await fetch(path, {
      headers: access.headers,
      signal: AbortSignal.any([access.signal, AbortSignal.timeout(10_000)]),
      cache: 'no-store',
      redirect: 'error',
    });
    if (response.status === 403 || response.status === 401)
      return { status: 'denied' };
    if (response.status === 409 && checkObsolete) {
      const problem = await readBoundedJson(response, 1024);
      if (
        ownObject(problem) &&
        problem['code'] === 'allocation_revision_changed'
      )
        return { status: 'stale' };
    }
    if (response.status === 404 || response.status === 409)
      return { status: 'unknown' };
    if (!response.ok) return { status: 'unavailable' };
    const data = decode(await readBoundedJson(response, limit));
    return data ? { status: 'ok', data } : { status: 'unavailable' };
  } catch {
    return { status: 'unavailable' };
  }
}

export function readAllocation(target: OrderLine, access: ReadAccess) {
  return read(url(target), access, 64 * 1024, (body) =>
    decodeAllocation(body, target),
  );
}

export function readShortagePaths(
  target: OrderLine,
  access: ReadAccess,
  allocation: AllocationSnapshot,
  row: MaterialHold,
) {
  const query = new URLSearchParams({
    allocation_revision: allocation.revision,
  });
  return read(
    `${url(target)}/materials/${row.sku}/paths?${query}`,
    access,
    512 * 1024,
    (body) => decodePaths(body, allocation, row.sku),
    true,
  );
}
