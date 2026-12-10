"""Validate and summarize same-start Android root/background isolate measurements."""
import math
import statistics

METHOD_MODES = {'method', 'method-task-queue'}
MODES = ['method', 'method-task-queue', 'default-growth', 'preallocated', 'reuse']
CONSUMPTIONS = ['read-n', 'materialize-all']
RPC_ROWS = 23 * 2 * len(MODES) * len(CONSUMPTIONS)


KEY_MODES = ['read-key', 'read-prepared', 'read-index', 'locate-read', 'scan-key', 'scan-index']
KEY_FIELDS = [1, 16, 64, 512, 4096]


def validate_key_results(rows):
    expected = {(isolate, count, unicode, mode)
                for isolate in ['root', 'background'] for count in KEY_FIELDS
                for unicode in [False, True] for mode in KEY_MODES}
    seen = set()
    for row in rows:
        key = (row['isolate'], row['fields'], row['unicode'], row['mode'])
        if key not in expected or key in seen or not row.get('checksum'):
            raise RuntimeError('Invalid key lookup matrix')
        seen.add(key)
        if (row['samples'] != 9 or row['iterations_per_sample'] <= 0 or
                any(not isinstance(row.get(q), (int, float)) or not math.isfinite(row[q]) or row[q] <= 0
                    for q in ['min_ns', 'median_ns', 'max_ns']) or
                not row['min_ns'] <= row['median_ns'] <= row['max_ns']):
            raise RuntimeError('Invalid key lookup metrics')
    if seen != expected:
        raise RuntimeError('Incomplete key lookup matrix')


def validate_isolate_results(report):
    validate_key_results(report.get('key_lookup', []))
    rows = report.get('results', [])
    if not report.get('checksum') or len(rows) != RPC_ROWS:
        raise RuntimeError('Incomplete isolate matrix')
    indexed = {}
    for row in rows:
        key = (row['isolate'], row['payload'], row['capacity_mode'], row['consumption'])
        if key in indexed:
            raise RuntimeError('Duplicate isolate case')
        indexed[key] = row
        mode = row['capacity_mode']
        if (row['isolate'] not in {'root', 'background'} or mode not in MODES or
                row['consumption'] not in CONSUMPTIONS or
                row['route'] != (mode if mode in METHOD_MODES else 'ffi') or
                row['construction'] != (mode != 'reuse') or row['concurrency'] != 1):
            raise RuntimeError('Invalid isolate case')
        if not row.get('checksum') or any(
                not isinstance(row.get(k), (int, float)) or not math.isfinite(row[k]) or row[k] <= 0
                for k in ['wire_bytes', 'samples', 'p50_us', 'p95_us', 'p99_us', 'ops_per_second']):
            raise RuntimeError('Invalid isolate metrics')
        if not row['p50_us'] <= row['p95_us'] <= row['p99_us']:
            raise RuntimeError('Invalid isolate quantiles')
        capacity = row.get('initial_capacity_bytes')
        if mode in {'default-growth', 'preallocated'}:
            expected = 256 if mode == 'default-growth' else max(256, row['wire_bytes'])
            if capacity != expected or row.get('byte_growth_required') != (row['wire_bytes'] > expected):
                raise RuntimeError('Invalid isolate capacity')
        elif capacity is not None or row.get('byte_growth_required') is not None:
            raise RuntimeError('Unexpected isolate capacity')
    payloads = {row['payload'] for row in rows}
    if len(payloads) != 23:
        raise RuntimeError('Incomplete isolate payloads')
    for payload in payloads:
        sizes = set()
        for isolate in ['root', 'background']:
            for mode in MODES:
                for consumption in CONSUMPTIONS:
                    row = indexed.get((isolate, payload, mode, consumption))
                    if row is None:
                        raise RuntimeError('Incomplete isolate pair')
                    sizes.add(row['wire_bytes'])
        if len(sizes) != 1:
            raise RuntimeError('Mismatched isolate wire sizes')
    topologies = report.get('isolate_topology', [])
    if len(topologies) != 2 or {t['isolate'] for t in topologies} != {'root', 'background'}:
        raise RuntimeError('Missing isolate topology')
    pids, main_tids = set(), set()
    for topology in topologies:
        root = topology['isolate'] == 'root'
        probes = topology['threads']
        if len(probes) != 20:
            raise RuntimeError('Missing thread probes')
        for probe in probes:
            if (probe['caller_tid'] != probe['ffi_tid'] or probe['ffi_main'] != root or
                    probe['method_main'] is not True or
                    (probe['caller_tid'] == probe['method_tid']) != root):
                raise RuntimeError('Unexpected isolate thread routing')
            if (probe.get('task_queue_main') is not False or
                    probe.get('task_queue_pid') != probe['pid'] or
                    not isinstance(probe.get('task_queue_tid'), int) or
                    probe['task_queue_tid'] <= 0 or
                    probe['task_queue_tid'] in {probe['caller_tid'], probe['method_tid']}):
                raise RuntimeError('Unexpected TaskQueue thread routing')
            pids.add(probe['pid'])
            main_tids.add(probe['method_tid'])
    if len(pids) != 1 or len(main_tids) != 1:
        raise RuntimeError('Isolates must share one process and platform thread')


def isolate_summary(report):
    runs = report['runs']
    for run in runs:
        validate_isolate_results(run)
    payloads = list(dict.fromkeys(row['payload'] for row in runs[0]['results']))
    rows = []
    for consumption in CONSUMPTIONS:
        for isolate in ['root', 'background']:
            print(f'ANDROID {isolate} {consumption}: median per-start P50 (us)', flush=True)
            print('payload | MethodChannel main | MethodChannel TaskQueue | Flex default | Flex reserved | Flex reuse', flush=True)
            for payload in payloads:
                row = dict(isolate=isolate, consumption=consumption, payload=payload)
                for mode in MODES:
                    selected = [next(r for r in run['results'] if
                                     r['isolate'] == isolate and r['payload'] == payload and
                                     r['consumption'] == consumption and r['capacity_mode'] == mode)
                                for run in runs]
                    row[mode] = {q: statistics.median(r[q] for r in selected)
                                 for q in ['p50_us', 'p95_us', 'p99_us']}
                rows.append(row)
                print(payload + ' | ' + ' | '.join(f"{row[m]['p50_us']:.1f}" for m in MODES), flush=True)
    key_rows = []
    for key in runs[0]['key_lookup']:
        selected = [next(r for r in run['key_lookup'] if all(r[k] == key[k]
                    for k in ['isolate', 'fields', 'unicode', 'mode'])) for run in runs]
        key_rows.append({**{k: key[k] for k in ['isolate', 'fields', 'unicode', 'mode']},
                         'median_ns': statistics.median(r['median_ns'] for r in selected)})
    print('KEY LOOKUP: same-buffer median ns/read or ns/full scan; setup excluded', flush=True)
    for row in key_rows:
        print(' | '.join(str(row[k]) for k in ['isolate', 'fields', 'unicode', 'mode']) +
              f" | {row['median_ns']:.1f}", flush=True)
    return {'key_lookup': key_rows, 'aggregation': 'median of per-start quantiles, microseconds; not pooled quantiles', 'rpc': rows}
