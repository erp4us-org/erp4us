import { defineConfig } from '@playwright/test';

const requestedPort = process.env.ERP4US_PLAYWRIGHT_FIXTURE_PORT;
const execution =
  process.env.ERP4US_REAL_OIDC_E2E === '1' &&
  process.env.ERP4US_EXECUTION_E2E === '1';
const fixturePort =
  process.env.ERP4US_REAL_OIDC_E2E !== '1' &&
  requestedPort &&
  /^[1-9]\d{3,4}$/.test(requestedPort) &&
  Number(requestedPort) <= 65535
    ? requestedPort
    : undefined;
const port = execution ? '14200' : fixturePort;
const url = `http://127.0.0.1:${port || '4200'}`;

export default defineConfig({
  testDir: './tests',
  use: { baseURL: url, locale: 'en-US' },
  webServer: {
    command: execution
      ? 'npm start -- --port 14200 --live-reload=false --hmr=false'
      : port
        ? `npm start -- --port ${port}`
        : 'npm start',
    url,
    reuseExistingServer: !execution && !process.env.CI,
  },
});
