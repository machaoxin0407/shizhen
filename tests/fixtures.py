"""Offline, generated test footage and a local HTTP server with Range support."""
from __future__ import annotations
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import argparse
import os
import re
import subprocess
import threading
import time

ROOT = Path(__file__).resolve().parent.parent
DATA = ROOT / '.build' / 'fixtures'
DATA.mkdir(parents=True, exist_ok=True)
FF = ROOT / 'engine' / 'ffmpeg.exe'


def ff(*opts):
    subprocess.run([str(FF), '-hide_banner', '-loglevel', 'error', '-nostdin', '-y', *opts], cwd=DATA, check=True)


def make_player():
    if (DATA / 'player-ready-3').exists():
        return
    ff('-i', 'slow.mp4', '-c', 'copy', '-f', 'hls', '-hls_segment_type', 'fmp4',
       '-hls_fmp4_init_filename', 'init.mp4', '-hls_time', '2', '-hls_list_size', '0', 'fmp4.m3u8')
    (DATA / 'page-master.m3u8').write_text((DATA / 'master.m3u8').read_text().replace('high.m3u8','fmp4.m3u8'), encoding='utf-8')
    # Use the same footage in a single file with a ranged initialization segment and three media segments.
    init = (DATA / 'init.mp4').read_bytes()
    playlist = ['#EXTM3U', '#EXT-X-VERSION:7', '#EXT-X-TARGETDURATION:2',
                f'#EXT-X-MAP:URI="slices.mp4",BYTERANGE="{len(init)}@0"']
    with (DATA / 'slices.mp4').open('wb') as movie:
        movie.write(init)
        for i in range(3):
            block = (DATA / f'fmp4{i}.m4s').read_bytes()
            suffix = '@' + str(movie.tell()) if i == 0 else ''
            playlist.extend(['#EXTINF:2.0,', f'#EXT-X-BYTERANGE:{len(block)}{suffix}', 'slices.mp4'])
            movie.write(block)
    (DATA / 'range.m3u8').write_text('\n'.join(playlist+['#EXT-X-ENDLIST','']), encoding='utf-8')
    (DATA / 'range-master.m3u8').write_text((DATA / 'master.m3u8').read_text().replace('high.m3u8','range.m3u8'),encoding='utf-8')
    (DATA / 'ad.m3u8').write_text((DATA / 'low.m3u8').read_text(), encoding='utf-8')
    (DATA / 'preview.mp4').write_bytes((DATA / 'small.mp4').read_bytes())
    # This is a real local MediaSource player, with a second misleading stream loaded before the main feature.
    (DATA / 'player.html').write_text('''<!doctype html><meta charset="utf-8">
<title>动态网页播放器 · 6 秒测试片</title>
<style>body{margin:3em auto;width:90%;background:#f6f9ff;color:#182542;font:16px "Microsoft YaHei UI"}
video{width:100%;background:#263148;border-radius:12px}p{font-size:14px}</style>
<h2>动态网页播放器</h2><video controls muted autoplay></video><p id="message">正在加载片段</p>
<script>
async function run(){
 const player=document.querySelector('video'), status=document.querySelector('p');
 const base=location.search.includes('cross')?new URL('http://localhost:'+location.port+'/'):new URL('/',location.href);
 const read=async path=>(await fetch(new URL(path,base))).arrayBuffer();
 const playlist=async path=>(await fetch(new URL(path,base))).text();
 await read('preview'+'.mp4'); await playlist('ad'+'.m3u8');
 const ranges=location.search.includes('slices');
 const master=await playlist([ranges?'range':'page','master'].join('-')+'.m3u8');
 const media=await playlist(master.split('\\n').map(x=>x.trim()).find(x=>x.startsWith(ranges?'range':'fmp')));
 const pieces=media.split('\\n').map(x=>x.trim()).filter(s=>s.length&&!s.startsWith('#'));
 const lengths=[...media.matchAll(/BYTERANGE(?:="|:)([0-9]+)/g)].map(m=>Number(m[1]));
 let offset=0;
 const mse=new MediaSource(); player.src=URL.createObjectURL(mse);
 await new Promise(done=>mse.addEventListener('sourceopen',done,{once:true}));
 const buffer=mse.addSourceBuffer('video/mp4; codecs="avc1.42c01f, mp4a.40.2"');
 for(const path of [media.split('URI="')[1].split('"')[0], ...pieces]){
   const length=lengths.shift();
   const data=ranges?await (await fetch(new URL(path,base),{headers:{Range:'bytes='+offset+'-'+(offset+length-1)}})).arrayBuffer():await read(path);
   if(ranges) offset+=length;
   await new Promise((done,reject)=>{buffer.addEventListener('updateend',done,{once:true});
    buffer.addEventListener('error',reject,{once:true});buffer.appendBuffer(data);});
 }
 mse.endOfStream();status.textContent='视频已就绪';
 document.title='动态网页播放器 · 片段就绪';
}
run().catch(err=>{document.title='播放器失败 '+String(err);});
</script>''', encoding='utf-8')
    ff('-i', 'slow.mp4', '-map', '0:v:0', '-c', 'copy', '-f', 'hls', '-hls_time', '2', '-hls_list_size', '0', 'picture.m3u8')
    ff('-i', 'slow.mp4', '-map', '0:a:0', '-c', 'copy', '-f', 'hls', '-hls_time', '2', '-hls_list_size', '0', 'sound.m3u8')
    (DATA / 'separate.m3u8').write_text(
        '#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID="snd",NAME="原声",DEFAULT=YES,URI="sound.m3u8"\n'
        '#EXT-X-STREAM-INF:BANDWIDTH=5600000,RESOLUTION=1280x720,AUDIO="snd",CODECS="avc1.42c01f,mp4a.40.2"\npicture.m3u8\n',encoding='utf8')
    (DATA / 'player-ready-3').touch()


