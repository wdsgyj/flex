"""Never accept a cache measurement that did not exercise its matching matrix."""
import pathlib
import sys
import unittest
sys.path.insert(0,str(pathlib.Path(__file__).resolve().parents[2]/'scripts'))
from benchmark_small_blocks import validate_result


def fixture(mode):
    return {'mode':mode,'results':[dict(case=case,capacity=capacity,threads=threads,
        p50_us=1,p95_us=2,p99_us=3,batches=300*threads,cache_hits=0 if mode=='system' else 100)
        for case in ['allocate-zero','writer-commit','writer-rpc']
        for capacity in [256,512,1024,2048,4096] for threads in [1,4]]}


class SmallBlockMeasurements(unittest.TestCase):
    def test_all_paths_and_thread_counts_are_required(self):
        for mode in ['system','shared','thread']:
            result=fixture(mode);validate_result(result,mode)
            result['results'][-1]=result['results'][0]
            with self.assertRaisesRegex(RuntimeError,'Incomplete allocator matrix'):
                validate_result(result,mode)

    def test_rejects_unexercised_cache_and_invalid_quantiles(self):
        result=fixture('shared');result['results'][0]['cache_hits']=0
        with self.assertRaisesRegex(RuntimeError,'never exercised'):validate_result(result,'shared')
        result=fixture('system');result['results'][0]['cache_hits']=1
        with self.assertRaisesRegex(RuntimeError,'unexpectedly enabled'):validate_result(result,'system')
        result=fixture('thread');result['results'][0]['p95_us']=4
        with self.assertRaisesRegex(RuntimeError,'Invalid allocator'):validate_result(result,'thread')
