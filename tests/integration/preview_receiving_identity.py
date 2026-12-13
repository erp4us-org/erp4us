"""Check synthetic Preview identity isolation without starting an IdP."""

import importlib.util
import json
import os
from pathlib import Path
import tempfile
from unittest.mock import patch


def identity(budget=False, issuance=False, receiving=False, material_evidence=False, supplier_quote=False):
    spec = importlib.util.spec_from_file_location('preview_identity', Path('scripts/preview-identity.py'))
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    with patch.dict(os.environ, {
        'ERP4US_PREVIEW_BUDGET_APPROVALS': str(int(budget)),
        'ERP4US_PREVIEW_PURCHASE_ISSUANCE': str(int(issuance)),
        'ERP4US_PREVIEW_RECEIVING': str(int(receiving)),
        'ERP4US_PREVIEW_MATERIAL_EVIDENCE_PROOF': str(int(material_evidence)),
        'ERP4US_PREVIEW_SUPPLIER_QUOTE_PROOF': str(int(supplier_quote)),
    }):
        spec.loader.exec_module(module)
    return module


def check_receiving():
    default = identity(budget=True, issuance=True)
    assert 'purchase-receiver' not in default.USERS
    fixture = identity(budget=True, issuance=True, receiving=True)
    assert len(set(fixture.USERS.values())) == len(fixture.USERS)
    grants = fixture.identity_policy()['principals']
    receiver = fixture.USERS['purchase-receiver']
    finance = [
        fixture.USERS[name]
        for name in ('production', 'department-approver', 'budget-approver', 'purchase-issuer')
    ]
    assert all(grants[actor] == default.identity_policy()['principals'][actor] for actor in finance)
    assert grants[receiver] == {
        'actor_id': receiver,
        'grants': [fixture.grant(fixture.NOVA, [
            'sales.order.read', 'inventory.reservation.read', 'inventory.material-plan.read',
            'procurement.purchase-order.receipt-source.read',
            'inventory.purchase-receipt.read', 'inventory.purchase-receipt.post',
        ])],
    }

    with tempfile.TemporaryDirectory() as directory:
        demo = Path(directory) / 'disposable-preview'
        fixture.prepare(demo)
        credentials = demo / 'credentials.json'
        policy = demo / 'identity-policy.json'
        realm = demo / 'realm/erp4us-preview-realm.json'
        assert {user['id'] for user in json.loads(realm.read_text())['users']} == set(fixture.USERS.values())
        originals = [(path, path.read_bytes()) for path in (credentials, policy, realm)]
        try:
            default.prepare(demo)
        except SystemExit as error:
            assert 'accounts differ' in str(error)
        else:
            raise AssertionError('an existing realm must not be changed to a different role set')
        assert all(path.read_bytes() == before for path, before in originals)

        incomplete = identity(receiving=True)
        missing = Path(directory) / 'missing-prerequisite'
        try:
            incomplete.prepare(missing)
        except SystemExit as error:
            assert 'requires both' in str(error)
        else:
            raise AssertionError('receiving must not skip purchasing approval and issuance')
        assert not missing.exists()

        execution = Path(directory) / 'disposable-execution'
        fixture.prepare(execution, execution=True)
        execution_policy = json.loads((execution / 'identity-policy.json').read_text())
        assert execution_policy['issuer'] == fixture.EXECUTION_ISSUER
        execution_grants = execution_policy['principals']
        assert all(execution_grants[actor] == grant for actor, grant in grants.items())
        assert set(execution_grants) - grants.keys() == {
            subject for subject, _ in fixture.EXECUTION_ROLES.values()
        }
        assert all(path.read_bytes() == before for path, before in originals)


def check_material_evidence():
    baseline = identity(budget=True, issuance=True, receiving=True)
    fixture = identity(budget=True, issuance=True, receiving=True, material_evidence=True)
    subject = '1d227475-9d43-46db-af55-58a20d8b15ce'
    username = 'material-evidence-planner'
    issuer = fixture.EXECUTION_ISSUER
    expected = {
        'actor_id': subject,
        'grants': [{
            'tenant_id': 'ddcae139-c1e8-47d2-8b48-349cb6f30ce5',
            'organization_id': '3e793fb5-75a7-45f6-8f66-45a58fcec674',
            'permissions': [
                'inventory.material-plan.read',
                'manufacturing.plan.read',
                'inventory.production-readiness.read',
            ],
        }],
    }
    ordinary_policy = baseline.identity_policy()
    assert fixture.identity_policy() == ordinary_policy
    assert fixture.identity_policy(execution=True) == baseline.identity_policy(execution=True)
    execution_policy = baseline.identity_policy(issuer, execution=True)
    assert subject not in execution_policy['principals']
    assert fixture.identity_policy(issuer, execution=True) == dict(
        execution_policy, principals=execution_policy['principals'] | {subject: expected}
    )

    with tempfile.TemporaryDirectory() as directory:
        for name, module, execution in (
            ('ordinary', fixture, False),
            ('execution-off', baseline, True),
            ('execution-on', fixture, True),
        ):
            demo = Path(directory) / name
            module.prepare(demo, execution=execution)
            policy = json.loads((demo / 'identity-policy.json').read_text())
            realm = module.EXECUTION_REALM if execution else 'erp4us-preview'
            users = json.loads((demo / f'realm/{realm}-realm.json').read_text())['users']
            assert {user['id'] for user in users} == set(policy['principals'])

            if name == 'execution-on':
                assert policy == fixture.identity_policy(issuer, execution=True)
                [planner] = [user for user in users if user['username'] == username]
                assert planner['id'] == subject
                assert planner['email'] == f'{username}@example.invalid'
            else:
                assert policy == (execution_policy if execution else ordinary_policy)
                assert all(user['username'] != username for user in users)

        missing = Path(directory) / 'no-receiving-proof'
        try:
            identity(material_evidence=True).prepare(missing, execution=True)
        except SystemExit as error:
            assert 'requires the receiving proof' in str(error)
        else:
            raise AssertionError('the planner must not bypass the execution realm prerequisites')
        assert not missing.exists()