def generate():
    if (DATA / 'ready-3').exists():
        make_player()
        make_extra()
        return
    # Abstract FFmpeg diagnostic patterns with a silent track for verifying stream selection.
    ff('-f', 'lavfi', '-i', 'testsrc2=s=1280x720:r=24:d=6',
       '-f', 'lavfi', '-i', 'anullsrc=r=44100:cl=stereo:d=6',
       '-c:v', 'libx264', '-preset', 'ultrafast', '-g', '48', '-crf', '24', '-c:a', 'aac',
       '-movflags', 'faststart', 'slow.mp4')
    ff('-i', 'slow.mp4', '-vf', 'scale=640:360', '-preset', 'ultrafast', '-g', '48', '-crf', '24',
       '-c:a', 'copy', '-movflags', 'faststart', 'small.mp4')
    for source, name in [('slow.mp4', 'high'), ('small.mp4', 'low')]:
        ff('-i', source, '-c', 'copy', '-f', 'hls', '-hls_time', '2', '-hls_list_size', '0', name + '.m3u8')
    (DATA / 'master.m3u8').write_text(
        '#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-STREAM-INF:BANDWIDTH=6000000,RESOLUTION=1280x720,CODECS="avc1.42c01f,mp4a.40.2"\nhigh.m3u8\n'
        '#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=640x360,CODECS="avc1.42c01e,mp4a.40.2"\nlow.m3u8\n',encoding='utf-8')
    ff('-i', 'slow.mp4', '-map', '0:v:0', '-map', '0:a:0', '-c', 'copy',
       '-seg_duration', '2', '-f', 'dash', 'dash.mpd')
    ff('-i', 'slow.mp4', '-frames:v', '1', '-vf', 'scale=320:-1', 'preview.jpg')
    for slug, title, media, mime in [
            ('demo', '窗边的光影 · 画质选择演示', 'master.m3u8', 'application/x-mpegURL'),
            ('movie', '海岸线旅行日记 01  |  从日出到黄昏', 'slow.mp4', 'video/mp4'),
            ('video', '测试视频 · 多轨合并', 'dash.mpd', 'application/dash+xml')]:
        (DATA / f'{slug}.html').write_text(
            f'<!DOCTYPE html><meta charset="utf-8"><title>{title}</title><video poster="preview.jpg" controls>'
            f'<source src="{media}" type="{mime}"></video>', encoding='utf-8')
    (DATA / 'collection.html').write_text(
        '<!DOCTYPE html><meta charset="utf-8"><title>示例视频合集</title>'
        '<video src="small.mp4" controls></video><video src="slow.mp4" controls></video>', encoding='utf-8')
    (DATA / 'not-video.mp4').write_bytes(b'no media here' * 4096)
    (DATA / 'many.html').write_text(
        '<!DOCTYPE html><meta charset="utf-8"><title>分页示例</title>' +
        ''.join(f'<video controls src="small.mp4?n={n}"></video>' for n in range(45)), encoding='utf-8')
    (DATA / 'ready-3').touch()
    make_player()
    make_extra()


def make_extra():
    if not (DATA / 'archive.zip').exists():
        # Deterministic 1.2 MB payload for multi-threaded Range + resume verification.
        chunk = bytes((i * 31 + 17) & 0xFF for i in range(4096))
        (DATA / 'archive.zip').write_bytes(b'PK\x03\x04' + chunk * 300)
    if not (DATA / 'aes-ready-1').exists():
        key = bytes(range(0x10, 0x20))
        (DATA / 'aes.key').write_bytes(key)
        (DATA / 'aes.keyinfo').write_text('aes.key\naes.key\n0102030405060708090a0b0c0d0e0f10\n', encoding='utf-8')
        ff('-i', 'slow.mp4', '-c', 'copy', '-f', 'hls', '-hls_time', '2', '-hls_list_size', '0',
           '-hls_key_info_file', 'aes.keyinfo', '-hls_segment_filename', 'aes%d.ts', 'aes.m3u8')
        # Also create an implicit-IV (sequence number) variant using the same key.
        (DATA / 'aes-seq.keyinfo').write_text('aes.key\naes.key\n', encoding='utf-8')
        ff('-i', 'slow.mp4', '-c', 'copy', '-f', 'hls', '-hls_time', '2', '-hls_list_size', '0',
           '-hls_key_info_file', 'aes-seq.keyinfo', '-hls_segment_filename', 'aess%d.ts', 'aes-seq.m3u8')
        (DATA / 'protected-player.html').write_text('''<!doctype html><meta charset="utf-8">
<title>会话加密播放器</title>
<script>
async function run(){
 const resp = await fetch('/protected/aes.m3u8', {credentials:'include'});
 if(!resp.ok) throw new Error('HTTP '+resp.status);
 await resp.text();
 document.title = '会话加密播放器 · 片段就绪';
}
run().catch(err=>{document.title='播放器失败 '+String(err);});
</script>''', encoding='utf-8')
        (DATA / 'aes-ready-1').touch()


