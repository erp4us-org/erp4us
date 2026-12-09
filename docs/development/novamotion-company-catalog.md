# NovaMotion v2 company catalogs

The Master Data owner provides an opt-in synthetic profile for catalog readers
and partner stewards. It seeds six separate company organizations in the
existing NovaMotion tenant. The [v1 order scenario](novamotion-order-scenario.md)
continues to use its original organization and fixtures.

On a fresh, disposable development Compose project, start Master Data from the
same Backend source revision as the seed binary, then run:

```sh
docker compose -f compose.yaml -f compose.manufacturing.yaml \
  run --rm -T --no-deps master-data-catalog-seed seed-preview-catalog-v2
```

The versioned command uses the existing disposable catalog profile guard.
The default is 120 new Articles. To request 10,000, pass
`-e ERP4US_NOVAMOTION_ARTICLES=10000` before the service name. Supported totals
are 6–10,000. The profile distributes the remainder in fixture order; larger
totals extend existing Article identities. A smaller run does not remove rows.
Reset only the disposable project with `docker compose down --volumes`
(using the same Compose files and project name), then start and seed again.
