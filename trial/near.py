import json,os,shutil,subprocess as sp,sys,time,hashlib,pathlib
# near.py REPO BASE HEAD DIR SHORT-CARGO-COMMAND...
repo,base,head,sub=sys.argv[1:5]; cmd=sys.argv[5:]
R=pathlib.Path('/tmp/near');shutil.rmtree(R,ignore_errors=True);R.mkdir()
SRC,W,T,SET=R/'src',R/'work',R/'target',R/'set.tar.zst'
os.environ['CARGO_TARGET_DIR']=str(T);os.environ['CARGO_TERM_COLOR']='never';os.environ['CARGO_INCREMENTAL']='0'
def run(*a,**k): return sp.run(a,check=True,**k)
run('git','clone','-q',f'https://github.com/{repo}',str(SRC))
def checkout(c):
    shutil.rmtree(W,ignore_errors=True);run('git','clone','-q','--shared','-n',str(SRC),str(W));run('git','-C',str(W),'checkout','-q','--detach',c)
def fetch(): run('cargo','fetch','--locked','-q',cwd=W/sub)
def build():
    t=time.time()
    with open(R/'out.json','w') as o,open(R/'err','w') as e: p=sp.run(['cargo',*cmd,'--locked','--offline','--message-format=json'],cwd=W/sub,stdout=o,stderr=e)
    t=time.time()-t
    if p.returncode: print(open(R/'err').read()[-3000:]);print('FAILED',p.returncode)
    m=[json.loads(l) for l in open(R/'out.json') if l.startswith('{')]
    art=[x for x in m if x['reason']=='compiler-artifact'];ext=lambda x:not x['package_id'].startswith('path+')
    h={}
    for x in art:
        for f in x['filenames']+([x['executable']] if x.get('executable') else []):
            if os.path.isfile(f): h[f]=(ext(x),hashlib.sha256(open(f,'rb').read()).hexdigest(),x['package_id'].split('/')[-1])
    scripts={x['package_id']+x['out_dir']:json.dumps({k:v for k,v in x.items()},sort_keys=True) for x in m if x['reason']=='build-script-executed'}
    for x in m:
        if x['reason']=='build-script-executed' and ext(x):
            for d,_,fs in os.walk(x['out_dir']):
                for f in fs:
                    q=os.path.join(d,f)
                    if os.path.isfile(q): h[q]=(True,hashlib.sha256(open(q,'rb').read()).hexdigest(),'OUT_DIR '+x['package_id'].split('/')[-1])
    built=sorted({x['package_id'].split('/')[-1] for x in art if ext(x) and not x['fresh']})
    return dict(t=t,h=h,s=scripts,ext=sum(map(ext,art)),built=built,nb=sum(ext(x) and not x['fresh'] for x in art),ok=p.returncode==0)
def prune():
    md=json.loads(run('cargo','metadata','--no-deps','--offline','--format-version=1',cwd=W/sub,capture_output=True).stdout)
    allp=json.loads(run('cargo','metadata','--offline','--format-version=1',cwd=W/sub,capture_output=True).stdout)
    own=[p for p in allp['packages'] if p['source'] is None]; names={p['name'] for p in own}; tn={t['name'].replace('-','_') for p in own for t in p['targets']}|{t['name'] for p in own for t in p['targets']}
    for prof in T.glob('**/build'):
        prof=prof.parent
        if not prof.is_dir(): continue
        shutil.rmtree(prof/'incremental',ignore_errors=True);shutil.rmtree(prof/'examples',ignore_errors=True)
        for f in list(prof.iterdir()):
            if f.is_file() and not f.name.startswith('.'): f.unlink()
        for d in ('.fingerprint','build'):
            for f in (prof/d).iterdir() if (prof/d).is_dir() else []:
                if f.name in names or f.name.rsplit('-',1)[0] in names: shutil.rmtree(f)
        for f in (prof/'deps').iterdir() if (prof/'deps').is_dir() else []:
            n=f.name.split('.')[0].rsplit('-',1)[0]
            if f.is_file() and (n in tn or n.removeprefix('lib') in tn): f.unlink()
def pack():
    prune();run('bash','-c',f'tar -C {T} -c . | zstd -q -3 -T0 -f -o {SET}');return SET.stat().st_size/1e6
def restore():
    shutil.rmtree(T,ignore_errors=True);T.mkdir();t=time.time();run('bash','-c',f'zstd -q -dc {SET} | tar -C {T} -x');return time.time()-t
def cmp(a,b,ref,what):
    for e in (True,False):
        ka={k for k,v in a['h'].items() if v[0]==e};kb={k for k,v in b['h'].items() if v[0]==e}
        d=sorted({a['h'][k][2] for k in ka&kb if a['h'][k][1]!=b['h'][k][1]})
        print(f"  {what}: {'dependencies' if e else 'own'}: {len(ka&kb)} files of the same name, only in one {len(ka^kb)}, other content {len(d)} {d[:12]}")
    print('  build scripts say the same:',a['s']==b['s'])
print('##',repo,base,'->',head,sub,' '.join(cmd),flush=True)
checkout(head);fetch();checkout(base);fetch()
shutil.rmtree(T,ignore_errors=True);b=build();print(f"base cold {b['t']:.1f} s, {b['nb']} of {b['ext']} dependency units",flush=True);mb=pack()
S0=R/'near.tar.zst';shutil.move(SET,S0)
colds=[];nears=[]
for i in range(2):
    shutil.rmtree(T,ignore_errors=True);checkout(head);c=build();colds.append(c);print(f"head cold {c['t']:.1f} s ({c['nb']} units)",flush=True)
run('bash','-c','true');mb2=pack()
S1=R/'exact.tar.zst';shutil.move(SET,S1)
for i in range(2):
    shutil.copy(S0,SET);u=restore();checkout(head);n=build();nears.append(n);print(f"head from nearest {n['t']:.1f} s + unpack {u:.1f} s, {mb:.0f} MB, {n['nb']} units built: {n['built'][:30]}",flush=True)
    shutil.copy(S1,SET);u=restore();checkout(head);x=build();print(f"head from exact {x['t']:.1f} s + unpack {u:.1f} s, {mb2:.0f} MB, {x['nb']} units built",flush=True)
cmp(colds[0],colds[1],None,'cold and cold');cmp(colds[0],nears[0],None,'cold and nearest');cmp(colds[0],x,None,'cold and exact')
