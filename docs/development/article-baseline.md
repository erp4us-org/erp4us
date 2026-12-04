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
scanned Master Data image from the same-run Compose image matrix for all samples,
verifies the corresponding manifest evidence source revision and uploads
`article-baseline` (JSON, seven days). The sample runs before the standard bootstrap and recovery tests.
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

## Historical demonstrated evidence (before repository cutover)

These measurements describe the original PR #186 merge tree, not the current
SDK-pinned backend. Repeat the workload on the reconciled revision before
making comparisons; the migration changes CI transport, not the workload.

[Hosted Compose run](https://github.com/erp4us-org/erp4us/actions/runs/46963735457/job/143758855906)
measured PR #186's merge tree `e8c8e8b18dbc04b920730970d5f594ff666d1ddf`.
The Ubuntu 24.04 runner image was `20261122.23.1`, Linux `7.0.0-1020-azure`
on x86-64, AMD EPYC 9V74, with four logical CPUs available and 15.61 GiB
of visible RAM. It used Docker Engine 28.5.2 and Compose 2.38.2.

The four stacks used the same Master Data OCI manifest
`sha256:4d948efe2d31f2d89dd774b08a282cd8370dccd9581f19e7ad3c7f9c2d947015`
and MongoDB 8.0.38 image
`sha256:479e85ced54ffb8a40dade1dcde2da2a9ae858515b9415e9cc54bfb8f0575d01`.
Both trials matched on request counts and failures: **800/800 timed requests
succeeded**. Each stack ended with 200 Articles and 200 outbox entries, and all
four untimed read-only registration probes returned 403.

| Trial | Concurrency | Operation | p50 ms | p95 ms | Failed / attempted | Master Data CPU ms / sampled peak MiB | MongoDB CPU ms / sampled peak MiB |
|---:|---:|---|---:|---:|---:|---:|---:|
| 1 | 1 | Read | 0.679 | 0.730 | 0 / 100 | 34.304 / 2.99 | 18.658 / 214.74 |
| 1 | 1 | Register | 1.957 | 2.187 | 0 / 100 | 56.400 / 3.20 | 59.692 / 215.24 |
| 1 | 8 | Read | 2.912 | 5.424 | 0 / 100 | 34.115 / 3.76 | 26.213 / 211.99 |
| 1 | 8 | Register | 4.543 | 7.482 | 0 / 100 | 51.786 / 3.73 | 66.189 / 212.22 |
| 2 | 1 | Read | 0.693 | 0.787 | 0 / 100 | 34.965 / 3.03 | 18.718 / 210.99 |
| 2 | 1 | Register | 1.948 | 2.321 | 0 / 100 | 58.225 / 3.02 | 59.365 / 211.49 |
| 2 | 8 | Read | 3.014 | 5.498 | 0 / 100 | 34.907 / 3.77 | 25.611 / 215.30 |
| 2 | 8 | Register | 4.265 | 6.668 | 0 / 100 | 53.520 / 3.98 | 67.525 / 216.04 |

Container lifetime memory peaks through the timed workload, including startup
and seeding (MiB):

| Trial | Concurrency | Master Data | MongoDB |
|---:|---:|---:|---:|
| 1 | 1 | 4.50 | 383.30 |
| 1 | 8 | 4.61 | 431.12 |
| 2 | 1 | 4.28 | 378.44 |
| 2 | 8 | 4.77 | 382.87 |

The concurrency-8 registration p95 varied from 6.668 to 7.482 ms on
the unchanged build. These short samples do not establish a production SLO;
that needs repeated sustained measurements on representative hardware and
datasets, with an error budget.

[Two native-process trials](https://github.com/erp4us-org/erp4us/issues/60#issuecomment-7354917214)
completed with 800 successful timed requests and zero failures. Their process
CPU and RSS measurements use a different resource accounting boundary from
Compose and are supplementary evidence.
