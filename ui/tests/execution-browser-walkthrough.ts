import { expect, type Browser, type Page } from '@playwright/test';
import { randomUUID } from 'node:crypto';

type Actor =
  'manufacturing-releaser' | 'manufacturing-completer' | 'sales-dispatcher';
type Login = (page: Page, actor: Actor) => Promise<void>;
type Run = 'NM-1100' | 'NM-1200' | 'NM-1000';

const inputs: Record<Run, Record<string, string>> = {
  'NM-1100': { 'NM-ENDPLATE': '20', 'NM-PROFILE': '20', 'NM-SCREW': '120' },
  'NM-1200': { 'NM-COUPLING': '10', 'NM-MOTOR': '10', 'NM-SPINDLE': '10' },
  'NM-1000': {
    'NM-1100': '10',
    'NM-1200': '10',
    'NM-CABLE': '10',
    'NM-PACK': '10',
    'NM-RAIL': '20',
    'NM-SENSOR': '20',
  },
};

const runPanel = (page: Page, sku: Run) =>
  page.getByTestId(`execution-${sku}-A`);

function ownerResponse(page: Page, method: 'GET' | 'POST', path: string) {
  return page.waitForResponse(
    (response) =>
      new URL(response.url()).pathname === path &&
      response.request().method() === method,
  );
}

function ownerOrigin(service: 'INVENTORY' | 'MANUFACTURING' | 'SALES') {
  const port = process.env[`ERP4US_${service}_PORT`];
  if (!port || !/^[1-9]\d{3,4}$/.test(port) || Number(port) > 65535)
    throw new Error(`The isolated ${service} loopback port is required`);
  return `http://127.0.0.1:${port}`;
}

