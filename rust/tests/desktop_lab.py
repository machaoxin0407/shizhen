"""Launch the packaged desktop in a throwaway profile with loopback-only data.

Run python rust/tests/desktop_lab.py with no running desktop instance. The first
line gives the sandbox and fixture URL. In the sandbox, create 'block' to stall
the BT peer, 'resume' to unblock stall.zip, 'rotate' to renew the HLS session,
or 'stop' to finish. Do not point this lab at a real download directory.
"""
from pathlib import Path
import os, sys, subprocess, json, tempfile, threading, uuid, time, hashlib
from http.server import ThreadingHTTPServer
from urllib.parse import urlsplit
ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tests'))
import fixtures, bt_fixture
APP = ROOT / 'dist/拾帧-rust-v2.3.0/拾帧.exe'

def require_idle_desktop():
    # The single-instance plugin forwards URLs to an existing profile.
    result = subprocess.run([
        'powershell.exe', '-NoProfile', '-NonInteractive', '-Command',
        'if (Get-Process -Name "拾帧" -ErrorAction SilentlyContinue) { exit 1 }; exit 0',
    ])
    if result.returncode:
        raise SystemExit("Close the running desktop before launching an isolated test.")

require_idle_desktop()
home = Path(tempfile.mkdtemp(prefix='desktop-', dir=ROOT/'.build'))
out = home/'downloads'
out.mkdir()
(out/'alternate').mkdir()
for folder in ('local','roaming','webview','temp','user'):
    (home/folder).mkdir()
(home/'user/Desktop').mkdir()
live = Path(os.environ['LOCALAPPDATA'])/'Shizhen/state.json'
def fingerprint():
    return hashlib.sha256(live.read_bytes()).digest() if live.exists() else None
before = fingerprint()
fixtures.generate()
os.chdir(fixtures.DATA)
log = home/'events.log'
def record(s):
    with log.open("a",encoding="utf8") as f: print(s,file=f)
class Handler(fixtures.Handler):
    def do_GET(self):
        path = urlsplit(self.path).path
        record('GET '+path)
        if path in ('/busy429.zip', '/busy503.zip'):
            if self.headers.get('Range'):
                status = 429 if '429' in path else 503
                record(f'Range refused: {status}')
                self.send_error(status)
            else:
                record('single-stream ' + path)
                self.do_HEAD()
                self.wfile.write(bytes(4*1024*1024))
            return
        if path == '/stall.zip':
            self.send_response(200)
            self.send_header('Content-Type','application/zip')
            self.send_header('Content-Length',str(4*1024*1024))
            self.end_headers()
            try:
                for i in range(64):
                    if i == 16:
                        record('direct stopped')
                        for _ in range(300):
                            if (home/'resume').exists(): break
                            time.sleep(.25)
                    self.wfile.write(bytes(65536))
                    time.sleep(.11)
            except OSError: pass
            return
        if path in ['/choices.m3u8','/session.html','/signed.m3u8']:
            kind='application/vnd.apple.mpegurl'
            if path=='/choices.m3u8':
                lines=['#EXTM3U','#EXT-X-VERSION:3']
                for i,(res,codec) in enumerate([('3840x2160','av01.0.12M.08'),('3840x2160','vp09.00.51.08'),('1920x1080','avc1.640028'),('1920x1080','vp09.00.41.08')]):
                    lines += [f'#EXT-X-STREAM-INF:BANDWIDTH={8000000-i*1000000},RESOLUTION={res},CODECS="{codec},mp4a.40.2"',f'high.m3u8?v={i}']
                data='\n'.join(lines)+'\n'
            elif path=='/session.html':
                kind='text/html; charset=utf-8'
                data='<title>Local session test</title><script>fetch("/signed.m3u8?v="+Date.now()).then(r=>r.text())</script>'
            else:
                gen = 2 if (home/'rotate').exists() else 1
                record(f'manifest generation {gen}')
                data=(fixtures.DATA/'high.m3u8').read_text()
                for i in range(3): data=data.replace(f'high{i}.ts',f'high{i}.ts?token=test{gen}&exp={gen}')
            payload=data.encode()
            self.send_response(200)
            self.send_header('Content-Type',kind)
            self.send_header('Content-Length',str(len(payload)))
            self.send_header('Cache-Control','no-store')
            self.end_headers()
            self.wfile.write(payload)
            return
        if path == '/high2.ts' and 'exp=1' in self.path:
            for _ in range(100):
                if (home/'rotate').exists(): break
                time.sleep(.3)
            self.send_error(403)
            return
        return super().do_GET()
    def do_HEAD(self):
        if self.path in ('/stall.zip','/busy429.zip','/busy503.zip'):
            self.send_response(200)
            self.send_header('Content-Type','application/zip')
            self.send_header('Content-Length',str(4*1024*1024))
            if self.path != '/stall.zip':
                self.send_header('Accept-Ranges','bytes')
            self.end_headers()
        else: super().do_HEAD()
