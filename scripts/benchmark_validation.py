"""Validate and summarize same-APK all-source wire validation comparisons."""
import statistics
from benchmark_rpc import validate_capacity_results

PAYLOADS = ['small', 'map512', 'map4096', 'blob1024k']
MODES = ['method', 'default-growth', 'preallocated', 'reuse',
         'socket-default-growth', 'socket-preallocated', 'socket-reuse']
QUANTILES = ['p50_us', 'p95_us', 'p99_us']


def validate_validation_results(result):
    validate_capacity_results(result)
    if type(result.get('validate_data')) is not bool:
        raise RuntimeError('Missing effective data validation policy')
    if result.get('remote_validate_data') is not result['validate_data']:
        raise RuntimeError('Remote validation policy mismatch')
    topology = result.get('topology', {})
    if (not topology.get('caller_pid') or topology.get('caller_pid') != topology.get('native_pid') or
            not topology.get('remote_pid') or topology.get('remote_pid') == topology.get('caller_pid')):
        raise RuntimeError('Invalid validation process topology')
    expected = {(p, m, c) for p in PAYLOADS for m in MODES for c in ['read-n', 'materialize-all']}
    seen = set()
    for row in result['results']:
        key = (row['payload'], row['capacity_mode'], row['consumption'])
        if key not in expected or key in seen:
            raise RuntimeError('Unexpected or duplicate validation case')
        seen.add(key)
        mode = row['capacity_mode']
        if (row['route'] != ('method' if mode == 'method' else 'socket' if mode.startswith('socket-') else 'ffi') or
                row['construction'] != (not mode.endswith('reuse')) or row['concurrency'] != 1 or
                not row.get('checksum') or row['samples'] <= 0 or
                not 0 < row['p50_us'] <= row['p95_us'] <= row['p99_us'] or row['ops_per_second'] <= 0):
            raise RuntimeError('Invalid validation metrics')
        if mode.endswith(('default-growth', 'preallocated')):
            capacity = max(256, row['wire_bytes']) if mode.endswith('preallocated') else 256
            if row['initial_capacity_bytes'] != capacity:
                raise RuntimeError('Invalid validation reservation')
    if seen != expected:
        raise RuntimeError('Incomplete validation matrix')


def validation_summary(report):
    runs = report['runs']
    paired = {}
    for run in runs:
        validate_validation_results(run)
        key = (run['trial'], run['validate_data'])
        if key in paired:
            raise RuntimeError('Duplicate validation start')
        paired[key] = run
    trials = {r['trial'] for r in runs}
    for trial in trials:
        if any((trial, flag) not in paired for flag in [False, True]):
            raise RuntimeError('Missing validation start pair')
        a, b = paired[trial, False], paired[trial, True]
        for table, keys in [('capacity_results', ['payload', 'root', 'capacity_mode']),
                            ('results', ['payload', 'capacity_mode', 'consumption'])]:
            wires = [{tuple(r[k] for k in keys): r['wire_bytes'] for r in run[table]} for run in [a, b]]
            if wires[0] != wires[1]:
                raise RuntimeError('Validation wire sizes differ')
    summary = {'aggregation': 'median of per-start quantiles, microseconds; not pooled quantiles',
               'capacity': [], 'rpc': []}
    for table, label, keys in [('capacity_results', 'capacity', ['payload', 'root', 'capacity_mode']),
                                ('results', 'rpc', ['payload', 'capacity_mode', 'consumption'])]:
        for reference in runs[0][table]:
            match = {k: reference[k] for k in keys}
            row = dict(match)
            for flag, name in [(True, 'enabled'), (False, 'disabled')]:
                selected = [r for run in runs if run['validate_data'] == flag
                            for r in run[table] if all(r[k] == v for k, v in match.items())]
                row[name] = {q: statistics.median(r[q] for r in selected) for q in QUANTILES}
                row[name]['per_start_p50_us'] = [r['p50_us'] for r in selected]
            row['p50_reduction_percent'] = 100 * (1 - row['disabled']['p50_us'] / row['enabled']['p50_us'])
            summary[label].append(row)
    print('ANDROID all-source wire validation enabled -> disabled, median P50 us', flush=True)
    for row in summary['capacity']:
        if row['root'] == 'map':
            print(f"{row['payload']} {row['capacity_mode']}: {row['enabled']['p50_us']:.3f} -> {row['disabled']['p50_us']:.3f} ({row['p50_reduction_percent']:.1f}% reduction)", flush=True)
    print('ANDROID RPC rescan enabled -> disabled, median P50 us; read-n includes getter', flush=True)
    for row in summary['rpc']:
        print(f"{row['payload']} {row['consumption']} {row['capacity_mode']}: {row['enabled']['p50_us']:.3f} -> {row['disabled']['p50_us']:.3f} ({row['p50_reduction_percent']:.1f}% reduction)", flush=True)
    return summary
