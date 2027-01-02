import subprocess as sp,sys,time,shutil,os
os.environ.update(CARGO_TARGET_DIR='/tmp/all/target',CARGO_INCREMENTAL='0',CARGO_TERM_COLOR='never')
for r in sys.argv[1:]:
    shutil.rmtree('/tmp/all',ignore_errors=True);os.makedirs('/tmp/all');w='/tmp/all/w'
    sp.run(['git','clone','-q','--depth','1','https://github.com/'+r,w],check=True)
    for d in ('.','desktop') if os.path.exists(w+'/desktop/Cargo.lock') else ('.',):
        f=w+'/'+d+'/rust-toolchain.toml'
        if not os.path.exists(f): f=w+'/rust-toolchain.toml'
        env=dict(os.environ,RUSTUP_TOOLCHAIN='1.101.0');c=w+'/'+d
        if sp.run(['cargo','fetch','--locked','-q'],cwd=c,env=env).returncode: print(r,d,'fetch failed');continue
        for a in (['clippy','--all-targets'],['test','--no-run']):
            shutil.rmtree('/tmp/all/target',ignore_errors=True);t=time.time();p=sp.run(['cargo',*a,'--workspace','--locked','--offline'],cwd=c,env=env,capture_output=True,text=True)
            print(f"{r} {d} {' '.join(a)}: {time.time()-t:.0f} s, {p.stderr.count('Compiling')+p.stderr.count('Checking')} crates, exit {p.returncode}",flush=True)
            if p.returncode: print(p.stderr[-500:])
