"""Paired rescan measurements must be complete and use equal wire sizes."""
import contextlib
import io
import pathlib
import sys
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[2] / 'scripts'))
from benchmark_validation import PAYLOADS, MODES, validate_validation_results, validation_summary
from test_benchmark_mobile import report_fixture


def fixture(flag=False, trial=0):
    result = report_fixture()
    result.update(validate_data=flag, remote_validate_data=flag, trial=trial, topology=dict(caller_pid=1, native_pid=1, remote_pid=2))
    result['results'] = [dict(payload=p, capacity_mode=m, consumption=c,
        route='method' if m == 'method' else 'socket' if m.startswith('socket-') else 'ffi', construction=not m.endswith('reuse'),
        concurrency=1, samples=60, p50_us=2 if flag else 1, p95_us=3, p99_us=4,
        ops_per_second=1000, wire_bytes=1024, checksum=True,
        initial_capacity_bytes=1024 if m.endswith('preallocated') else 256 if m.endswith('default-growth') else None)
        for p in PAYLOADS for m in MODES for c in ['read-n', 'materialize-all']]
    return result


class ValidationBenchmarkTests(unittest.TestCase):
    def test_complete_pair_and_summary(self):
        with contextlib.redirect_stdout(io.StringIO()):
            result = validation_summary(dict(runs=[fixture(), fixture(True)]))
        self.assertEqual(len(result['capacity']), 92)
        self.assertEqual(len(result['rpc']), 56)
        self.assertEqual(result['rpc'][0]['p50_reduction_percent'], 50)

    def test_missing_duplicate_and_misrouted_case(self):
        report = fixture(); report['results'].pop()
        with self.assertRaisesRegex(RuntimeError, 'Incomplete validation matrix'):
            validate_validation_results(report)
        report = fixture(); report['results'][-1] = report['results'][0]
        with self.assertRaisesRegex(RuntimeError, 'duplicate validation case'):
            validate_validation_results(report)
        report = fixture(); report['results'][0]['route'] = 'ffi'
        with self.assertRaisesRegex(RuntimeError, 'Invalid validation metrics'):
            validate_validation_results(report)

    def test_missing_policy_or_start_pair(self):
        report = fixture(); report.pop('validate_data')
        with self.assertRaisesRegex(RuntimeError, 'Missing effective data validation policy'):
            validate_validation_results(report)
        with self.assertRaisesRegex(RuntimeError, 'Missing validation start pair'):
            validation_summary(dict(runs=[fixture()]))
        with self.assertRaisesRegex(RuntimeError, 'Duplicate validation start'):
            validation_summary(dict(runs=[fixture(), fixture()]))

    def test_remote_policy_mismatch_rejected(self):
        report = fixture(); report['remote_validate_data'] = True
        with self.assertRaisesRegex(RuntimeError, 'Remote validation policy mismatch'):
            validate_validation_results(report)

    def test_cross_policy_wire_mismatch(self):
        report = fixture(True)
        report['results'][0]['wire_bytes'] += 1
        with self.assertRaisesRegex(RuntimeError, 'Validation wire sizes differ'):
            validation_summary(dict(runs=[fixture(), report]))

    def test_capacity_and_quantile_checks(self):
        report = fixture()
        next(r for r in report['results'] if r['capacity_mode'] == 'preallocated')['initial_capacity_bytes'] = 256
        with self.assertRaisesRegex(RuntimeError, 'Invalid validation reservation'):
            validate_validation_results(report)
        report = fixture(); report['results'][0]['p99_us'] = 0
        with self.assertRaisesRegex(RuntimeError, 'Invalid validation metrics'):
            validate_validation_results(report)


if __name__ == '__main__':
    unittest.main()