server=ThreadingHTTPServer(('127.0.0.1',0),Handler)
server.resumed=False
threading.Thread(target=server.serve_forever,daemon=True).start()
base=f'http://127.0.0.1:{server.server_port}'
def seed(swarm):
    settings=dict(Directory=str(out),Concurrency=2,DirectThreads=4,CloseToTray=False,NotifyOnComplete=False,ClipboardWatch=False,PostAction="none",CookieProfiles=[])
    for name in ['valid','absent','malformed']:
        path=home/(name+'.txt')
        if name=='valid': path.write_text('# Netscape HTTP Cookie File\n127.0.0.1\tFALSE\t/\tFALSE\t0\tfixture\tlocal\n')
        if name=='malformed': path.write_text('invalid')
        settings['CookieProfiles'].append(dict(Id=str(uuid.uuid4()),Name=name,Path=str(path),Enabled=True))
    jobs=[]
    def add(label,url,sel,kind,**kw):
        uid=uuid.uuid4()
        jobs.append(dict(Id=str(uid),Title=label,Directory=str(out),Phase="Paused",Source=dict(Url=url,FromPage=kind=='Audio'),Quality=dict(Selector=sel,Kind=kind,AudioFormat='mp3' if kind=='Audio' else ''),**kw))
        return uid
    add('低进度 503',base+'/busy503.zip','direct','File')
    jobs[-1]['Quality']['Codec']='支持多线程续传'
    add('停流检查',base+'/stall.zip','direct','File')
    add('签名轮换 MP3',base+'/session.html','web-audio-mp3','Audio')
    for n in range(2):
        uid=add('BT 选集 '+str(n+1),swarm.links[0],'magnet','Magnet',Percent=0 if not n else 10,Magnet=dict(Indices=[1+n]))
        folder=out/('.shizhen-'+uid.hex)
        folder.mkdir()
        (folder/'.shizhen-task').write_text(uid.hex)
        (folder/'clip.bt.torrent').write_bytes(swarm.assets[0].info)
    uid=add('高进度 429',base+'/busy429.zip','direct','File',Percent=50)
    folder=out/('.shizhen-'+uid.hex)
    folder.mkdir()
    (folder/'.shizhen-task').write_text(uid.hex)
    size=4*1024*1024
    (folder/'clip.direct.bin').write_bytes(b'Z'*(size//2) + bytes(size//2))
    chunks=[dict(start=0,end=size//2-1,written=size//2),dict(start=size//2,end=size-1,written=0)]
    (folder/'clip.direct.bin.state.json').write_text(json.dumps(dict(
        total_length=size,etag='',last_modified='',chunks=chunks)))
    add('同源 MP3',base+'/choices.m3u8','ba/b','Audio')
    jobs[-1]['Source']['FromPage']=False
    jobs[-1]['Quality'].update(Codec='MP3',Container='MP3')
    (home/'state.json').write_text(json.dumps(dict(Settings=settings,Jobs=jobs)),encoding='utf8')
env=dict(os.environ,SHIZHEN_TEST_HOME=str(home),SHIZHEN_ENGINE_DIR=str(APP.parent/'engine'),
    USERPROFILE=str(home/'user'),LOCALAPPDATA=str(home/'local'),APPDATA=str(home/'roaming'),
    WEBVIEW2_USER_DATA_FOLDER=str(home/'webview'),TEMP=str(home/'temp'),TMP=str(home/'temp'))
with bt_fixture.LocalSwarm(delay=.15,extended=True) as swarm:
    seed(swarm)
    (home/'base').write_text(base)
    print(home, base,flush=True)
    app=None
    try:
        while not (home/'stop').exists():
            if app is None or app.poll() is not None:
                launch=home/'launch'
                if app is None or launch.exists():
                    require_idle_desktop()
                    target=launch.read_text().strip() if launch.exists() else (sys.argv[1] if len(sys.argv)>1 else '/choices.m3u8')
                    launch.unlink(missing_ok=True)
                    app=subprocess.Popen([str(APP)]+([base+target] if target else []),env=env,cwd=home)
                    record(f'launched PID {app.pid}')
            if (home/'block').exists(): swarm.peer.delay=10
            else: swarm.peer.delay=.15
            time.sleep(.15)
    finally:
        if app and app.poll() is None: app.terminate(); app.wait(timeout=8)
        server.shutdown()
        print('Live state unchanged:',before==fingerprint(),flush=True)
