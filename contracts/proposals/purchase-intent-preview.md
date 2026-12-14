# Purchase intent parser

`procurement::purchase_intent` turns a short buyer sentence into a quantity and an article name,
without AI. It backs `POST /v1/procurement/manual-draft-preview` and an in-process planner that
checks whether an existing proposal can carry the requested terms.

Accepted forms (optional final period):

- `Order <quantity> new <Article name> for the machine`
- `Bestelle <quantity> neue <Article name> für die Maschine`
- `Bestell mir bitte <quantity> neue <Article name> für die Maschine`

Quantity is an integer 1–1,000,000, or `twenty` / `zwanzig`. The name goes verbatim to the exact
Master Data lookup (`findArticlesByName`, or `findArticleBySku` for structured input); several or
truncated matches require clarification. The parser does not resolve pronouns, derive quantities
from demand, or choose a machine or supplier.

## Terms planner

Given scoped owner reads (Master Data article and partner, Manufacturing product, Inventory
material plan, Procurement proposal, terms and batch), the planner returns either missing context
or the body for the existing `saveDraftPurchaseTermsByPlan` POST: a fresh command ID, the expected
terms revision, and per row the key, supplier ID and exact EUR unit price. The only price source is
the saved terms price for that row. The inputs are trusted projections, never client claims; a
different actor, tenant or organization yields nothing. Saving remains a separate, authorized call.

Tests: `cargo test --locked -p procurement`.
