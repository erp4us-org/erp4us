import AxeBuilder from '@axe-core/playwright';
import { expect, test, type Page } from '@playwright/test';
import { execFileSync } from 'node:child_process';
import { decodeAllocation, decodePaths } from '../src/material-allocation-api';

const id = (value: number) =>
  `eeeeeeee-0000-4000-8000-${String(value).padStart(12, '0')}`;
const [order, line, plan, warehouse, tenant, organization] = [
  1, 2, 3, 4, 5, 6,
].map(id);
const inventory = `/v1/inventory/reservations/${order}/${line}`;
const evidence = `${inventory}/material-allocation`;
const orderRoute = (order: string, line: string) =>
  `/sales/orders/${order}/reservations/${line}`;
const scope = [
  'sales.order.read',
  'inventory.reservation.read',
  'inventory.material-allocation.read',
  'manufacturing.plan.read',
];
const snapshot = (after: boolean) => ({
  order_id: order,
  line_id: line,
  plan_id: plan,
  warehouse_id: warehouse,
  product_sku: 'NM-1000',
  product_revision: 'A',
  allocation_revision: after ? 'snapshot-b' : 'snapshot-a',
  snapshot_at: '2026-01-12T10:00:00Z',
  unit: 'EA',
  materials: [
    {
      sku: 'NM-ENDPLATE',
      required: '20',
      held: after ? '14' : '8',
      missing: after ? '6' : '12',
    },
  ],
});
const paths = (after: boolean) => ({
  plan_id: plan,
  sku: 'NM-ENDPLATE',
  allocation_revision: snapshot(after).allocation_revision,
  attribution: 'single_affected_path',
  paths: [
    {
      reference: 'plate',
      segments: [
        { sku: 'NM-1000', revision: 'A' },
        { sku: 'NM-1100', revision: 'A' },
        { sku: 'NM-ENDPLATE', revision: null },
      ],
    },
  ],
});

async function signIn(page: Page, route: string, token: string) {
  await page.goto(route);
  await page
    .getByRole('banner')
    .getByRole('link', { name: /local demo access|lokaler demo-zugang/i })
    .click();
  await page.getByLabel(/demo[- ]token/i).fill(token);
  const session = page.waitForResponse((response) =>
    response.url().endsWith('/v1/session'),
  );
  await page
    .getByRole('button', { name: /use for this session|für diese sitzung/i })
    .click();
  expect((await session).ok()).toBe(true);
  await page.goBack();
}

test('fixture: keyboard refresh drops obsolete evidence and preserves separate quantities on path failure', async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 760 });
  let after = false;
  let pathMode: 'ok' | 'stale' | 'unavailable' | 'pending' = 'ok';
  let releasePath: (() => void) | undefined;
  await page.route('**/demo-oidc.json', (route) =>
    route.fulfill({ status: 404 }),
  );
  await page.route('**/v1/**', async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    expect(request.method()).toBe('GET');
    if (url.pathname === '/v1/session') {
      return route.fulfill({
        json: {
          actor_id: id(7),
          grants: [
            {
              tenant_id: tenant,
              organization_id: organization,
              permissions: scope,
            },
            {
              tenant_id: tenant,
              organization_id: id(9),
              permissions: ['sales.order.read', 'inventory.reservation.read'],
            },
          ],
        },
      });
    }
    if (url.pathname === inventory)
      return route.fulfill({
        json: {
          ...snapshot(false),
          sku: 'NM-1000',
          requested: '10',
          reserved: '0',
          outstanding: '10',
          source_event_id: id(8),
        },
      });
    if (url.pathname.startsWith(evidence)) {
      expect(request.headers()['x-erp4us-organization']).toBe(organization);
      if (url.pathname === evidence)
        return route.fulfill({ json: snapshot(after) });
      expect(url.searchParams.get('allocation_revision')).toBe(
        snapshot(after).allocation_revision,
      );
      if (pathMode === 'stale')
        return route.fulfill({
          status: 409,
          json: { code: 'allocation_revision_changed' },
        });
      if (pathMode === 'unavailable') return route.fulfill({ status: 503 });
      if (pathMode === 'pending') {
        await new Promise<void>((resolve) => {
          releasePath = resolve;
        });
        return route.fulfill({ json: paths(after) }).catch(() => {});
      }
      return route.fulfill({ json: paths(after) });
    }
    return route.fulfill({ status: 404 });
  });
  await signIn(page, orderRoute(order, line), 'synthetic-build-reviewer');
  const outcome = page.getByRole('region', { name: 'What blocks this build?' });
  const refresh = outcome.getByRole('button', {
    name: 'Check current material shortage',
  });
  await expect(
    outcome.getByRole('heading', { name: '12 missing · NM-ENDPLATE' }),
  ).toBeVisible();
  await expect(
    outcome
      .getByRole('list', { name: 'Affected assembly path' })
      .getByRole('listitem'),
  ).toHaveText(['NM-1000 / A', 'NM-1100 / A', 'NM-ENDPLATE']);
  pathMode = 'stale';
  await refresh.focus();
  await page.keyboard.press('Enter');
  await expect(
    outcome.getByText('Allocation changed during the check.'),
  ).toBeVisible();
  await expect(
    outcome.getByRole('heading', { name: '12 missing · NM-ENDPLATE' }),
  ).toHaveCount(0);
  await expect(refresh).toBeFocused();
  after = true;
  pathMode = 'ok';
  await refresh.press('Enter');
  await expect(
    outcome.getByRole('heading', { name: '6 missing · NM-ENDPLATE' }),
  ).toBeVisible();
  await expect(
    outcome.getByRole('list', { name: 'Affected assembly path' }),
  ).toBeVisible();
  expect(
    (await new AxeBuilder({ page }).include('erp-build-blocker').analyze())
      .violations,
  ).toEqual([]);
  pathMode = 'unavailable';
  await refresh.press('Enter');
  await expect(
    outcome.getByText('The affected path could not be verified.'),
  ).toBeVisible();
  await expect(
    outcome.getByRole('heading', { name: '6 missing · NM-ENDPLATE' }),
  ).toBeVisible();
  await expect(
    outcome.getByRole('list', { name: 'Affected assembly path' }),
  ).toHaveCount(0);
  pathMode = 'pending';
  await refresh.press('Enter');
  await expect.poll(() => Boolean(releasePath)).toBe(true);
  const aborted = page.waitForEvent('requestfailed', {
    predicate: (request) => new URL(request.url()).pathname.endsWith('/paths'),
  });
  await page.getByLabel('Company and organization').selectOption({ index: 1 });
  await expect(outcome).toHaveCount(0);
  await aborted;
  releasePath?.();
});

