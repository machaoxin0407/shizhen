"""Real Windows desktop + stdio queue regression. Run with no live desktop.
Pass the build folder as argv[1]. Uses a disposable profile and loopback only.
"""
import concurrent.futures, json, os, subprocess as sp, sys, tempfile, threading, time, uuid
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT/'tests'))
import fixtures

class Handler(SimpleHTTPRequestHandler):
    def log_message(self,*args): pass
    def copyfile(self,source,outputfile):
        try:
            while chunk := source.read(65536):
                outputfile.write(chunk)
                if 'slow' in self.path:
                    time.sleep(.1)
        except (BrokenPipeError,ConnectionResetError,ConnectionAbortedError):
            pass

def until(fn,seconds=35):
    start=time.monotonic()
    while time.monotonic()-start<seconds:
        v=fn()
        if v: return v
        time.sleep(.15)
    raise AssertionError('timeout: '+str(fn))

def main(home,bin_dir):
    desktop=bin_dir/'shizhen.exe'
    if not desktop.exists(): desktop=bin_dir/'拾帧.exe'
    cli=bin_dir/'shizhen-cli.exe'
    assert desktop.is_file() and cli.is_file()
    assert not sp.run(['powershell.exe','-NoProfile','-Command',
        'if (Get-Process 拾帧,shizhen -ErrorAction SilentlyContinue) { exit 1 }; exit 0']).returncode, 'desktop already running'
    fixtures.generate()
    os.chdir(fixtures.DATA)
    server=ThreadingHTTPServer(('127.0.0.1',0),Handler)
    threading.Thread(target=server.serve_forever,daemon=True).start()
    base=f'http://127.0.0.1:{server.server_port}/'
    out=home/'out'
    for sub in ('user','out','local','roaming','temp','wv'): (home/sub).mkdir()
    engines=bin_dir/'engine' if (bin_dir/'engine').is_dir() else ROOT/'engine'
    env=dict(os.environ,SHIZHEN_TEST_HOME=str(home),SHIZHEN_ENGINE_DIR=str(engines),
             USERPROFILE=str(home/'user'),LOCALAPPDATA=str(home/'local'),APPDATA=str(home/'roaming'),
             WEBVIEW2_USER_DATA_FOLDER=str(home/'wv'),TEMP=str(home/'temp'),TMP=str(home/'temp'))
    path=home/'state.json'
    manual=str(uuid.uuid4())
    path.write_text(json.dumps(dict(Settings=dict(Directory=str(out),Concurrency=1,DirectThreads=1,
        NotifyOnComplete=False,PostAction='none',ClipboardWatch=False,CloseToTray=False),
        Jobs=[dict(Id=manual,Title='Manual',Source=dict(Url=base+'other.zip'),Directory=str(out),
                   Phase='Paused',Quality=dict(Selector='direct',Kind='File'))])),encoding='utf8')
    def disk():return json.loads(path.read_text(encoding='utf8'))['Jobs']
    proc=sp.Popen([cli,'mcp'],env=env,cwd=home,stdin=sp.PIPE,stdout=sp.PIPE,text=True,encoding='utf8')
    desktop_proc=None
    def send(i,name,**args):
        proc.stdin.write(json.dumps(dict(jsonrpc='2.0',id=i,method='tools/call',
            params=dict(name='shizhen_'+name,arguments=args)))+'\n')
        proc.stdin.flush()
    def read(i,err=False):
        res=json.loads(proc.stdout.readline())
        assert res['id']==i and res['result']['isError']==err,res
        return res['result']['structuredContent']
    def rpc(name,err=False,**args):
        send(2,name,**args)
        return read(2,err)
    def start():
        nonlocal desktop_proc
        desktop_proc=sp.Popen([desktop],env=env,cwd=home)
        def ready():
            assert desktop_proc.poll() is None, 'desktop exited'
            send(2,'queue_status')
            return not json.loads(proc.stdout.readline())['result']['isError']
        until(ready)
    def stop():
        if desktop_proc and desktop_proc.poll() is None:
            desktop_proc.terminate()
            desktop_proc.wait(10)
    def get(j):return rpc('queue_status',jobId=j)['jobs'][0]
    def wait(j,phase):return until(lambda: get(j)['phase']==phase)
    def ctrl(j,action,err=False):return rpc('control_job',err=err,jobId=j,action=action)
    def submit(name,**kw):
        r=rpc('download_media',target=base+name,waitForCompletion=False,**kw)
        assert r['mode']=='desktop'
        return r['jobId']
    try:
        start()
        ctrl(manual,'cancel',True)
        fast=submit('slow.mp4',syncHistory=False)
        ctrl(fast,'pause')
        wait(fast,'Paused')
        ctrl(fast,'cancel')
        assert fast not in path.read_text(encoding='utf8')
        a=submit('slow.mp4')
        until(lambda:get(a)['bytes']>0)
        assert any(j['Id']==a and j['Mcp'] for j in disk())
        rpc('download_media',target=base+'slow.mp4',waitForCompletion=False,err=True)
        b=submit('archive.zip')
        assert get(b)['phase']=='Queued'
        ctrl(b,'cancel')
        rpc('queue_status',jobId=b,err=True)
        ctrl(a,'pause')
        wait(a,'Paused')
        until(lambda:any(j['Id']==a and j['Phase']=='Paused' for j in disk()))
        print('PASS desktop queue, progress, concurrency, duplicate rejection, pause, cancel and manual task protection',flush=True)
        stop()
        start()
        wait(a,'Paused')
        ctrl(a,'resume')
        wait(a,'Downloading')
        def external(i):
            r=sp.run([cli,'download',base+'archive.zip','--json','-o',out/str(i)],cwd=home,env=env,capture_output=True,timeout=45)
            assert r.returncode==0,r.stderr[:200]
        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            list(pool.map(external,range(4)))
        wait(a,'Completed')
        done=get(a)
        assert Path(done['filePath']).is_file() and done['bytes']==Path(done['filePath']).stat().st_size
        ctrl(a,'cancel',True)
        assert Path(done['filePath']).is_file()
        print('PASS restart, resume, durable completion, racing CLI appends',flush=True)
        send(10,'download_media',target=base+'slow.mp4',directory=str(out/'private'),syncHistory=False)
        until(lambda:len(rpc('queue_status')['jobs'])==1)
        transient=rpc('queue_status')['jobs'][0]['jobId']
        assert transient not in path.read_text(encoding='utf8')
        ctrl(transient,'cancel')
        read(10,True)
        saved=rpc('download_media',target=base+'master.m3u8',quality='720p',syncHistory=False)
        assert saved['mode']=='desktop' and Path(saved['filePath']).is_file() and saved['pixels']==720
        assert saved['jobId'] not in path.read_text(encoding='utf8')
        assert len(disk())==6 and len({j['Id'] for j in disk()})==6, len(disk())
        print('PASS parallel control while waiting, transient privacy and real HLS',flush=True)
        stop()
        saved=rpc('download_media',target=base+'archive.zip')
        assert saved['mode']=='standalone' and len(disk())==7
        start()
        assert get(saved['jobId'])['phase']=='Completed'
        assert any(j['Id']==manual and j['Phase']=='Paused' for j in disk())
        print('PASS offline MCP fallback and history after reopening',flush=True)
    finally:
        stop()
        if proc.poll() is None:
            proc.terminate()
            proc.wait(10)
        server.shutdown()

if __name__=='__main__':
    with tempfile.TemporaryDirectory(prefix='shizhen-queue-',ignore_cleanup_errors=True) as home:
        main(Path(home),Path(sys.argv[1]).resolve())
