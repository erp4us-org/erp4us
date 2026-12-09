"""Run the shortage and buyer-query fixtures as separate Procurement processes."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit
from uuid import UUID, uuid4

from fixture_mongo import fixture_replica_databases, fixture_replica_set
from fixture_stock_broker import restartable_exact_plan_broker


shortage = json.loads(Path('contracts/fixtures/stock-shortage-v1.json').read_text())
query = {'contract': 'get-draft-proposal.v1', 'shortageId': shortage['shortageId']}

with fixture_replica_set('procurement') as (uri, mongo, internal_uri):
    env = dict(os.environ, PROCUREMENT_MONGO_URI=uri, PROCUREMENT_TENANT_ID=str(uuid4()),
               PROCUREMENT_ORGANIZATION_ID=str(uuid4()))

    def run(data, environment=env, error=None):
        result = subprocess.run(['target/debug/procurement'], input=json.dumps(data),
                                env=environment, text=True, capture_output=True, timeout=60)
        if error is None:
            assert result.returncode == 0, result.stderr
            return json.loads(result.stdout)
        assert result.returncode != 0 and result.stderr.strip() == error, result.stderr

    assert run(query) is None
    covered = dict(shortage, shortageId=str(uuid4()), missingQuantity=0)
    assert run(covered) is None
    assert run(dict(query, shortageId=covered['shortageId'])) is None

    with ThreadPoolExecutor(max_workers=2) as pool:
        first, duplicate = pool.map(run, [shortage, shortage])
    assert first == duplicate == run(query) == run(shortage)
    assert UUID(first['proposalId']).version == 4
    assert first['proposalId'] != first['shortageId']
    assert first == {
        'proposalId': first['proposalId'], 'status': 'draft', 'quantity': 4,
        **{key: shortage[key] for key in ('shortageId', 'orderId', 'lineId', 'articleId', 'unit')},
    }

    conflicting = dict(shortage, missingQuantity=8)
    # Each invocation exercises a fresh client and runtime shutdown on the conflict path.
    for _ in range(100):
        run(conflicting, error='shortage reference already used with different details')
    run(dict(shortage, unit='BOX'), error='invalid Procurement input')
    run(dict(query, tenantId=env['PROCUREMENT_TENANT_ID']), error='invalid Procurement input')
    proposal_ids = {first['proposalId']}
    for scope_key in ('PROCUREMENT_TENANT_ID', 'PROCUREMENT_ORGANIZATION_ID'):
        other_scope = {**env, scope_key: str(uuid4())}
        assert run(query, other_scope) is None
        other_shortage = dict(shortage, missingQuantity=8)
        other = run(other_shortage, other_scope)
        assert other['proposalId'] not in proposal_ids
        assert other == {**first, 'proposalId': other['proposalId'], 'quantity': 8}
        assert other == run(query, other_scope) == run(other_shortage, other_scope)
        proposal_ids.add(other['proposalId'])
    assert run(query) == first
    mongo(f'''const dbp = new Mongo("{internal_uri}").getDB("procurement");
        if (dbp.drafts.countDocuments({{}}) !== 3) throw Error("expected one persisted draft per scope");''')

print('Procurement draft, traceability, no-shortage, conflicting replay and scope checks passed')

owner_tests = (
    'query::line_lifecycle_tests::mongo_lifecycle_read_binds_exact_issuance_without_attesting_balance',
    'query::exact_read::tests::scoped_owner_reads_exact_orders_and_peer_sources',
)
cargo = ['cargo', 'test', '--locked', '-p', 'procurement']
ignored = subprocess.check_output([*cargo, '--', '--ignored', '--list'], text=True, timeout=120)
for owner_test in owner_tests:
    if f'{owner_test}: test' not in ignored.splitlines():
        raise RuntimeError(f'expected ignored Procurement test not found: {owner_test}')
with fixture_replica_set('procurement_lifecycle_test') as (uri, _, _):
    scoped_uri = urlsplit(uri)._replace(path='/procurement_lifecycle_test').geturl()
    for owner_test in owner_tests:
        subprocess.run(
            [*cargo, '--', '--ignored', '--exact', owner_test],
            env=dict(os.environ, PROCUREMENT_LIFECYCLE_TEST_MONGO_URI=scoped_uri),
            check=True, timeout=120,
        )

stages = (
    ('inventory', 'INVENTORY_RECEIPT_TEST_MONGO_URI',
     'material_plan::exact::saved::owner::tests::joined::exports_saved_exact_handoff_and_buy_evidence'),
    ('procurement', 'PROCUREMENT_LIFECYCLE_TEST_MONGO_URI',
     'query::exact_write::tests::mongo_claims_and_issues_exact_allocations_once'),
)
for owner, _, test in stages:
    command = ['cargo', 'test', '--locked', '-p', owner]
    ignored = subprocess.check_output([*command, '--', '--ignored', '--list'], text=True, timeout=120)
    if f'{test}: test' not in ignored.splitlines():
        raise RuntimeError(f'expected ignored exact handoff test not found: {test}')

databases = {owner: f'{owner}_exact_handoff_test' for owner, _, _ in stages}
example = json.loads(Path('contracts/proposals/examples/exact-planned-purchasing.json').read_text())
exact_tenant = example['netted']['envelope']['tenantId']
with TemporaryDirectory(prefix='erp4us-exact-handoff-') as exchange, \
        restartable_exact_plan_broker(exact_tenant) as (broker, restart_broker), \
        fixture_replica_databases(databases) as (uris, _, _):
    for owner, uri_name, test in stages:
        # Each owner gets its own database and broker roles. The provisioner
        # can inspect delivery metadata but cannot publish business facts.
        roles = ['provisioner']
        if owner == 'inventory':
            roles.append('inventory_exact_plan_relay')
        else:
            broker['port'] = restart_broker()
            roles.append('procurement_exact_inventory')
        env = dict(os.environ)
        for _, name, _ in stages:
            env.pop(name, None)
        env[uri_name] = urlsplit(uris[owner])._replace(path=f'/{databases[owner]}').geturl()
        env['ERP4US_EXACT_HANDOFF_FILE'] = str(Path(exchange, 'handoff.json'))
        env['ERP4US_EXACT_BROKER_TEST_ACCESS'] = json.dumps({
            'port': broker['port'],
            'passwords': {role: broker['passwords'][role] for role in roles},
        })
        subprocess.run(
            ['cargo', 'test', '--locked', '-p', owner, '--', '--ignored', '--exact', test],
            env=env, check=True, timeout=120,
        )