class Handler(SimpleHTTPRequestHandler):
    extensions_map = {**SimpleHTTPRequestHandler.extensions_map, '.m3u8': 'application/vnd.apple.mpegurl',
                      '.mpd': 'application/dash+xml', '.m4s': 'video/iso.segment', '.mp4': 'video/mp4',
                      '.zip': 'application/zip'}

    def log_message(self, *args):
        pass

    def send_head(self):
        attachment_name = None
        set_cookie = None
        req_path = self.path
        clean_path = req_path.split('?', 1)[0]
        if clean_path == '/download-attachment':
            req_path = '/archive.zip'
            attachment_name = "attachment; filename*=UTF-8''%E6%B5%8B%E8%AF%95%E5%8C%85.zip"
        elif clean_path == '/protected-player.html':
            set_cookie = 'sz_token=secret123; Path=/; HttpOnly'
        elif clean_path.startswith('/protected/'):
            if 'sz_token=secret123' not in (self.headers.get('Cookie') or ''):
                self.send_error(403)
                return
            req_path = '/' + clean_path[len('/protected/'):]
        path = Path(self.translate_path(req_path))
        if not path.is_file() or path.parent.resolve() != DATA.resolve():
            self.send_error(404)
            return
        size = path.stat().st_size
        start, end = 0, size - 1
        req = self.headers.get('Range', '')
        m = re.match(r'bytes=(\d+)-(\d*)$', req)
        if m:
            start = int(m.group(1))
            end = min(end, int(m.group(2) or end))
            if start > end:
                self.send_error(416)
                return
            self.send_response(206)
            self.send_header('Content-Range', f'bytes {start}-{end}/{size}')
            if start > 0 and path.name == 'slow.mp4':
                self.server.resumed = True
        else:
            self.send_response(200)
        self.length = end - start + 1
        self.send_header('Content-Type', self.guess_type(str(path)))
        self.send_header('Accept-Ranges', 'bytes')
        self.send_header('ETag', f'"fixture-{path.name}-{size}"')
        self.send_header('Content-Length', str(self.length))
        if set_cookie:
            self.send_header('Set-Cookie', set_cookie)
        if attachment_name:
            self.send_header('Content-Disposition', attachment_name)
        if self.headers.get('Origin') == 'http://127.0.0.1:' + str(self.server.server_port):
            self.send_header('Access-Control-Allow-Origin', self.headers['Origin'])
            self.send_header('Access-Control-Expose-Headers', 'Content-Range')
        if path.suffix in ('.ts', '.m4s', '.m3u8'):
            self.send_header('Cache-Control', 'no-store')
        self.end_headers()
        f = path.open('rb')
        f.seek(start)
        return f

    def copyfile(self, source, outputfile):
        try:
            remaining = self.length
            while remaining > 0:
                chunk = source.read(min(remaining, 32768))
                if not chunk:
                    break
                outputfile.write(chunk)
                remaining -= len(chunk)
                if Path(source.name).name == 'low1.ts' and self.headers.get('Origin'):
                    time.sleep(.06)
                if source.name.endswith('slow.mp4'):
                    barrier = getattr(self.server, 'pause_marker', None)
                    if barrier and self.length - remaining >= 524288 and not self.server.resumed and not barrier.exists():
                        # The release test closes the client while this response is definitely incomplete.
                        barrier.touch()
                        deadline = time.monotonic() + 14
                        while not barrier.with_suffix('.resume').exists() and time.monotonic() < deadline:
                            time.sleep(0.08)
                    time.sleep(0.028)
        except (ConnectionResetError, ConnectionAbortedError, BrokenPipeError):
            pass


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--serve', action='store_true')
    parser.add_argument('--port', type=int, default=0)
    args = parser.parse_args()
    generate()
    if not args.serve:
        return
    os.chdir(DATA)
    server = ThreadingHTTPServer(('127.0.0.1', args.port), Handler)
    server.resumed = False
    url = 'http://127.0.0.1:' + str(server.server_port)
    print(url, flush=True)
    server.serve_forever()


if __name__ == '__main__':
    main()
