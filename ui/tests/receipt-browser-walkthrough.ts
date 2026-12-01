import { expect, type Browser, type Page } from '@playwright/test';

type Login = (page: Page, user: 'purchase-receiver') => Promise<void>;

const shortages = [
  { sku: 'NM-ENDPLATE', buy: 12, needed: 20 },
  { sku: 'NM-MOTOR', buy: 6, needed: 10 },
  { sku: 'NM-SPINDLE', buy: 10, needed: 10 },
  { sku: 'NM-RAIL', buy: 8, needed: 20 },
  { sku: 'NM-SENSOR', buy: 10, needed: 20 },
] as const;

const uuid = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/;
const panel = (page: Page) =>
  page.getByRole('region', { name: 'Local purchase receiving', exact: true });

async function withReceiver<T>(
  browser: Browser,
  login: Login,
  orderId: string,
  baseURL: string,
  run: (page: Page) => Promise<T>,
): Promise<T> {
  const context = await browser.newContext({
    baseURL,
    ignoreHTTPSErrors: true,
  });
  try {
    const page = await context.newPage();
    await login(page, 'purchase-receiver');
    await page.getByRole('link', { name: 'Sales orders' }).click();
    await page
      .getByRole('row')
      .filter({ hasText: orderId })
      .getByRole('link', { name: 'Check reservation' })
      .click();
    await expect(
      page.getByRole('heading', { name: 'Issued purchase orders' }),
    ).toHaveCount(0);
    await expect(
      page.getByRole('button', { name: 'Review purchase issuance' }),
    ).toHaveCount(0);
    await panel(page)
      .getByRole('button', { name: 'Find issued purchase lines' })
      .click();
    return await run(page);
  } finally {
    await context.close();
  }
}

async function selectLine(
  page: Page,
  sku: (typeof shortages)[number]['sku'],
  expectedStatus: number,
) {
  const choice = panel(page).getByLabel('Issued purchase line', {
    exact: true,
  });
  const option = choice.getByRole('option', {
    name: new RegExp(`\\b${sku}\\b`),
  });
  await expect(option).toHaveCount(1);
  const value = await option.getAttribute('value');
  if (!value)
    throw new Error('The receiving control did not offer the issued line');
  const reopened = page.waitForResponse(
    (response) =>
      response.request().method() === 'GET' &&
      response.url().endsWith('/receipts/intent'),
  );
  await choice.selectOption(value);
  const response = await reopened;
  expect(response.status()).toBe(expectedStatus);
  return response;
}

async function prepare(
  page: Page,
  pieces: number,
  acknowledged: string | null,
) {
  const region = panel(page);
  await region.getByLabel('Physical pieces received (EA)').fill(String(pieces));
  const prepared = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      response.url().endsWith('/receipts/intent'),
  );
  await region
    .getByRole('button', {
      name: acknowledged ? 'Prepare a distinct next lot' : 'Prepare first lot',
    })
    .click();
  const response = await prepared;
  expect(response.status()).toBe(201);
  expect(response.request().postDataJSON()).toEqual({
    pieces: String(pieces),
    acknowledged_receipt_id: acknowledged,
  });
  const intent: { state: string; receipt_id: string; pieces: string } =
    await response.json();
  expect(intent).toEqual({
    state: 'prepared',
    receipt_id: expect.stringMatching(uuid),
    pieces: String(pieces),
  });
  const path = new URL(response.url()).pathname.replace(/\/intent$/, '');
  return { ...intent, path };
}

async function confirm(
  page: Page,
  intent: Awaited<ReturnType<typeof prepare>>,
  sequence: number,
  held: number,
  open: number,
  allocated: number,
) {
  const posted = page.waitForResponse(
    (response) =>
      response.request().method() === 'POST' &&
      response.url().endsWith(intent.path),
  );
  await panel(page)
    .getByRole('button', { name: 'Confirm and post receipt' })
    .click();
  const response = await posted;
  expect(response.status()).toBe(201);
  expect(response.request().postDataJSON()).toEqual({
    receipt_id: intent.receipt_id,
    pieces: intent.pieces,
  });
  expect(await response.json()).toMatchObject({
    receipt_id: intent.receipt_id,
    pieces: intent.pieces,
    allocation_after: {
      through_receipt_sequence: sequence,
      plan_held_pieces: String(held),
      line_open_pieces: String(open),
      receipt_allocated_pieces: String(allocated),
      plan_remaining_shortage_pieces: String(open),
    },
  });
  await expect(
    panel(page).getByRole('region', { name: 'Original receipt snapshot' }),
  ).toContainText(intent.receipt_id);
}

