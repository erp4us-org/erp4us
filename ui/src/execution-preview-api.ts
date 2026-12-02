import { computed, inject, Injectable } from '@angular/core';
import { ArticleApi, isArticleId } from './article-api';
import { readBoundedJson } from './bounded-json';
import { BrowserIdentity } from './browser-identity';
import { executionMessages } from './execution-preview-messages';
import { Preferences } from './preferences';

export const runPins = ['NM-1100', 'NM-1200', 'NM-1000'] as const;
export const isPreviewProduct = (sku: string, revision: string) =>
  sku === 'NM-1000' && revision === 'A';

@Injectable({ providedIn: 'root' })
export class ExecutionPreview {
  private readonly identity = inject(BrowserIdentity);
  private readonly api = inject(ArticleApi);
  private readonly preferences = inject(Preferences);
  readonly enabled = this.identity.executionPreview;
  readonly texts = computed(() => executionMessages[this.preferences.locale()]);
  readonly access = computed(() => {
    const grant = this.api.grant();
    const context = this.api.scopedContext();
    if (!this.enabled() || !this.api.freshCredential() || !grant) return null;
    const has = (permission: string) => grant.permissions.includes(permission);
    const readiness =
      has('inventory.material-plan.read') &&
      has('inventory.production-readiness.read');
    const runRead = has('manufacturing.production-run.read');
    const salesRead = has('sales.order.read');
    return {
      context,
      headers: this.api.requestHeaders(),
      readiness,
      runRead,
      salesRead,
      release:
        readiness && runRead && has('manufacturing.production-run.release'),
      complete: runRead && has('manufacturing.production-run.complete'),
      dispatch:
        salesRead &&
        has('inventory.reservation.read') &&
        has('sales.order.dispatch'),
    };
  });
  credentialStillCurrent() {
    return this.api.credentialStillCurrent();
  }
}

export type ExecutionAccess = NonNullable<
  ReturnType<ExecutionPreview['access']>
>;

export class ExecutionHttpError extends Error {
  constructor(
    readonly status: number,
    readonly code?: string,
  ) {
    super('Execution preview owner request failed');
  }
}

export class ExecutionCommand<T extends object> {
  readonly id = crypto.randomUUID();

  constructor(readonly payload: T) {}

  body() {
    return { ...this.payload, command_id: this.id };
  }
}

export async function ownerRequest<T>(
  path: string,
  headers: Record<string, string>,
  signal: AbortSignal,
  decode: (body: unknown) => T,
  body?: object,
): Promise<T> {
  const response = await fetch(path, {
    method: body === undefined ? 'GET' : 'POST',
    headers:
      body === undefined
        ? headers
        : { ...headers, 'Content-Type': 'application/json' },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.any([signal, AbortSignal.timeout(8000)]),
    cache: 'no-store',
    redirect: 'error',
  });
  if (!response.ok) {
    const conflict =
      response.status === 409
        ? record(await readBoundedJson(response, 1024).catch(() => null))
        : null;
    throw new ExecutionHttpError(
      response.status,
      typeof conflict?.['code'] === 'string' ? conflict['code'] : undefined,
    );
  }
  return decode(await readBoundedJson(response, 16384));
}

export function ownerIssue(error: unknown) {
  if (!(error instanceof ExecutionHttpError)) return 'unavailable';
  if (error.status === 401 || error.status === 403) return 'denied';
  if (error.status === 404) return 'absent';
  if (error.status === 409) return 'conflict';
  return 'unavailable';
}

export function record(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    ? Object.fromEntries(Object.entries(value))
    : null;
}

export const ownerId = (value: unknown): value is string =>
  typeof value === 'string' &&
  isArticleId(value) &&
  value === value.toLowerCase() &&
  value !== '00000000-0000-0000-0000-000000000000';
export const measuredPieces = (value: unknown): value is string =>
  typeof value === 'string' && /^(?:0|[1-9][0-9]{0,5}|1000000)$/.test(value);
export const dispatchPieces = (value: unknown): value is string =>
  typeof value === 'string' && /^(?:[1-9][0-9]{0,2}|1000)$/.test(value);
export const ownerTime = (value: unknown): value is string =>
  typeof value === 'string' &&
  /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|\+00:00)$/.test(value) &&
  Number.isFinite(Date.parse(value));

export interface LineRef {
  order: string;
  line: string;
}

export interface RunRef extends LineRef {
  sku: (typeof runPins)[number];
  plan: string | null;
}

interface RunInput {
  sku: string;
  revision: string | null;
}

export const inputPin = ({ sku, revision }: RunInput) =>
  revision === null ? sku : `${sku}/${revision}`;

