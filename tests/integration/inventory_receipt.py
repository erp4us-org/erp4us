"""Run Inventory persistence and production delivery proofs on disposable dependencies."""

from contextlib import nullcontext
import os
import subprocess
from urllib.parse import urlsplit
from uuid import uuid4

from fixture_mongo import fixture_replica_set
from fixture_nats import fixture_jetstream
from fixture_stock_broker import fixture_stock_broker


def main():
    module = 'receipt::mongo::tests::'
    novamotion = 'novamotion::mongo_reconciles_all_novamotion_materials_and_final_holds'
    acl = 'receipt::mongo::receive::tests::acl::stock_roles_only_publish_and_pull_their_exact_routes'
    tests = tuple(module + case for case in (
        'mongo_competing_lots_and_rollback_keep_all_effects_atomic',
        'mongo_recovers_the_same_lot_until_deliberately_advancing_the_current_intent',
        'mongo_application_replays_before_contacting_the_owner',
        'located::mongo_located_receipts_preserve_holds_and_share_the_pool_receipt_limit',
        'checkpoint::mongo_checkpoint_attests_only_committed_exact_line_history',
        'checkpoint::mongo_timing_reports_the_bound_without_returning_a_partial_history',
        'mongo_observes_committed_held_inputs_for_the_frozen_run',
        'mongo_posts_leaf_production_once_and_recovers_the_original_result',
        'mongo_consumes_exact_child_holds_and_reserves_final_output_for_sales',
        novamotion,
    )) + (
        'material_plan::exact::tests::scoped_owner_reads_exact_evidence_without_registering_a_route',
        'material_plan::exact::saved::owner::tests::mongo_admits_exact_plans_and_replays_allocations',
        'material_plan::exact::saved::owner::tests::mongo_legacy_stock_writes_refuse_an_unsupported_balance_version',
        'stock_admission::tests::mongo_missing_balance_admission_serializes_with_legacy_zero_allocation',
        'stock_admission::tests::mongo_refuses_pre_guard_stock_evidence',
        'material_plan::exact::saved::receiving::tests::mongo_posts_exact_receipts_with_frozen_deltas_and_atomic_replay',
        'material_plan::exact::saved::receiving::tests::mongo_exact_confirmation_competes_with_legacy_zero_allocation',
        'order_receipt::version_tests::stock_from_before_versions_is_received_allocated_and_shipped_as_the_first_release',
        'stock_correction::http::migrate::tests::migrate_existing_stock_in_pages',
        acl,
    )
    cargo = ['cargo', 'test', '--locked', '-p', 'inventory']
    # Check the exact names before starting Docker: libtest succeeds if zero match.
    ignored = subprocess.check_output(
        [*cargo, '--', '--ignored', '--list'], text=True, timeout=120,
    ).splitlines()
    for test in tests:
        if f'{test}: test' not in ignored:
            raise RuntimeError(f'expected ignored Inventory test not found: {test}')
    for test in tests:
        if test == acl:
            with fixture_stock_broker() as access:
                env = dict(os.environ, ERP4US_STOCK_BROKER_TEST_ACCESS=access)
                subprocess.run(
                    [*cargo, '--', '--ignored', '--exact', test], env=env, check=True, timeout=120,
                )
            continue
        database = f'inventory_receipt_test_{uuid4().hex}'
        broker = fixture_jetstream() if test == module + novamotion else nullcontext()
        with broker as port, fixture_replica_set(database) as (uri, _, _):
            scoped_uri = urlsplit(uri)._replace(path=f'/{database}').geturl()
            env = dict(os.environ, INVENTORY_RECEIPT_TEST_MONGO_URI=scoped_uri)
            if port is not None:
                env['INVENTORY_PRODUCTION_TEST_NATS_PORT'] = port
            subprocess.run(
                [*cargo, '--', '--ignored', '--exact', test], env=env, check=True, timeout=120,
            )


if __name__ == '__main__':
    main()
