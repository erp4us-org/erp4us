import { expect, type Page } from '@playwright/test';
import { randomUUID } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';

type Role = 'production' | 'catalog-steward';
type Login = (page: Page, role: Role) => Promise<void>;
type Headers = Record<string, string>;

const tenantHeader = 'X-Erp4us-Tenant';
const organizationHeader = 'X-Erp4us-Organization';
const scope = {
  [tenantHeader]: 'ddcae139-c1e8-47d2-8b48-349cb6f30ce5',
  [organizationHeader]: '3e793fb5-75a7-45f6-8f66-45a58fcec674',
};
const foreignSelectors: Headers[] = [
  { [tenantHeader]: 'a260610d-ebcf-4bb7-b871-9d221ace30a8' },
  { [organizationHeader]: '2886c61e-85d8-4688-813a-b59c6641f9f8' },
];
const previewPath = '/v1/procurement/supplier-quote-draft-preview';
const draftPrefix = '/v1/procurement/supplier-quote-drafts/';

async function loginHeaders(
  page: Page,
  role: Role,
  login: Login,
): Promise<Headers> {
  const [session] = await Promise.all([
    page.waitForRequest(
      (request) => new URL(request.url()).pathname === '/v1/session',
    ),
    login(page, role),
  ]);
  const authorization = (await session.allHeaders()).authorization;
  if (!authorization?.startsWith('Bearer ')) {
    throw new Error(`Missing access token for ${role}`);
  }
  return { ...scope, Authorization: authorization };
}

// Use the browser only for real OIDC sign-in. The decisions and writes below
// are explicit HTTP operations at the owners, independent of any model.
export async function verifySupplierQuoteOwners(
  buyerPage: Page,
  stewardPage: Page,
  login: Login,
) {
  const [buyer, steward] = await Promise.all([
    loginHeaders(buyerPage, 'production', login),
    loginHeaders(stewardPage, 'catalog-steward', login),
  ]);
  const api = buyerPage.request;
  const fixture = JSON.parse(
    readFileSync(
      join(
        __dirname,
        '../../contracts/examples/procurement/supplier-quote-draft-v1.json',
      ),
      'utf8',
    ),
  );
  const article = await api.post('/v1/articles:register', {
    headers: buyer,
    data: {
      sku: `QUOTE-${randomUUID().slice(0, 8).toUpperCase()}`,
      name: 'Quote pack fixture',
    },
  });
  expect(article.status()).toBe(201);
  const { id: articleId } = await article.json();
  expect(articleId).toEqual(expect.any(String));
  const rulePath = `/v1/articles/${articleId}/purchase-pack-rule`;
  const ruleInput = fixture.revise_pack_rule;
  for (const code of [
    ruleInput.purchase_unit,
    ruleInput.stock_per_purchase.unit,
  ]) {
    const unit = await api.post('/v1/units:register', {
      headers: steward,
      data: { code },
    });
    expect([201, 409]).toContain(unit.status());
  }
  expect(
    (await api.post(rulePath, { headers: buyer, data: ruleInput })).status(),
  ).toBe(403);
  const createdRule = await api.post(rulePath, {
    headers: steward,
    data: ruleInput,
  });
  expect(createdRule.status()).toBe(201);
  const rule = await createdRule.json();
  const ruleRead = await api.get(rulePath, { headers: steward });
  expect(ruleRead.status()).toBe(200);
  expect(await ruleRead.json()).toEqual(rule);

  const partners = await api.get('/v1/partners?role=supplier', {
    headers: buyer,
  });
  expect(partners.status()).toBe(200);
  const { items } = await partners.json();
  expect(items).toContainEqual(
    expect.objectContaining({ code: 'SUP-VECTORDRIVE' }),
  );
  const { id, code, name } = items.find(
    (partner: { code: string }) => partner.code === 'SUP-VECTORDRIVE',
  );
  const terms = {
    ...fixture.save_draft.terms,
    article_id: articleId,
    supplier_id: id,
  };
  const preview = await api.post(previewPath, { headers: buyer, data: terms });
  expect(preview.status()).toBe(200);
  expect(preview.headers()['cache-control']).toBe('no-store');
  const reviewed = await preview.json();
  const calculation = {
    ...fixture.saved_draft.calculation,
    terms,
    pack_rule: {
      ...fixture.saved_draft.calculation.pack_rule,
      article_id: articleId,
      rule_id: rule.rule_id,
    },
    supplier: { id, code, name },
  };
  expect(reviewed).toEqual(calculation);

  const draftId = randomUUID();
  const draftPath = draftPrefix + draftId;
  const command = {
    terms: reviewed.terms,
    rule_id: reviewed.pack_rule.rule_id,
    rule_revision: reviewed.pack_rule.revision,
  };
  expect((await api.get(draftPath, { headers: buyer })).status()).toBe(404);
  expect(
    (await api.post(previewPath, { headers: steward, data: terms })).status(),
  ).toBe(403);
  expect(
    (await api.post(draftPath, { headers: steward, data: command })).status(),
  ).toBe(403);
  expect((await api.get(draftPath, { headers: buyer })).status()).toBe(404);

  // Confirmation is a distinct command with the exact terms and reviewed revision.
  const saved = await api.post(draftPath, { headers: buyer, data: command });
  expect(saved.status()).toBe(201);
  const expected = { ...fixture.saved_draft, draft_id: draftId, calculation };
  expect(await saved.json()).toEqual(expected);
  expect((await api.get(draftPath, { headers: steward })).status()).toBe(403);
  for (const selectors of foreignSelectors) {
    const foreignBuyer = { ...buyer, ...selectors };
    const foreignSteward = { ...steward, ...selectors };
    expect(
      (await api.get(rulePath, { headers: foreignSteward })).status(),
    ).toBe(403);
    expect(
      (
        await api.post(rulePath, { headers: foreignSteward, data: ruleInput })
      ).status(),
    ).toBe(403);
    expect(
      (
        await api.post(previewPath, { headers: foreignBuyer, data: terms })
      ).status(),
    ).toBe(403);
    expect((await api.get(draftPath, { headers: foreignBuyer })).status()).toBe(
      403,
    );
    expect(
      (
        await api.post(draftPath, { headers: foreignBuyer, data: command })
      ).status(),
    ).toBe(403);
  }

  const revised = await api.post(rulePath, {
    headers: steward,
    data: {
      ...ruleInput,
      expected_revision: rule.revision,
      stock_per_purchase: { value: '10', unit: 'EA' },
    },
  });
  expect(revised.status()).toBe(201);
  expect(await revised.json()).toEqual({
    ...rule,
    revision: 2,
    stock_per_purchase: { value: '10', unit: 'EA' },
  });
  const stalePath = draftPrefix + randomUUID();
  expect(
    (await api.post(stalePath, { headers: buyer, data: command })).status(),
  ).toBe(409);
  expect((await api.get(stalePath, { headers: buyer })).status()).toBe(404);
  const replay = await api.post(draftPath, { headers: buyer, data: command });
  expect(replay.status()).toBe(200);
  expect(await replay.json()).toEqual(expected);
  const readback = await api.get(draftPath, { headers: buyer });
  expect(readback.status()).toBe(200);
  expect(await readback.json()).toEqual(expected);
}