interface RunEvidence<T> {
  plan: string;
  output: string;
  inputs: T[];
}

interface HeldInput extends RunInput {
  required: string;
  held: string;
  missing: string;
}

export interface Readiness extends RunEvidence<HeldInput> {
  state: 'ready' | 'blocked';
  observed: string;
}

interface QuantifiedInput extends RunInput {
  pieces: string;
}

export interface ReleasedRun extends RunEvidence<QuantifiedInput> {
  id: string;
}

export interface RecordedRun extends ReleasedRun {
  completion: string;
}

export interface MeasuredRun {
  run_id: string;
  unit: 'EA';
  output_pieces: string;
  inputs: QuantifiedInput[];
}

function positivePieces(value: unknown): value is string {
  return measuredPieces(value) && value !== '0';
}

function runEvidence<T extends RunInput>(
  raw: unknown,
  ref: RunRef,
  decode: (row: Record<string, unknown>, pin: RunInput) => T,
) {
  const value = record(raw);
  if (
    !value ||
    value['order_id'] !== ref.order ||
    value['line_id'] !== ref.line ||
    value['sku'] !== ref.sku ||
    value['revision'] !== 'A' ||
    value['unit'] !== 'EA' ||
    !ownerId(value['plan_id']) ||
    (ref.plan !== null && value['plan_id'] !== ref.plan) ||
    !positivePieces(value['output_pieces']) ||
    !Array.isArray(value['inputs']) ||
    value['inputs'].length < 1 ||
    value['inputs'].length > 32
  )
    throw new Error('Unverified run evidence');
  const inputs = value['inputs'].map((rawInput: unknown) => {
    const row = record(rawInput);
    const sku = row?.['sku'];
    const revision = row?.['revision'];
    if (
      !row ||
      typeof sku !== 'string' ||
      !/^[A-Z0-9-]{1,64}$/.test(sku) ||
      (revision !== null &&
        (typeof revision !== 'string' ||
          !/^[A-Za-z0-9._-]{1,32}$/.test(revision)))
    )
      throw new Error('Unverified input pin');
    return decode(row, { sku, revision });
  });
  if (new Set(inputs.map(inputPin)).size !== inputs.length)
    throw new Error('Duplicate input pin');
  return {
    value,
    plan: value['plan_id'],
    output: value['output_pieces'],
    inputs,
  };
}

export function decodeReadiness(raw: unknown, ref: RunRef): Readiness {
  const { value, plan, output, inputs } = runEvidence(raw, ref, (row, pin) => {
    const required = row['required_pieces'];
    const held = row['held_pieces'];
    const missing = row['missing_pieces'];
    if (
      !positivePieces(required) ||
      !measuredPieces(held) ||
      !measuredPieces(missing) ||
      Number(required) - Number(held) !== Number(missing)
    )
      throw new Error('Unverified held quantities');
    return { ...pin, required, held, missing };
  });
  const state = inputs.some((item) => item.missing !== '0')
    ? 'blocked'
    : 'ready';
  const observed = value['observed_at'];
  if (value['state'] !== state || !ownerTime(observed))
    throw new Error('Unverified readiness state');
  return { plan, output, state, observed, inputs };
}

function runQuantities(raw: unknown, ref: RunRef) {
  return runEvidence(raw, ref, (row, pin) => {
    const pieces = row['pieces'];
    if (!positivePieces(pieces)) throw new Error('Unverified run quantity');
    return { ...pin, pieces };
  });
}

export function decodeRelease(raw: unknown, ref: RunRef): ReleasedRun {
  const { value, plan, output, inputs } = runQuantities(raw, ref);
  if (
    value['state'] !== 'released' ||
    !ownerId(value['run_id']) ||
    !ownerTime(value['released_at'])
  )
    throw new Error('Unverified release');
  return { id: value['run_id'], plan, output, inputs };
}

export function decodeCompletion(
  raw: unknown,
  ref: RunRef,
  release: ReleasedRun,
): RecordedRun {
  const { value, plan, output, inputs } = runQuantities(raw, ref);
  const measured = new Map(inputs.map((row) => [inputPin(row), row.pieces]));
  if (
    value['state'] !== 'completion_recorded' ||
    !ownerId(value['completion_id']) ||
    !ownerTime(value['recorded_at']) ||
    value['run_id'] !== release.id ||
    plan !== release.plan ||
    output !== release.output ||
    inputs.length !== release.inputs.length ||
    release.inputs.some((row) => measured.get(inputPin(row)) !== row.pieces)
  )
    throw new Error('Unverified completion');
  return {
    id: release.id,
    completion: value['completion_id'],
    plan,
    output,
    inputs,
  };
}
