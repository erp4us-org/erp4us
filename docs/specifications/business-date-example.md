# Business date across office boundaries

This proposed [contract example](../../contracts/examples/business-date-v1.json) illustrates [LOC-003](../requirements/catalog/LOC.yaml). It is not a live API, a posting engine, or a holiday calendar.

At `2026-03-01T00:30:00Z`, an office in Berlin posts on March 1, while one in New York posts on February 28. Both records retain the same UTC instant, but each stores the local `businessDate` resolved with the organization's applicable IANA `timeZone` and `calendar` at posting. This example uses the ISO 8601 civil calendar; it does not shift dates around weekends or holidays.

If the New York office later changes its default zone to `Europe/Berlin`, new postings use the new policy. The historical posting still reads February 28 from its stored date, not March 1 from recomputing the original instant with the new default. The stored zone and calendar explain how the date was selected; they do not replace the posted date on reads.

The service that owns the posting must select the policy from the authorized organization context. A client-supplied zone cannot select another organization or replace its posting policy. This fixture does not exercise authorization; policy ownership and calendar approval remain to be decided before exposing a write contract.

`./scripts/quality/check.sh --contracts` checks the same-instant example against IANA time-zone data and verifies that using the new default for the historical posting would produce the wrong date.
