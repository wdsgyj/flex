#!/usr/bin/env python3
"""P8 native memory diagnostics and repeated fault/concurrency acceptance.

Uses temporary compiler output and keeps no logs/evidence files. Requires an
installed nightly toolchain with AddressSanitizer support for the host target.
"""
import argparse, os, platform, subprocess
from build_support import ROOT, temporary

def main():
    parser=argparse.ArgumentParser()
    parser.add_argument('--rounds',type=int,default=20)
    parser.add_argument('--sanitizer',choices=['address','thread'],default='address')
    args=parser.parse_args()
    assert 1<=args.rounds<=1000
    host='aarch64-apple-darwin' if platform.system()=='Darwin' else 'x86_64-unknown-linux-gnu'
    if platform.system()=='Darwin': assert platform.machine()=='arm64'
    with temporary('p8-'+args.sanitizer) as cache:
        env={**os.environ,'CARGO_TARGET_DIR':str(cache), 'RUSTFLAGS':'-Zsanitizer='+args.sanitizer,
             'ASAN_OPTIONS':'detect_leaks=0:halt_on_error=1','TSAN_OPTIONS':'halt_on_error=1'}
        # Use the supported host std with native tests. All product Rust code and
        # dependencies are instrumented; proc macros remain host tools.
        base=['cargo','+nightly','test','--locked','--target',host]
        if args.sanitizer=='thread':
            base+=['-Zbuild-std']
            # Keep harness tests separate; each RPC/Debug test still creates its
            # own concurrent callers/workers. This avoids unrelated test teardown
            # reusing Darwin TLS/errno storage while another harness test starts.
            env['RUST_TEST_THREADS']='1'
        def run(extra):
            command=base+extra
            print('+',' '.join(command),flush=True)
            subprocess.run(command,cwd=ROOT,env=env,check=True)
        run(['--workspace','--lib','--tests'])
        # Rust's detached process-lifetime workers keep libtest/TLS allocations
        # alive until process exit. Run LSan separately on the data-only binaries
        # so those framework allocations cannot obscure data lifetime defects.
        if args.sanitizer=='address':
            env['ASAN_OPTIONS']='detect_leaks=1:halt_on_error=1'
            run(['--test','data'])
            env['ASAN_OPTIONS']='detect_leaks=0:halt_on_error=1'
        for _ in range(args.rounds):
            run(['--test','debug','--test','rpc','--test','stream','--test','remote_rpc','--test','upgrade'])
if __name__=='__main__':main()
