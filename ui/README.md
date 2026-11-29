# Workspace UI

The [local quickstart](../README.md#try-the-local-angular-workspace) is the runnable component showcase. No public login or production API adapter ships with this local preview.

| Pattern | Example | Usage |
|---|---|---|
| Page frame | `/products` | Use `erp-page-heading` with translated title, summary and typed breadcrumb keys. Project toolbar links and buttons. |
| Buttons, controls and fields | `/products/new` | Use native buttons, selects and inputs. Use `.button` for action links, `.primary` for the one primary action, and give decorative Lucide icons `aria-hidden`. Pair inputs with labels, required state and error descriptions. |
| Forms and sections | `/products/new` | Use typed Reactive Forms, explicit fieldsets and legends. `erp-feedback` provides a text status; return focus to the invalid field and preserve form data on service errors. |
| Lookup, empty and error states | `/products` and `/products/:id` | Use `erp-section` and `erp-feedback`. Treat unsupported lists differently from real empty results. `ListQuery` and `ListPage` are extension contracts, not an implemented data grid. |
| Entity details | `/products/:id` | Use the page frame and an `erp-section` with a definition list for read-only properties. Keep revision separate from the business identifier. Do not invent lifecycle or tabs when no service data supports them. |
| Contextual panel | **View help** in the Products area | Register an ID, localized title and approved component; choose it through route metadata. Add permission requirements when the service/session interface exists. The panel stacks instead of overlaying small screens. |

## Design and locale

Canonical assets and tokens live in [`public/brand`](public/brand). Inter and JetBrains Mono (SIL Open Font License) are bundled locally for the initial Latin locales. Site CSS may use the system fallback. Use `--ink`/`--muted` on surfaces, `--on-accent` on a primary fill, and `--edge-strong` for control boundaries. Don't use the decorative `--edge` as the only control boundary. The adjusted light primary and muted text improve contrast; semantic colors always accompany text or an accessible label. Breakpoints are 760px for navigation and 1080px for the contextual panel, expressed in media queries because CSS custom properties cannot be used there. Use logical properties and test long strings.

Keep new strings in `src/messages.ts`; English is the source and fallback and German must provide the same keys. For new business formats pass the locale to `Intl`, with explicit currency and time zone where relevant; money and quantities are exact strings on the wire. Share only public resources with optional localization tooling. No translation or AI provider is used at runtime.

Storybook can help validate interactive component variants independently once a second module needs shared complex controls. For now the runnable routes and Playwright baselines cover actual use without a second build pipeline. Defer autocomplete, dates/decimal/currency widgets, tabs, dialogs, grids, timelines and other complex patterns until they have an API-backed consumer. Prefer native controls or CDK primitives when they arrive.

## Visual tests

Playwright compares Linux Chromium baselines for the light workspace and desktop/mobile Products pages and runs axe checks on the same screens. Run in the pinned Node version. Review intentional visual changes with `npx playwright test tests/shell.spec.ts --update-snapshots` on Linux. Automated rules do not certify WCAG conformance.

## Build blocker (isolated proof)

The direct order reservation route can show the first verified leaf material shortage before the historical material plan. This loopback panel is visible only with a verified scoped allocation grant; Inventory and Manufacturing still authorize their own reads. It shows the exact quantities and as-of time, and can explain the pinned path without assigning shared holds to one assembly. A stale allocation revision clears the old answer; a denied or unavailable path leaves the independently verified Inventory quantities visible. No empty or incomplete answer is a production-readiness decision.

The [owner proof](../services/inventory/README.md#current-material-allocation-proof-not-enabled-in-the-preview) can add the live browser test with `ERP4US_ALLOCATION_BROWSER_E2E=1`. The focused [fixture tests](tests/build-blocker.spec.ts) exercise presentation and cancelled work separately. The global workspace input is not connected in this branch; its integration must reuse the same read and renderer for a verified selected order line, with no duplicate allocation logic or implicit action.
