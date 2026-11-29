import { test, expect, type Page } from '@playwright/test';
import AxeBuilder from '@axe-core/playwright';
import { execFileSync } from 'node:child_process';
import { randomUUID } from 'node:crypto';

const articleId = 'c91e4897-7e64-4795-9d29-b2640f49c7a1';
const article = {
  id: articleId,
  sku: 'BRACKET-1',
  name: 'Steel bracket',
  revision: 1,
};

async function openArticle(page: Page) {
  await page.goto('/local-access');
  await page.getByLabel('Demo token').fill('synthetic-retry-token');
  await page
    .getByRole('button', { name: 'Use for this session' })
    .press('Enter');
  await page.getByRole('link', { name: 'Open products' }).press('Enter');
  await page.getByLabel('Article ID').fill(articleId);
  await page.getByRole('button', { name: 'Retrieve article' }).press('Enter');
}

test('retry a temporary failure by keyboard without re-entering the article ID', async ({
  page,
}) => {
  let release = () => {};
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  const requests: string[] = [];
  await page.route('**/v1/articles/*', async (route) => {
    requests.push(route.request().url());
    expect(route.request().method()).toBe('GET');
    expect(route.request().headers()['authorization']).toBe(
      'Bearer synthetic-retry-token',
    );
    expect(route.request().headers()['x-erp4us-tenant']).toBe(
      'ddcae139-c1e8-47d2-8b48-349cb6f30ce5',
    );
    expect(route.request().headers()['x-erp4us-organization']).toBe(
      '3e793fb5-75a7-45f6-8f66-45a58fcec674',
    );
    if (requests.length === 1) {
      await route.fulfill({ status: 503 });
      return;
    }
    await pending;
    await route.fulfill({ status: 200, json: article });
  });

  try {
    await openArticle(page);
    await expect(page.getByRole('status')).toHaveText(/Request failed/);
    const retry = page.getByRole('button', { name: 'Retry article retrieval' });
    await retry.focus();
    await page.keyboard.press('Enter');
    await expect(page.locator('#article-status')).toBeFocused();
    await expect(page.getByRole('status')).toHaveText('Request in progress …');
    await expect(page.getByRole('definition')).toHaveCount(0);
    await expect.poll(() => requests.length).toBe(2);
    expect(requests.map((url) => new URL(url).pathname)).toEqual([
      `/v1/articles/${articleId}`,
      `/v1/articles/${articleId}`,
    ]);

    release();
    await expect(page.getByRole('status')).toHaveText('Article retrieved.');
    await expect(
      page.getByRole('definition').filter({ hasText: article.sku }),
    ).toBeVisible();
    await expect(page).toHaveURL(new RegExp(`/products/${articleId}$`));
    await expect(
      page.getByRole('button', { name: 'Retry article retrieval' }),
    ).toHaveCount(0);
    expect(requests).toHaveLength(2);
  } finally {
    release();
  }
});

for (const response of [
  {
    status: 403,
    message: 'Access denied. Check the local demo credential.',
    link: 'Local demo access',
  },
  {
    status: 404,
    message: 'No article found with this ID.',
    link: 'Back to products',
  },
] as const) {
  test(`HTTP ${response.status} remains distinct from a retryable outage`, async ({
    page,
  }) => {
    await page.route('**/v1/articles/*', (route) =>
      route.fulfill({ status: response.status }),
    );
    await openArticle(page);
    await expect(page.getByRole('status')).toHaveText(response.message);
    await expect(
      page.getByRole('button', { name: 'Retry article retrieval' }),
    ).toHaveCount(0);
    await expect(
      page.getByRole('main').getByRole('link', { name: response.link }),
    ).toBeVisible();
    await expect(page.getByRole('definition')).toHaveCount(0);
  });
}

test('a double activation cannot start two retries', async ({ page }) => {
  let release = () => {};
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  let attempts = 0;
  await page.route('**/v1/articles/*', async (route) => {
    attempts += 1;
    if (attempts === 1) {
      await route.fulfill({ status: 503 });
      return;
    }
    await pending;
    await route.fulfill({ status: 200, json: article });
  });
  try {
    await openArticle(page);
    const retry = page.getByRole('button', { name: 'Retry article retrieval' });
    await retry.evaluate((button) => {
      button.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      button.dispatchEvent(new MouseEvent('click', { bubbles: true }));
    });
    await expect(page.getByRole('status')).toHaveText('Request in progress …');
    await expect.poll(() => attempts).toBe(2);
    release();
    await expect(page.getByRole('status')).toHaveText('Article retrieved.');
    expect(attempts).toBe(2);
  } finally {
    release();
  }
});

