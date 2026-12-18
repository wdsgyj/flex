"""Reject incomplete, mismatched or incorrectly routed isolate comparisons."""
import contextlib
import io
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / 'scripts'))
from benchmark_isolates import KEY_MODES, KEY_FIELDS, MODES, METHOD_MODES, CONSUMPTIONS, validate_isolate_results, isolate_summary


def fixture():
    rows, topologies = [], []
    for isolate in ['root', 'background']:
        root = isolate == 'root'
        topologies.append(dict(isolate=isolate, threads=[dict(
            caller_tid=10 if root else 11, ffi_tid=10 if root else 11,
            method_tid=10, ffi_main=root, method_main=True, pid=9,
            task_queue_tid=12, task_queue_main=False, task_queue_pid=9)] * 20))
        for payload in map(str, range(23)):
            for mode in MODES:
                for consumption in CONSUMPTIONS:
                    capacity = 256 if mode == 'default-growth' else 1024 if mode == 'preallocated' else None
                    rows.append(dict(isolate=isolate, payload=payload, capacity_mode=mode,
                        consumption=consumption, route=mode if mode in METHOD_MODES else 'ffi',
                        construction=mode != 'reuse', concurrency=1, wire_bytes=1024, samples=60,
                        p50_us=1, p95_us=2, p99_us=3, ops_per_second=1000, checksum=True,
                        initial_capacity_bytes=capacity,
                        byte_growth_required=None if capacity is None else 1024 > capacity))
    keys = [dict(isolate=isolate, fields=count, unicode=unicode, mode=mode,
                 samples=9, iterations_per_sample=100, median_ns=2, min_ns=1, max_ns=3, checksum=True)
            for isolate in ['root', 'background'] for count in KEY_FIELDS
            for unicode in [False, True] for mode in KEY_MODES]
    return dict(checksum=True, results=rows, isolate_topology=topologies, key_lookup=keys)


class IsolateBenchmarkTests(unittest.TestCase):
    def test_complete_matrix_and_per_start_median(self):
        runs = [fixture() for _ in range(3)]
        for run, scale in zip(runs, [1, 100, 2]):
            for row in run['results']:
                for q in ['p50_us', 'p95_us', 'p99_us']:
                    row[q] *= scale
        with contextlib.redirect_stdout(io.StringIO()):
            summary = isolate_summary(dict(runs=runs))
        self.assertEqual(len(summary['rpc']), 92)
        self.assertEqual(summary['rpc'][0]['preallocated']['p50_us'], 2)
        self.assertEqual(summary['rpc'][0]['method']['p99_us'], 6)

    def test_missing_or_duplicate_case_rejected(self):
        report = fixture(); report['results'].pop()
        with self.assertRaisesRegex(RuntimeError, 'Incomplete isolate matrix'):
            validate_isolate_results(report)
        report = fixture(); report['results'][-1] = report['results'][0]
        with self.assertRaisesRegex(RuntimeError, 'Duplicate isolate case'):
            validate_isolate_results(report)

    def test_insufficient_reservation_rejected(self):
        report = fixture()
        next(r for r in report['results'] if r['capacity_mode'] == 'preallocated')['initial_capacity_bytes'] = 512
        with self.assertRaisesRegex(RuntimeError, 'Invalid isolate capacity'):
            validate_isolate_results(report)

    def test_wire_mismatch_rejected(self):
        report = fixture(); report['results'][0]['wire_bytes'] += 1
        with self.assertRaisesRegex(RuntimeError, 'Mismatched isolate wire sizes'):
            validate_isolate_results(report)

    def test_wrong_thread_or_different_process_rejected(self):
        for key, value in [('ffi_tid', 10), ('method_tid', 11), ('method_main', False)]:
            report = fixture(); report['isolate_topology'][1]['threads'][0][key] = value
            with self.assertRaisesRegex(RuntimeError, 'Unexpected isolate thread routing'):
                validate_isolate_results(report)
        report = fixture(); report['isolate_topology'][1]['threads'][0].update(pid=8, task_queue_pid=8)
        with self.assertRaisesRegex(RuntimeError, 'share one process'):
            validate_isolate_results(report)

    def test_task_queue_must_be_off_main_and_same_process(self):
        for key, value in [('task_queue_main', True), ('task_queue_tid', 10),
                           ('task_queue_tid', 11), ('task_queue_pid', 99)]:
            report = fixture()
            report['isolate_topology'][1]['threads'][0][key] = value
            with self.assertRaisesRegex(RuntimeError, 'Unexpected TaskQueue thread routing'):
                validate_isolate_results(report)

    def test_task_queue_may_migrate_between_os_threads(self):
        report = fixture()
        report['isolate_topology'][1]['threads'] = [
            {**probe, 'task_queue_tid': 12 + i}
            for i, probe in enumerate(report['isolate_topology'][1]['threads'])]
        validate_isolate_results(report)

    def test_key_lookup_must_be_complete_checked_and_measured(self):
        report = fixture(); report['key_lookup'].pop()
        with self.assertRaisesRegex(RuntimeError, 'Incomplete key lookup'):
            validate_isolate_results(report)
        report = fixture(); report['key_lookup'][-1] = report['key_lookup'][0]
        with self.assertRaisesRegex(RuntimeError, 'Invalid key lookup matrix'):
            validate_isolate_results(report)
        report = fixture(); report['key_lookup'][0]['checksum'] = False
        with self.assertRaisesRegex(RuntimeError, 'Invalid key lookup matrix'):
            validate_isolate_results(report)
        report = fixture(); report['key_lookup'][0]['median_ns'] = float('nan')
        with self.assertRaisesRegex(RuntimeError, 'Invalid key lookup metrics'):
            validate_isolate_results(report)

    def test_invalid_metrics_and_missing_probes_rejected(self):
        report = fixture(); report['results'][0]['p95_us'] = float('nan')
        with self.assertRaisesRegex(RuntimeError, 'Invalid isolate metrics'):
            validate_isolate_results(report)
        report = fixture(); report['isolate_topology'][1]['threads'].pop()
        with self.assertRaisesRegex(RuntimeError, 'Missing thread probes'):
            validate_isolate_results(report)


if __name__ == '__main__':
    unittest.main()