/** All writes come from the receiving controls; the route only simulates losing a committed reply. */
export async function verifyReceiptBrowser(
  browser: Browser,
  login: Login,
  orderId: string,
  options: {
    baseURL?: string;
    afterPartial?: () => Promise<void>;
    splitRails?: boolean;
  } = {},
) {
  const baseURL = options.baseURL ?? 'http://127.0.0.1:4200';
  const driveSupply = shortages.filter(
    ({ sku }) =>
      options.afterPartial && (sku === 'NM-MOTOR' || sku === 'NM-SPINDLE'),
  );
  const first = await withReceiver(
    browser,
    login,
    orderId,
    baseURL,
    async (page) => {
      for (const { sku, buy, needed } of driveSupply) {
        await selectLine(page, sku, 404);
        await confirm(page, await prepare(page, buy, null), 1, needed, 0, buy);
      }
      await selectLine(page, 'NM-ENDPLATE', 404);
      const intent = await prepare(page, 6, null);
      let ownerStatus: number | undefined;
      await page.route(`**${intent.path}`, async (route) => {
        if (route.request().method() !== 'POST') return route.continue();
        try {
          const delivered = await route.fetch({
            maxRedirects: 0,
            timeout: 15000,
          });
          ownerStatus = delivered.status();
        } finally {
          await route.abort('connectionreset');
        }
      });
      const failed = page.waitForEvent('requestfailed', {
        predicate: (request) =>
          request.method() === 'POST' && request.url().endsWith(intent.path),
      });
      await panel(page)
        .getByRole('button', { name: 'Confirm and post receipt' })
        .click();
      await failed;
      expect(ownerStatus).toBe(201);
      await expect(
        panel(page).getByRole('region', { name: 'Original receipt snapshot' }),
      ).toHaveCount(0);
      return intent;
    },
  );

  // A new browser context must not need the old tab, local storage, or a receipt ID as input.
  await withReceiver(browser, login, orderId, baseURL, async (page) => {
    const reopened = await selectLine(page, 'NM-ENDPLATE', 200);
    expect(await reopened.json()).toMatchObject({
      state: 'confirmed',
      receipt: {
        receipt_id: first.receipt_id,
        pieces: '6',
        allocation_after: {
          through_receipt_sequence: 1,
          plan_held_pieces: '14',
          line_open_pieces: '6',
        },
      },
    });
    const original = panel(page).getByRole('region', {
      name: 'Original receipt snapshot',
    });
    await expect(original).toContainText(first.receipt_id);
    await expect(original).toContainText('14 EA');
    await expect(original).toContainText('6 EA');
    await options.afterPartial?.();
    const second = await prepare(page, 6, first.receipt_id);
    expect(second.receipt_id).not.toBe(first.receipt_id);
    await confirm(page, second, 2, 20, 0, 12);

    await panel(page).getByLabel('Physical pieces received (EA)').fill('1');
    const extra = page.waitForResponse(
      (response) =>
        response.request().method() === 'POST' &&
        response.url().endsWith(`${second.path}/intent`),
    );
    await panel(page)
      .getByRole('button', { name: 'Prepare a distinct next lot' })
      .click();
    const denied = await extra;
    expect(denied.status()).toBe(409);
    expect(await denied.json()).toEqual({ code: 'over_receipt' });
    await expect(
      panel(page).getByText(
        'That quantity exceeds what is still open on the purchase line.',
      ),
    ).toBeVisible();
    await expect(original).toContainText(second.receipt_id);

    for (const line of shortages.slice(1)) {
      if (driveSupply.includes(line)) continue;
      const { sku, buy, needed } = line;
      await selectLine(page, sku, 404);
      if (sku === 'NM-RAIL' && options.splitRails) {
        const partial = await prepare(page, 4, null);
        await confirm(page, partial, 1, 16, 4, 4);
        const remainder = await prepare(page, 4, partial.receipt_id);
        await confirm(page, remainder, 2, 20, 0, 8);
      } else {
        await confirm(page, await prepare(page, buy, null), 1, needed, 0, buy);
      }
    }
    const plan = page.getByRole('table', { name: 'Material requirements' });
    for (const { sku, buy } of shortages) {
      await expect(
        plan.getByRole('row').filter({ hasText: sku }).getByRole('cell').last(),
      ).toHaveText(`${buy} EA`);
    }
  });
}