export function executionWalkthrough(
  browser: Browser,
  login: Login,
  origin: string,
  order: string,
  line: string,
) {
  const reservationPath = `/v1/inventory/reservations/${order}/${line}`;
  const runPath = (sku: Run) =>
    `/v1/manufacturing/orders/${order}/lines/${line}/production-runs/${sku}/A`;
  const dispatchPath = `/v1/sales/orders/${order}/lines/${line}/dispatch`;
  const inventoryReadiness = `${ownerOrigin('INVENTORY')}${reservationPath}/material-plan/execution-readiness/NM-1100/A`;
  const frameRelease = `${ownerOrigin('MANUFACTURING')}${runPath('NM-1100')}/release`;
  const frameCompletion = `${ownerOrigin('MANUFACTURING')}${runPath('NM-1100')}/completion`;
  const salesDispatch = `${ownerOrigin('SALES')}${dispatchPath}`;
  const foreignSelectors = [
    ['X-Erp4us-Tenant', 'a260610d-ebcf-4bb7-b871-9d221ace30a8'],
    ['X-Erp4us-Organization', '2886c61e-85d8-4688-813a-b59c6641f9f8'],
  ];
  const salesRow = (page: Page) =>
    page.getByRole('row').filter({ hasText: order });

  async function asActor<T>(
    actor: Actor,
    action: (page: Page, headers: Record<string, string>) => Promise<T>,
    openExecution = true,
  ) {
    const context = await browser.newContext({
      baseURL: origin,
      ignoreHTTPSErrors: true,
    });
    try {
      const page = await context.newPage();
      const session = page.waitForRequest((request) =>
        request.url().endsWith('/v1/session'),
      );
      await login(page, actor);
      const { authorization } = await (await session).allHeaders();
      if (!authorization?.startsWith('Bearer '))
        throw new Error('No verified execution session request');
      const headers = {
        Authorization: authorization,
        'X-Erp4us-Tenant': 'ddcae139-c1e8-47d2-8b48-349cb6f30ce5',
        'X-Erp4us-Organization': '3e793fb5-75a7-45f6-8f66-45a58fcec674',
      };
      await page.getByRole('link', { name: 'Sales orders' }).click();
      if (openExecution)
        await salesRow(page).getByTestId('execution-details-open').click();
      return await action(page, headers);
    } finally {
      await context.close();
    }
  }

  async function observeHeld(page: Page, input: string, held: number) {
    const evidence = runPanel(page, 'NM-1000');
    await expect(async () => {
      const response = ownerResponse(
        page,
        'GET',
        `${reservationPath}/material-plan/execution-readiness/NM-1000/A`,
      );
      await evidence.getByTestId('execution-refresh').click();
      expect((await response).status()).toBe(200);
      await expect(
        evidence
          .getByRole('row', { name: new RegExp(input) })
          .getByRole('cell')
          .nth(1),
      ).toHaveText(`${held} EA`, { timeout: 1500 });
    }).toPass({ timeout: 20000 });
  }

  async function release(page: Page, sku: Run) {
    const saved = ownerResponse(page, 'POST', `${runPath(sku)}/release`);
    const panel = runPanel(page, sku);
    await panel.getByTestId('execution-release').click();
    expect((await saved).status()).toBe(201);
    await expect(panel.getByText('Released instructions')).toBeVisible();
    await expect(panel.getByTestId('execution-complete')).toHaveCount(0);
  }

  async function complete(page: Page, sku: Run, checkVariance = false) {
    const panel = runPanel(page, sku);
    const good = panel.getByTestId('execution-actual-output');
    const submit = panel.getByTestId('execution-complete');
    await expect(panel.getByTestId('execution-release')).toHaveCount(0);
    await expect(good).toHaveValue('');
    for (const [part, measured] of Object.entries(inputs[sku])) {
      await panel.getByTestId(`execution-actual-input-${part}`).fill(measured);
    }
    if (checkVariance) {
      await good.fill('9');
      const denied = ownerResponse(page, 'POST', `${runPath(sku)}/completion`);
      await submit.click();
      const rejected = await denied;
      expect(rejected.status()).toBe(409);
      expect(await rejected.json()).toEqual({ code: 'quantity_variance' });
      await expect(
        panel.getByText(/Manufacturing rejected a difference/),
      ).toBeVisible();
    }
    await good.fill('10');
    const saved = ownerResponse(page, 'POST', `${runPath(sku)}/completion`);
    await submit.click();
    const completed = await saved;
    expect(completed.status()).toBe(202);
    const actuals = await completed.json();
    await expect(panel.getByText(/Completion recorded:/)).toBeVisible();
    await expect(
      panel.getByText(/does not confirm that Inventory posted/),
    ).toBeVisible();
    const reopened = ownerResponse(page, 'GET', `${runPath(sku)}/completion`);
    await panel.getByTestId('execution-refresh').click();
    const response = await reopened;
    expect(response.status()).toBe(200);
    expect(await response.json()).toEqual(actuals);
  }

  async function verifyReservation(held: number) {
    await asActor(
      'sales-dispatcher',
      async (page) => {
        let reading = ownerResponse(page, 'GET', reservationPath);
        await salesRow(page)
          .getByRole('link', { name: 'Check reservation' })
          .click();
        let response = await reading;
        await expect(async () => {
          expect(response.status()).toBe(200);
          const row = await response.json();
          if (row.reserved !== String(held) || row.outstanding !== '0') {
            reading = ownerResponse(page, 'GET', reservationPath);
            await page
              .getByRole('button', { name: 'Refresh reservation' })
              .click();
            response = await reading;
          }
          expect(row).toMatchObject({
            requested: '10',
            reserved: String(held),
            outstanding: '0',
          });
        }).toPass({ timeout: 25000 });
      },
      false,
    );
  }

  return {
    async afterPartialReceipt() {
      await asActor('manufacturing-releaser', async (page, headers) => {
        const frame = runPanel(page, 'NM-1100');
        await expect(
          frame.getByText('Production is blocked by missing held inputs.'),
        ).toBeVisible();
        const plates = frame.getByRole('row', { name: /NM-ENDPLATE/ });
        await expect(plates.getByRole('cell')).toHaveText([
          '20 EA',
          '14 EA',
          '6 EA',
        ]);
        await expect(frame.getByTestId('execution-release')).toHaveCount(0);
        const blocked = await page.request.get(inventoryReadiness, { headers });
        expect(blocked.status()).toBe(200);
        const readiness = await blocked.json();
        const rejected = await page.request.post(frameRelease, {
          headers,
          data: {
            command_id: randomUUID(),
            expected_plan_id: readiness.plan_id,
          },
        });
        expect(rejected.status()).toBe(409);
        expect(await rejected.json()).toEqual({ code: 'inputs_blocked' });
        expect(
          (
            await page.request.post(frameCompletion, { headers, data: {} })
          ).status(),
        ).toBe(403);
        for (const [selector, foreign] of foreignSelectors) {
          const deniedHeaders = { ...headers, [selector]: foreign };
          expect(
            (
              await page.request.get(inventoryReadiness, {
                headers: deniedHeaders,
              })
            ).status(),
          ).toBe(403);
          expect(
            (
              await page.request.post(frameRelease, {
                headers: deniedHeaders,
                data: {},
              })
            ).status(),
          ).toBe(403);
        }
        await observeHeld(page, 'NM-1100', 0);
        await observeHeld(page, 'NM-1200', 0);
        await release(page, 'NM-1200');
      });
      await asActor('manufacturing-completer', (page) =>
        complete(page, 'NM-1200'),
      );
      await asActor('manufacturing-releaser', async (page) => {
        await observeHeld(page, 'NM-1100', 0);
        await observeHeld(page, 'NM-1200', 10);
        await expect(
          runPanel(page, 'NM-1000').getByTestId('execution-release'),
        ).toHaveCount(0);
      });
    },
    async manufacture() {
      await asActor('sales-dispatcher', async (page) => {
        const panel = page.getByTestId('dispatch-panel');
        await expect(
          panel.getByText(
            'Inventory has not confirmed the full hold for this line.',
          ),
        ).toBeVisible();
        await expect(panel.getByTestId('dispatch-submit')).toHaveCount(0);
      });
      await asActor('manufacturing-releaser', async (page) => {
        await observeHeld(page, 'NM-1100', 0);
        await observeHeld(page, 'NM-1200', 10);
        await expect(
          runPanel(page, 'NM-1000').getByTestId('execution-release'),
        ).toHaveCount(0);
        await release(page, 'NM-1100');
      });
      await asActor('manufacturing-completer', (page) =>
        complete(page, 'NM-1100', true),
      );
      await asActor('manufacturing-releaser', async (page) => {
        await observeHeld(page, 'NM-1100', 10);
        await observeHeld(page, 'NM-1200', 10);
        await release(page, 'NM-1000');
      });
      await asActor('manufacturing-completer', (page) =>
        complete(page, 'NM-1000'),
      );
      await verifyReservation(10);
    },
    async dispatch() {
      const pending = await asActor(
        'sales-dispatcher',
        async (page, headers) => {
          expect(
            (await page.request.get(inventoryReadiness, { headers })).status(),
          ).toBe(403);
          expect(
            (
              await page.request.post(frameRelease, { headers, data: {} })
            ).status(),
          ).toBe(403);
          for (const [selector, foreign] of foreignSelectors) {
            expect(
              (
                await page.request.post(salesDispatch, {
                  headers: { ...headers, [selector]: foreign },
                  data: {},
                })
              ).status(),
            ).toBe(403);
          }
          const panel = page.getByTestId('dispatch-panel');
          const quantity = panel.getByTestId('dispatch-pieces');
          const request = panel.getByTestId('dispatch-submit');
          await quantity.fill('6');
          const denied = ownerResponse(page, 'POST', dispatchPath);
          await request.click();
          const rejected = await denied;
          expect(rejected.status()).toBe(409);
          expect(await rejected.json()).toEqual({
            code: 'ship_complete_required',
          });
          await expect(
            panel.getByText(/Ship-complete terms require all remaining pieces/),
          ).toBeVisible();
          await quantity.fill('10');
          const saved = ownerResponse(page, 'POST', dispatchPath);
          await request.click();
          const response = await saved;
          expect(response.status()).toBe(202);
          const intent = await response.json();
          expect(intent).toMatchObject({
            state: 'pending',
            pieces: '10',
            terms: 'ship-complete',
          });
          return intent.dispatch_id as string;
        },
      );
      await asActor('sales-dispatcher', async (page) => {
        const panel = page.getByTestId('dispatch-panel');
        await expect(async () => {
          const reopened = ownerResponse(page, 'GET', dispatchPath);
          await panel.getByTestId('dispatch-refresh').click();
          const response = await reopened;
          expect(response.status()).toBe(200);
          expect(await response.json()).toMatchObject({
            dispatch_id: pending,
            state: 'shipped',
            pieces: '10',
            posting_id: expect.stringMatching(/^[0-9a-f-]{36}$/),
          });
        }).toPass({ timeout: 25000 });
        await expect(
          panel.getByText('Dispatched — Inventory stock posted'),
        ).toBeVisible();
        await expect(panel.getByTestId('dispatch-submit')).toHaveCount(0);
      });
      await verifyReservation(0);
    },
  };
}
