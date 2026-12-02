import { execFileSync } from 'node:child_process';
import { expect, test, type Page } from '@playwright/test';

const administration = 'Administration';
const runtimeName = 'Runtime inventory (preview)';
// The panel polls every 6 s and a failed first fetch only retries on the next tick.
const pollTimeout = 20_000;
const logsName = 'Diagnostic logs (preview)';

async function signIn(page: Page, subject: string) {
  const token = execFileSync(
    'python3',
    ['tests/integration/identity_fixture.py', 'token', subject],
    { cwd: '..', encoding: 'utf8' },
  ).trim();
  await page
    .getByRole('banner')
    .getByRole('link', { name: 'Local demo access' })
    .click();
  await page.getByLabel('Demo token').fill(token);
  const verified = page.waitForResponse(
    (response) =>
      response.request().method() === 'GET' &&
      response.url().endsWith('/v1/session'),
  );
  await page
    .getByRole('button', { name: 'Use for this session' })
    .press('Enter');
  expect((await verified).ok()).toBe(true);
}

test.describe('live local diagnostics observer', () => {
  test.skip(process.env['ERP4US_RUNTIME_DIAGNOSTICS_E2E'] !== '1');

  test('the workspace keeps runtime, history and health grants independent', async ({
    page,
  }) => {
    await page.goto('/administration');
    await signIn(page, 'synthetic-tenant-admin');
    await page.goBack();
    await expect(
      page.getByText('A platform diagnostics permission is required.'),
    ).toBeVisible();
    await expect(page.getByRole('link', { name: administration })).toHaveCount(
      0,
    );

    await signIn(page, 'synthetic-platform');
    await page.getByRole('link', { name: administration }).click();
    await expect(
      page.getByRole('heading', { name: 'Application health' }),
    ).toBeVisible();
    await expect(
      page.getByRole('row', { name: /Manufacturing Ready/ }),
    ).toBeVisible({ timeout: pollTimeout });
    await expect(page.getByRole('region', { name: runtimeName })).toHaveCount(
      0,
    );
    await expect(page.getByRole('region', { name: logsName })).toHaveCount(0);

    await signIn(page, 'synthetic-runtime');
    await page.getByRole('link', { name: administration }).click();
    const runtime = page.getByRole('region', { name: runtimeName });
    await expect(
      runtime.getByRole('row', { name: /Manufacturing/ }),
    ).toContainText('Present, running');
    await expect(page.getByRole('region', { name: logsName })).toHaveCount(0);

    await signIn(page, 'synthetic-logs');
    await page.getByRole('link', { name: administration }).click();
    const logs = page.getByRole('region', { name: logsName });
    await expect(runtime).toHaveCount(0);
    const logPage = page.waitForResponse((response) =>
      response.url().includes('/v1/admin/diagnostic-logs?'),
    );
    await logs
      .getByRole('button', { name: 'Show diagnostic logs' })
      .press('Enter');
    const response = await logPage;
    expect(response.ok()).toBe(true);
    expect(await response.text()).not.toMatch(
      /synthetic-fixture-|unknown_code|0{100}/,
    );
    await expect(
      logs.getByRole('cell', { name: 'Manufacturing listening' }).first(),
    ).toBeVisible();
    await expect(logs).not.toContainText(
      /synthetic-fixture-|unknown_code|0{100}/,
    );
  });
});