def check_supplier_quote():
    baseline = identity(budget=True, issuance=True, receiving=True)
    fixture = identity(budget=True, issuance=True, receiving=True, supplier_quote=True)
    for issuer, execution in ((fixture.EXECUTION_ISSUER, True), ("https://example.invalid", False)):
        assert fixture.identity_policy(issuer, execution=execution) == baseline.identity_policy(
            issuer, execution=execution,
        )

    original = baseline.identity_policy()['principals']
    buyer = fixture.USERS['production']
    username, steward = fixture.CATALOG_STEWARD
    expected_buyer = dict(original[buyer], grants=[fixture.grant(
        fixture.NOVA, original[buyer]['grants'][0]['permissions'] + [
            'master-data.article-pack-rule.read',
            'procurement.supplier-quote-draft.read',
            'procurement.supplier-quote-draft.write',
        ],
    )])
    expected_steward = {'actor_id': steward, 'grants': [fixture.grant(fixture.NOVA, [
        'master-data.article-pack-rule.read', 'master-data.article-pack-rule.write',
        'master-data.unit.register',
    ])]}
    with tempfile.TemporaryDirectory() as directory:
        demo = Path(directory) / 'disposable-quote-preview'
        fixture.prepare(demo)
        policy = json.loads((demo / 'identity-policy.json').read_text())
        assert policy['principals'] == original | {buyer: expected_buyer, steward: expected_steward}
        users = json.loads((demo / 'realm/erp4us-preview-realm.json').read_text())['users']
        assert {user['id'] for user in users} == set(policy['principals'])
        assert [user['id'] for user in users if user['username'] == username] == [steward]


def check_scoped_demo():
    fixture = identity(budget=True, issuance=True, receiving=True, supplier_quote=True)
    profile = json.loads(fixture.SCOPED_DEMO_PROFILE.read_text())
    subject = profile['actor_id']
    [grant] = profile['grants']
    permissions = grant['permissions'] + profile['platform_permissions']
    assert len(permissions) == len(set(permissions)) and all('*' not in name for name in permissions)
    ordinary = fixture.identity_policy()
    execution = fixture.identity_policy(fixture.EXECUTION_ISSUER, execution=True)
    assert subject not in ordinary['principals'] and subject not in execution['principals']
    assert 'demo' not in fixture.preview_accounts(False) and 'demo' not in fixture.preview_accounts(True)

    with tempfile.TemporaryDirectory() as directory:
        demo = Path(directory) / 'scoped-demo'
        fixture.prepare(demo, scoped_demo=True)
        policy = json.loads((demo / 'identity-policy.json').read_text())
        assert policy == {'issuer': fixture.SCOPED_DEMO_ISSUER, 'audience': fixture.AUDIENCE,
                          'principals': {subject: profile}}
        realm = json.loads((demo / f'realm/{fixture.SCOPED_DEMO_REALM}-realm.json').read_text())
        [user] = realm['users']
        assert (user['id'], user['username']) == (subject, 'demo')
        assert 'realmRoles' not in user and 'clientRoles' not in user and 'groups' not in user
        [client] = realm['clients']
        assert client['standardFlowEnabled'] and not client['directAccessGrantsEnabled']
        assert client['attributes']['pkce.code.challenge.method'] == 'S256'
        try:
            fixture.prepare(demo, scoped_demo=True)
        except SystemExit as error:
            assert 'fresh directory' in str(error)
        else:
            raise AssertionError('the Demo profile must not reuse an existing realm')
        assert fixture.identity_policy() == ordinary
        assert fixture.identity_policy(fixture.EXECUTION_ISSUER, execution=True) == execution


if __name__ == '__main__':
    # Inert values for serialization only; this suite never starts an identity provider.
    with patch('secrets.token_urlsafe', return_value='unused-test-placeholder'):
        check_receiving()
        check_material_evidence()
        check_supplier_quote()
        check_scoped_demo()
