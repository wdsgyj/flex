"""Mobile log transport must reject partial benchmark results, never publish them."""
import base64
import binascii
import json
import io
from contextlib import nullcontext, redirect_stdout
import pathlib
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0,str(pathlib.Path(__file__).resolve().parents[2]/'scripts'))
from benchmark_mobile import capture, default_android_device, android_summary, android_awake, android_runs
from benchmark_rpc import validate_capacity_results

def report_fixture():
    rows=[]
    for i in range(23):
        for root in ["map","list"]:
            for mode in ["default-growth","preallocated"]:
                rows.append(dict(payload=str(i),root=root,capacity_mode=mode,initial_capacity_bytes=256 if mode=="default-growth" else 1024,wire_bytes=1024,byte_growth_required=mode=="default-growth",samples=10,p50_us=1,p95_us=2,p99_us=3,ops_per_second=1000,checksum=True))
    return dict(checksum=True,results=[{}]*323,capacity_results=rows)



class MobileCaptureTests(unittest.TestCase):
    def test_all_android_modes_retain_and_verify_matching_artifacts(self):
        for isolates,validation in [(False,False),(True,False),(False,True)]:
            with self.subTest(isolates=isolates,validation=validation),tempfile.TemporaryDirectory() as directory:
                base=pathlib.Path(directory);app=base/'app';out=base/'out';tmp=base/'capture';tmp.mkdir()
                apk=app/'app-release.apk';apk.parent.mkdir();apk.write_bytes(b'apk')
                mapping=app/'build/app/outputs/mapping/release/mapping.txt'
                mapping.parent.mkdir(parents=True);mapping.write_text('mapping')
                native=out/'symbols/android/arm64-v8a/libflex_runtime.so'
                native.parent.mkdir(parents=True);native.write_bytes(b'native-symbols')
                dart=tmp/'symbols/dart/app.android-arm64.symbols'
                dart.parent.mkdir(parents=True);dart.write_bytes(b'dart-symbols')
                props={'ro.product.cpu.abi':'arm64-v8a','ro.kernel.qemu':'0'}
                args=SimpleNamespace(device='phone',runs=1,unassisted=False,isolates=isolates,validation=validation)
                def output(command,**kwargs):return props.get(command[-1],'device')
                def result(*args,**kwargs):
                    kwargs['launch']()
                    return {'validate_data':'true'==run.call_args.args[0][-1]}
                with patch('benchmark_mobile.APP',app),patch('benchmark_mobile.OUT',out),\
                     patch('benchmark_mobile.android_build',return_value=apk),\
                     patch('benchmark_mobile.android_awake',return_value=nullcontext()),\
                     patch('benchmark_mobile.subprocess.check_output',side_effect=output),\
                     patch('benchmark_mobile.subprocess.run'),patch('benchmark_mobile.run') as run,\
                     patch('benchmark_mobile.capture',side_effect=result):
                    android_runs(tmp,args)
                self.assertEqual((tmp/'app-release.apk').read_bytes(),b'apk')
                self.assertEqual((tmp/'symbols/mapping.txt').read_text(),'mapping')
                self.assertEqual((tmp/'symbols/native/arm64-v8a/libflex_runtime.so').read_bytes(),b'native-symbols')
                self.assertEqual(dart.read_bytes(),b'dart-symbols')
                self.assertIn('scripts/check_artifacts.py',run.call_args.args[0])

    def test_awake_setting_restored_after_failure(self):
        with patch('benchmark_mobile.subprocess.check_output', return_value='2\n'), patch('benchmark_mobile.run') as run:
            with self.assertRaisesRegex(RuntimeError, 'measurement'):
                with android_awake(['adb']):
                    raise RuntimeError('measurement')
        self.assertEqual(run.call_args_list[-1].args[0], ['adb', 'shell', 'settings', 'put', 'global', 'stay_on_while_plugged_in', '2'])

    def test_absent_awake_setting_restored_by_deletion(self):
        with patch('benchmark_mobile.subprocess.check_output', return_value='null\n'), patch('benchmark_mobile.run') as run:
            with android_awake(['adb']):
                pass
        self.assertEqual(run.call_args_list[-1].args[0], ['adb', 'shell', 'settings', 'delete', 'global', 'stay_on_while_plugged_in'])

    def test_summary_pairs_routes_and_reports_median_quantiles(self):
        runs=[]
        for scale in [1,100,2]:
            rows=[]
            for consumption in ['read-n','materialize-all']:
                for route,construction in [('method',True),('ffi',True),('socket',True),('ffi',False),('socket',False)]:
                    rows.append(dict(route=route,payload='small',construction=construction,
                        consumption=consumption,concurrency=1,p50_us=10*scale,p95_us=20*scale,p99_us=30*scale))
            capacity=[dict(payload='small',root=root,capacity_mode=mode,
                p50_us=scale,p95_us=2*scale,p99_us=3*scale)
                for root in ['map','list'] for mode in ['default-growth','preallocated']]
            runs.append(dict(results=rows,capacity_results=capacity))
        with redirect_stdout(io.StringIO()):summary=android_summary(dict(runs=runs))
        self.assertEqual(len(summary['rpc']),2)
        self.assertEqual(summary['rpc'][0]['remote_build']['p50_us'],20)
        self.assertEqual(summary['rpc'][0]['method']['p99_us'],60)
        self.assertEqual(summary['capacity'][0]['list_reserved']['p50_us'],2)
        runs[-1]['results'].pop()
        with redirect_stdout(io.StringIO()),self.assertRaisesRegex(RuntimeError,'Incomplete summary pair'):
            android_summary(dict(runs=runs))

    def test_default_android_prefers_the_connected_phone(self):
        with patch('benchmark_mobile.subprocess.check_output',return_value='List of devices attached\nphone\tdevice\nemulator-5580\tdevice\noffline-phone\tunauthorized\n'):
            self.assertEqual(default_android_device(),'phone')

    def test_default_android_falls_back_without_an_authorized_phone(self):
        with patch('benchmark_mobile.subprocess.check_output',return_value='List of devices attached\nemulator-5580\tdevice\nphone\tunauthorized\n'):
            self.assertEqual(default_android_device(),'booted')

    def test_multiple_phones_require_an_explicit_device(self):
        with patch('benchmark_mobile.subprocess.check_output',return_value='List of devices attached\nphone1\tdevice\nphone2\tdevice\n'):
            with self.assertRaisesRegex(RuntimeError,'--device'):
                default_android_device()

    def command(self,lines):
        return [sys.executable,'-u','-c',"import sys;sys.stdout.write("+repr('\n'.join(lines)+'\n')+");sys.stdout.flush()"]

    def chunks(self):
        text=base64.b64encode(json.dumps(report_fixture()).encode()).decode()
        halves=[text[:700],text[700:]]
        return [f'flutter: FLEX_RPC_BENCHMARK_CHUNK {i}/2 {part}' for i,part in enumerate(halves)]

    def test_numbered_chunks_reassemble_even_if_ordered_differently(self):
        chunks=self.chunks()
        result=capture(self.command(['flutter: FLEX_RPC_BENCHMARK_READY',chunks[1],chunks[0],'FLEX_RPC_BENCHMARK_DONE']))
        self.assertEqual(len(result['results']),323)
        self.assertIsNotNone(result['launch_to_ready_us'])

    def test_file_transport_requires_a_complete_matrix(self):
        result=report_fixture()
        self.assertEqual(capture(self.command(['FLEX_RPC_BENCHMARK_FILE']),load_report=lambda:result)['results'],result['results'])
        with self.assertRaisesRegex(RuntimeError,'Incomplete fixture matrix'):
            capture(self.command(['FLEX_RPC_BENCHMARK_FILE']),load_report=lambda:{'checksum':True,'results':[{}]})

    def test_cross_process_capture_requires_the_full_matrix(self):
        local=report_fixture()
        with self.assertRaisesRegex(RuntimeError,'Incomplete fixture matrix'):
            capture(self.command(['FLEX_RPC_BENCHMARK_FILE']),load_report=lambda:local,expected_rows=418)
        remote=report_fixture();remote['results']=[{}]*418
        self.assertEqual(len(capture(self.command(['FLEX_RPC_BENCHMARK_FILE']),load_report=lambda:remote,expected_rows=418)['results']),418)

    def test_capacity_matrix_rejects_missing_pairs_and_insufficient_reservation(self):
        report=report_fixture();validate_capacity_results(report)
        report['capacity_results'].pop()
        with self.assertRaisesRegex(RuntimeError,'Incomplete capacity matrix'):validate_capacity_results(report)
        report=report_fixture();report['capacity_results'][1]['initial_capacity_bytes']=512
        with self.assertRaisesRegex(RuntimeError,'Preallocated capacity insufficient'):validate_capacity_results(report)
        with self.assertRaisesRegex(RuntimeError,'Incomplete capacity matrix'):
            capture(self.command(['FLEX_RPC_BENCHMARK_FILE']),load_report=lambda:dict(checksum=True,results=[{}]*323))

    def test_file_marker_without_transport_is_rejected(self):
        with self.assertRaisesRegex(RuntimeError,'No result file transport'):
            capture(self.command(['FLEX_RPC_BENCHMARK_FILE']))

    def test_missing_chunk_fails(self):
        with self.assertRaisesRegex(RuntimeError,'Missing benchmark chunks'):
            capture(self.command([self.chunks()[0],'FLEX_RPC_BENCHMARK_DONE']))

    def test_duplicate_chunk_fails(self):
        with self.assertRaisesRegex(RuntimeError,'Duplicate benchmark chunk'):
            capture(self.command([self.chunks()[0]]*2))

    def test_truncated_chunk_is_not_accepted_as_result(self):
        chunks=self.chunks();chunks[1]=chunks[1][:-1]
        with self.assertRaises((json.JSONDecodeError,binascii.Error)):
            capture(self.command(chunks+['FLEX_RPC_BENCHMARK_DONE']))

    def test_native_failure_propagates_immediately(self):
        with self.assertRaisesRegex(RuntimeError,'FLEX_BENCHMARK_FAIL fixture'):
            capture(self.command(['FLEX_BENCHMARK_FAIL fixture']))


if __name__=='__main__':unittest.main()