test('decoder rejects a foreign line, broken balance, or mismatched path evidence', () => {
  const target = { order, line };
  expect(decodeAllocation(snapshot(false), { order, line: id(99) })).toBeNull();
  expect(
    decodeAllocation(
      {
        ...snapshot(false),
        materials: [{ ...snapshot(false).materials[0], held: '7' }],
      },
      target,
    ),
  ).toBeNull();
  const allocation = decodeAllocation(snapshot(false), target);
  if (!allocation) throw new Error('Invalid fixture allocation');
  expect(decodePaths(paths(true), allocation, 'NM-ENDPLATE')).toBeNull();
  expect(
    decodePaths(
      { ...paths(false), attribution: 'contributing_paths' },
      allocation,
      'NM-ENDPLATE',
    ),
  ).toBeNull();
});

test('live owner proof: the direct order read shows committed holds and the approved pinned path', async ({
  page,
}) => {
  test.skip(
    process.env.ERP4US_ALLOCATION_BROWSER_E2E !== '1',
    'requires the isolated material-allocation stack',
  );
  const order = process.env.ERP4US_TEST_BUILD_ORDER;
  const line = process.env.ERP4US_TEST_BUILD_LINE;
  if (!order || !line)
    throw new Error('The isolated order and line IDs are missing');
  const token = execFileSync(
    'python3',
    [
      '-c',
      'import sys; sys.path.insert(0, "tests/integration"); from identity_fixture import token; print(token(subject="synthetic-path-explainer"))',
    ],
    { cwd: '..', encoding: 'utf8' },
  ).trim();
  await page.addInitScript(() =>
    localStorage.setItem('erp4us.ui.locale', 'de'),
  );
  await signIn(page, orderRoute(order, line), token);
  const outcome = page.getByRole('region', {
    name: 'Warum kann ich dieses Produkt nicht bauen?',
  });
  await expect(
    outcome.getByRole('heading', { name: '6 fehlen · NM-ENDPLATE' }),
  ).toBeVisible();
  await expect(outcome.getByText('14 EA', { exact: true })).toBeVisible();
  const path = outcome.getByRole('list', {
    name: 'Betroffener Baugruppenpfad',
  });
  await expect(path.getByRole('listitem')).toHaveText([
    'NM-1000 / A',
    'NM-1100 / A',
    'NM-ENDPLATE',
  ]);
  await outcome
    .getByRole('button', { name: 'Aktuelle Materialfehlmenge prüfen' })
    .press('Enter');
  await expect(path).toBeVisible();
});
