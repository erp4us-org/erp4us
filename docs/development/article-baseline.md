# Local Article workload baseline

An operator can use this sample to see how a small synthetic dataset behaves
on a named machine, and to compare a rerun against the same build. It measures
Master Data's [Article HTTP API v1](../../contracts/openapi/master-data-v1.yaml)
with the base Compose stack and its authenticated MongoDB replica set.
It does not cover the broker/relay, browser, remote TLS, large datasets or
sustained operator workloads. For example, it cannot predict the response time
of a busier installation running other services on the same host.

## Repeat the sample

On a trusted, disposable Linux host with Docker Engine 28+, Compose v2,
Buildx, and readable cgroup v2 `cpu.stat`, `memory.current` and `memory.peak`:

```sh
python3 tests/integration/article_baseline.py > article-baseline.json
```

Run from the repository root at a reviewed commit. The runner archives that
commit, generates fresh synthetic fixtures in a temporary directory, builds the
Master Data release image once, and uses the pinned MongoDB image in
[`compose.yaml`](../../compose.yaml). Each sample uses a fresh volume and a
Docker-assigned IPv4 loopback port. The runner removes its Compose stack and
volumes after each sample. A runner interrupted before cleanup may leave an
`article-baseline-*` Compose project; identify that exact project before
removing its resources.

Alternatively, dispatch [CI](../../.github/workflows/ci.yml) with
`article_baseline=true` on the reviewed ref. The Compose job also runs the
sample for same-repository PRs that change the benchmark runner. It reuses its
scanned Master Data image for all samples and uploads `article-baseline` (JSON,
seven days). The sample runs before the standard bootstrap and recovery tests.
Keep the source SHA, run URL and sanitized report when publishing a result.

## Workload manifest v1

| Property | Sample |
|---|---|
| Cases | Two trials, each running concurrency 1 then 8. Four new stacks total. |
| Dataset per stack | One synthetic tenant and organization; no Articles or outbox entries initially. Seed 100 Articles serially with unique SKUs and a fixed short name. |
| Read phase | 100 `GET /v1/articles/{id}` calls, each for a different seeded Article; reader scope, expected HTTP 200. |
| Registration phase | 100 `POST /v1/articles:register` calls with distinct new SKUs; writer scope, expected HTTP 201. Each registration persists an Article and its outbox entry. |
| Untimed verification | A read-only identity's registration must return HTTP 403. The client diagnostic ties that probe to a generated correlation ID. Final totals must be 200 Articles and 200 outbox entries. |
| Transport | One HTTP/1.1 connection per request, no retries, 7-second socket timeout. Request latency starts before connection setup and ends after reading the response, excluding executor queue time. |
| Latency and failures | Nearest-rank p50/p95 in milliseconds over successes only. Unexpected statuses, timeouts and transport failures count as failures. The same image IDs, counts and failure categories must hold across trials; the run also requires zero timed failures. |
| Resource measures | Per container, per phase: cgroup v2 CPU usage delta in microseconds (user + system), and maximum observed `memory.current` in bytes (approximately every 10 ms and at phase boundaries; brief peaks can be missed). `memory.peak` is also reported for each container through the end of the timed workload, including startup and seeding. Charged memory includes file cache. |
| Evidence envelope | Source SHA, image content IDs, pinned MongoDB reference and hosted Master Data OCI manifest digest, engine and Compose versions, OS kernel and architecture, CPU model and available logical CPUs, host RAM and hosted runner image when present. |

The JSON contains aggregates and the synthetic probe diagnostic only. It
contains no bearer tokens, raw HTTP bodies, rendered Compose config,
application logs or database logs. The runner discards HTTP bodies after
consuming them.

## Demonstrated evidence

[Two native-process trials](https://github.com/erp4us-org/erp4us/issues/60#issuecomment-7354917214)
completed with 800 successful timed requests and zero failures. Their process
CPU and RSS measurements use a different resource accounting boundary from
Compose. The Compose evidence must come from an actual hosted or local Docker
run. The first 100-request samples do not establish a production SLO.
