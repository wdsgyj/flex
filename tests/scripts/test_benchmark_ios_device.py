"""Reject incomplete physical-device samples and preserve paired capacity summaries."""
import copy
import pathlib
import sys
import unittest
from types import SimpleNamespace
from unittest.mock import patch
sys.path.insert(0,str(pathlib.Path(__file__).resolve().parents[2]/'scripts'))
from benchmark_ios_device import validate_result, summarize, capture


def fixture(scale=1):
    payloads=['small']+[f'p{i}' for i in range(22)]
    metrics=dict(samples=60,p50_us=scale,p95_us=2*scale,p99_us=3*scale,ops_per_second=1000)
    rpc=[dict(route=route,payload=p,construction=construct,consumption=consume,concurrency=1,**metrics)
        for p in payloads for route in ['method','binary','ffi','build','codec']
        for construct in ([True,False] if route in ['binary','ffi'] else [True])
        for consume in ['read-n','materialize-all']]
    rpc.append(dict(route='ffi',payload='small',construction=False,consumption='read-n',concurrency=4,**metrics))
    capacity=[dict(payload=p,root=root,capacity_mode=mode,initial_capacity_bytes=256 if mode=='default-growth' else 1024,
        wire_bytes=1024,byte_growth_required=mode=='default-growth',checksum=True,**metrics)
        for p in payloads for root in ['map','list'] for mode in ['default-growth','preallocated']]
    return dict(local_only=True,checksum=True,results=rpc,capacity_results=capacity)


class IOSDeviceTests(unittest.TestCase):
    def test_complete_matrix(self):
        validate_result(fixture())

    def test_missing_or_duplicate_rpc(self):
        for change in ['missing','duplicate']:
            result=fixture()
            if change=='missing':result['results'].pop()
            else:result['results'][-1]=copy.deepcopy(result['results'][0])
            with self.subTest(change=change),self.assertRaises(RuntimeError):validate_result(result)

    def test_wrong_route_cannot_replace_a_valid_row(self):
        result=fixture();result['results'][0]['route']='socket'
        with self.assertRaisesRegex(RuntimeError,'Mismatched'):validate_result(result)

    def test_invalid_quantiles(self):
        for value in [0,-1,float('nan'),float('inf'),4]:
            result=fixture();result['results'][0]['p50_us']=value
            with self.subTest(value=value),self.assertRaisesRegex(RuntimeError,'metrics'):validate_result(result)

    def test_capacity_pair_must_avoid_growth_and_match_wire(self):
        for field,value in [('byte_growth_required',True),('wire_bytes',2048),('checksum',False)]:
            result=fixture();result['capacity_results'][1][field]=value
            with self.subTest(field=field),self.assertRaises(RuntimeError):validate_result(result)

    def test_summary_uses_per_start_median_and_keeps_both_capacity_modes(self):
        summary=summarize([fixture(1),fixture(100),fixture(2)])
        self.assertEqual(len(summary['rpc']),46)
        self.assertEqual(len(summary['capacity']),23)
        self.assertEqual(summary['rpc'][0]['method']['p50_us'],2)
        self.assertEqual(summary['rpc'][0]['local_reuse']['p99_us'],6)
        self.assertEqual(summary['capacity'][0]['map_default']['p50_us'],2)
        self.assertEqual(summary['capacity'][0]['list_reserved']['p95_us'],4)

    def test_lock_failure_stops_only_owned_process_and_releases_assertion(self):
        commands=[];lock_reads=0
        def command(args, **kwargs):
            nonlocal lock_reads
            cmd=args[-1];commands.append(cmd)
            out='';code=0
            if cmd=='uicache -i dev.flex.benchmark':out='Path: /private/apps/Runner.app\nContainer Path: /private/data/ours\n'
            elif cmd=='uicache -i dev.flex.devicecontrol':out='Path: /private/apps/Wake.app\n'
            elif cmd=='ps -axo pid,command':out='99 /private/apps/Runner.app/Runner\n7 /private/apps/Other.app/Runner\n'
            elif cmd.endswith('/Wake lockconfig'):
                lock_reads+=1
                out='IOS_LOCK_CONFIG user=60 effective=60' if lock_reads!=2 else 'IOS_LOCK_CONFIG user=2147483647 effective=2147483647'
            elif cmd.startswith('nohup '):out='88\n'
            elif cmd=='cat /private/data/ours/tmp/flex-awake.log':out='IOS_AWAKE_ASSERTION code=0 id=1\n'
            elif cmd.endswith('/Wake keepawake'):code=8
            elif cmd=='ps -o command= -p 88':out='/private/apps/Wake.app/Wake holdawake'
            return SimpleNamespace(stdout=out,stderr='locked' if code else '',returncode=code)
        with patch('benchmark_ios_device.subprocess.run',side_effect=command):
            with self.assertRaisesRegex(RuntimeError,'locked'):
                capture(SimpleNamespace(host='test',control_path=None,runs=1))
        self.assertIn('kill -TERM 99',commands)
        self.assertIn('kill -TERM 88',commands)
        self.assertNotIn('kill -TERM 7',commands)

    def test_summary_rejects_missing_pair(self):
        result=fixture();result['results'].pop(0)
        with self.assertRaisesRegex(RuntimeError,'Incomplete summary pair'):summarize([result])


if __name__=='__main__':unittest.main()