test('a late retry cannot replace a different article', async ({ page }) => {
  const other = {
    id: '60c458ae-c73e-43c0-849f-221ca737a697',
    sku: 'BOLT-1',
    name: 'Copper bolt',
    revision: 1,
  };
  await page.addInitScript(
    ({ first }) => {
      let attempts = 0;
      const fetch = window.fetch.bind(window);
      window.fetch = async (input, init) => {
        if (String(input) === `/v1/articles/${first.id}` && ++attempts === 2) {
          await new Promise<void>((resolve) =>
            window.addEventListener('release-stale-retry', () => resolve(), {
              once: true,
            }),
          );
          const response = new Response(JSON.stringify(first), { status: 200 });
          const json = response.json.bind(response);
          response.json = async () => {
            const value: unknown = await json();
            setTimeout(
              () => window.dispatchEvent(new Event('stale-retry-parsed')),
              0,
            );
            return value;
          };
          return response;
        }
        return fetch(input, init);
      };
    },
    { first: article },
  );
  await page.route('**/v1/articles/*', (route) => {
    return route.request().url().endsWith(other.id)
      ? route.fulfill({ status: 200, json: other })
      : route.fulfill({ status: 503 });
  });
  await openArticle(page);
  await page
    .getByRole('button', { name: 'Retry article retrieval' })
    .press('Enter');
  await expect(page.getByRole('status')).toHaveText('Request in progress …');
  await page
    .getByRole('navigation', { name: 'Master data' })
    .getByRole('link', { name: 'Products' })
    .press('Enter');
  await page.getByLabel('Article ID').fill(other.id);
  await page.getByRole('button', { name: 'Retrieve article' }).press('Enter');
  await expect(
    page.getByRole('definition').filter({ hasText: other.sku }),
  ).toBeVisible();
  await page.evaluate(
    () =>
      new Promise<void>((resolve) => {
        window.addEventListener('stale-retry-parsed', () => resolve(), {
          once: true,
        });
        window.dispatchEvent(new Event('release-stale-retry'));
      }),
  );
  await expect(
    page.getByRole('definition').filter({ hasText: other.sku }),
  ).toBeVisible();
  await expect(
    page.getByRole('definition').filter({ hasText: article.sku }),
  ).toHaveCount(0);
});

test('real API: a failed read can be retried for the registered article', async ({
  page,
}) => {
  const token = execFileSync(
    'python3',
    ['tests/integration/identity_fixture.py', 'token'],
    {
      cwd: '..',
      encoding: 'utf8',
    },
  ).trim();
  const sku = `RETRY-${randomUUID().slice(0, 8).toUpperCase()}`;
  await page.goto('/local-access');
  await page.getByLabel('Demo token').fill(token);
  await page
    .getByRole('button', { name: 'Use for this session' })
    .press('Enter');
  await page.getByRole('link', { name: 'Open products' }).press('Enter');
  await page.getByRole('link', { name: 'Register product' }).press('Enter');
  await page.getByLabel('SKU', { exact: true }).fill(sku);
  await page.getByLabel('Name', { exact: true }).fill('Retry proof bracket');
  await page.getByRole('button', { name: 'Save product' }).press('Enter');
  await expect(page.getByRole('status')).toHaveText('Article registered.');
  const id = new URL(page.url()).pathname.split('/').pop();
  if (!id) throw new Error('Registration did not navigate to the article.');

  let attempts = 0;
  await page.route('**/v1/articles/*', (route) => {
    attempts += 1;
    return attempts === 1 ? route.fulfill({ status: 503 }) : route.continue();
  });
  await page
    .getByRole('navigation', { name: 'Master data' })
    .getByRole('link', { name: 'Products' })
    .press('Enter');
  await page.getByLabel('Article ID').fill(id);
  await page.getByRole('button', { name: 'Retrieve article' }).press('Enter');
  await expect(page.getByRole('status')).toHaveText(/Request failed/);
  await page
    .getByRole('button', { name: 'Retry article retrieval' })
    .press('Enter');
  await expect(page.getByRole('status')).toHaveText('Article retrieved.');
  await expect(
    page.getByRole('definition').filter({ hasText: sku }),
  ).toBeVisible();
  await expect(page).toHaveURL(new RegExp(`/products/${id}$`));
  expect(attempts).toBe(2);
});

test('German retry stays available after another failure and is accessible on a narrow screen', async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 720 });
  let release = () => {};
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  let attempts = 0;
  await page.route('**/v1/articles/*', async (route) => {
    const attempt = ++attempts;
    if (attempt === 2) await pending;
    await route.fulfill(
      attempt < 3 ? { status: 503 } : { status: 200, json: article },
    );
  });
  try {
    await page.goto('/local-access');
    await page.getByLabel('Language', { exact: true }).selectOption('de');
    await page.getByLabel('Demo-Token').fill('synthetic-retry-token');
    await page
      .getByRole('button', { name: 'Für diese Sitzung verwenden' })
      .press('Enter');
    await page.getByRole('link', { name: 'Produkte öffnen' }).press('Enter');
    await page.getByLabel('Artikel-ID').fill(articleId);
    await page.getByRole('button', { name: 'Artikel abrufen' }).press('Enter');
    await expect(page.getByRole('status')).toHaveText(
      /Die Anfrage ist fehlgeschlagen/,
    );
    const scan = await new AxeBuilder({ page })
      .withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa'])
      .analyze();
    expect(scan.violations).toEqual([]);
    expect(
      await page.locator('html').evaluate((element) => element.scrollWidth),
    ).toBe(320);

    const retry = page.getByRole('button', { name: 'Artikel erneut abrufen' });
    await retry.press('Enter');
    await expect(page.getByRole('status')).toHaveText('Anfrage läuft …');
    await expect.poll(() => attempts).toBe(2);
    release();
    await expect(page.getByRole('status')).toHaveText(
      /Die Anfrage ist fehlgeschlagen/,
    );
    await expect(retry).toBeVisible();
    await expect(page.locator('#article-status')).toBeFocused();
    await retry.press('Enter');
    await expect(page.getByRole('status')).toHaveText('Artikel abgerufen.');
    await expect(
      page.getByRole('definition').filter({ hasText: article.sku }),
    ).toBeVisible();
    expect(attempts).toBe(3);
  } finally {
    release();
  }
});
