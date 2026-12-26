"""A local-only tracker and seed for integration tests. Serves only generated test patterns."""
from __future__ import annotations
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import re
import socketserver
from struct import pack, unpack
import threading
import time
from urllib.parse import quote, unquote_to_bytes, urlsplit
from fixtures import DATA, generate


def bencode(item):
    if isinstance(item, int):
        return b'i%d' % item + b'e'
    if isinstance(item, str):
        return bencode(item.encode('utf-8'))
    if isinstance(item, bytes):
        return b'%d:' % len(item) + item
    if isinstance(item, list):
        return b'l' + b''.join(map(bencode, item)) + b'e'
    return b'd' + b''.join(bencode(k)+bencode(item[k]) for k in sorted(item)) + b'e'


class Bundle:
    def __init__(self, title, files, single=False, v2=False, hybrid=False):
        self.title = title
        self.content = b''.join(data for path,data in files)
        self.chunk = 16*1024 if v2 else 64*1024
        self.layer = b''
        self.layer_requests = 0
        self.metadata_blocks = set()
        pieces = b''.join(hashlib.sha1(self.content[i:i+self.chunk]).digest() for i in range(0,len(self.content),self.chunk))
        self.count = len(pieces)//20
        info = {'piece length':self.chunk, 'name':title, 'pieces':pieces}
        if single:
            info['length'] = len(self.content)
        else:
            info['files'] = [{'length':len(data),'path':path.split('/')} for path,data in files]
        if v2 or hybrid:
            assert single and 0 < len(self.content) <= 32768
            if len(self.content) > 16384:
                self.layer = b''.join(hashlib.sha256(self.content[i:i+16384]).digest() for i in (0,16384))
            self.root = hashlib.sha256(self.layer or self.content).digest()
            leaf = {'length':len(self.content),'pieces root':self.root}
            info = {'meta version':2, 'file tree':{title:{'':leaf}}, 'name':title, 'piece length':self.chunk}
            if hybrid:
                # Exercise multi-block metadata transfer without a large payload.
                info.update({'length':len(self.content),'pieces':pieces,'source':'test-'*4500})
        self.info = bencode(info)
        digest = hashlib.sha256(self.info).digest() if v2 else hashlib.sha1(self.info).digest()
        self.hash = digest[:20]
        self.xt = ('btmh:1220' if v2 else 'btih:') + digest.hex()
        if hybrid:
            self.xt += '&xt=urn:btmh:1220'+hashlib.sha256(self.info).hexdigest()
        self.requests = []

    def magnet(self, port, protocol='http'):
        tr = quote(f'{protocol}://127.0.0.1:{port}/announce',safe='')
        return f'magnet:?xt=urn:{self.xt}&dn={quote(self.title)}&tr={tr}'


class Tracker(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.client_address[0] != '127.0.0.1' or urlsplit(self.path).path != '/announce':
            self.send_error(404)
            return
        query = dict(entry.split('=',1) for entry in urlsplit(self.path).query.split('&') if '=' in entry)
        key = unquote_to_bytes(query.get('info_hash','').replace('+',' '))
        peers = b''
        if key in self.server.bundles:
            peers = bytes([127,0,0,1])+pack('!H',self.server.peer_port)
        self.server.announce_count += 1
        payload = bencode({'interval':60,'complete':int(bool(peers)),'incomplete':0,'peers':peers})
        self.send_response(200)
        self.send_header('Content-Type','text/plain')
        self.send_header('Content-Length',str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


class UdpTracker(socketserver.BaseRequestHandler):
    def handle(self):
        data, sock = self.request
        if len(data)<16 or self.client_address[0]!='127.0.0.1':
            return
        connection, action, tx = unpack('!QII',data[:16])
        if action==0 and connection==0x41727101980:
            reply = pack('!IIQ',0,tx,12345678)
        elif action==1 and connection==12345678 and len(data)>=98:
            peers = b''
            if data[16:36] in self.server.bundles:
                peers = bytes([127,0,0,1])+pack('!H',self.server.peer_port)
            self.server.announce_count += 1
            reply = pack('!IIIII',1,tx,60,0,int(bool(peers)))+peers
        elif action==2 and connection==12345678:
            reply = pack('!II',2,tx)+pack('!III',1,0,0)*((len(data)-16)//20)
        else:
            return
        sock.sendto(reply,self.client_address)


class Peer(socketserver.StreamRequestHandler):
    def handle(self):
        if self.client_address[0] != '127.0.0.1':
            return
        self.request.settimeout(16)
        def send(payload):
            self.wfile.write(pack('!I',len(payload))+payload)
        try:
            data = self.rfile.read(68)
            if len(data)!=68 or data[:20]!=b'\x13BitTorrent protocol':
                return
            asset = self.server.bundles.get(data[28:48])
            if not asset:
                return
            self.wfile.write(data[:20]+b'\x00\x00\x00\x00\x00\x10\x00\x00'+asset.hash+b'-SZ0100-LOCALTEST001')
            groups, bits = divmod(asset.count,8)
            flags = bytes([255])*groups + (bytes([256-(1<<(8-bits))]) if bits else b'')
            send(b'\x05'+flags)
            send(b'\x14\x00'+bencode({'m':{'ut_metadata':1},'metadata_size':len(asset.info),'v':'Shizhen local fixture'}))
            send(b'\x01')
            reply_id = 1
            while True:
                header = self.rfile.read(4)
                if len(header)!=4:
                    return
                size, = unpack('!I',header)
                if size > 65536:
                    return
                if size == 0:
                    continue
                message = self.rfile.read(size)
                if len(message)!=size:
                    return
                if message.startswith(b'\x14\x00'):
                    found = re.search(rb'11:ut_metadatai(\d+)e',message)
                    if found:
                        reply_id = int(found[1])
                elif message.startswith(b'\x14\x01'):
                    found = re.search(rb'5:piecei(\d+)e',message)
                    if found and b'8:msg_typei0e' in message and reply_id:
                        index = int(found[1])
                        raw = asset.info[index*16384:(index+1)*16384]
                        if raw:
                            asset.metadata_blocks.add(index)
                            send(bytes([20,reply_id])+bencode({'msg_type':1,'piece':index,'total_size':len(asset.info)})+raw)
                elif message[0]==21 and size==49 and asset.layer:
                    layer, index, length, proofs = unpack('!IIII',message[33:49])
                    if message[1:33]==asset.root and (layer,index,length)==(0,0,2):
                        asset.layer_requests += 1
                        send(b'\x16'+message[1:]+asset.layer)
                    else:
                        send(b'\x17'+message[1:])
                elif message[0]==6 and size==13:
                    index,begin,length = unpack('!III',message[1:])
                    offset = index * asset.chunk + begin
                    if begin+length>asset.chunk or not 0<length<=16384 or offset+length>len(asset.content):
                        return
                    asset.requests.append((index,begin))
                    if self.server.delay:
                        time.sleep(self.server.delay)
                    send(b'\x07'+message[1:9]+asset.content[offset:offset+length])
        except (ConnectionError,TimeoutError):
            pass


class LocalSwarm:
    def __init__(self,delay=.010,extended=False):
        generate()
        video = (DATA/'slow.mp4').read_bytes()
        small = (DATA/'small.mp4').read_bytes()
        self.assets = [
            Bundle('拾帧测试合集',[('说明.txt','仅限本地测试。\n'.encode()),('高清/色卡 720p.mp4',video),
                                ('标清/色卡 360p.mp4',small),('附录/未选内容.bin',bytes(256*1024))]),
            Bundle('单个测试片.mp4',[('单个测试片.mp4',small)],single=True),
            Bundle('笔记.txt',[('笔记.txt',b'Local test only\n'*8192)],single=True)]
        if extended:
            self.assets.append(Bundle('新版.txt',[('新版.txt',b'BTv2 test\n'*512)],single=True,v2=True))
            self.assets.append(Bundle('混合.txt',[('混合.txt',b'Hybrid test\n'*800)],single=True,hybrid=True))
            self.assets.append(Bundle('分片.bin',[('分片.bin',bytes(range(240))*120)],single=True,v2=True))
        lookup = {asset.hash:asset for asset in self.assets}
        self.peer = socketserver.ThreadingTCPServer(('127.0.0.1',0),Peer)
        self.peer.daemon_threads = True
        self.peer.bundles = lookup
        self.peer.delay = delay
        self.tracker = ThreadingHTTPServer(('127.0.0.1',0),Tracker)
        self.udp = socketserver.ThreadingUDPServer(('127.0.0.1',0),UdpTracker)
        for tracker in [self.tracker,self.udp]:
            tracker.bundles = lookup
            tracker.peer_port = self.peer.server_address[1]
            tracker.announce_count = 0
        self.links = [a.magnet(self.tracker.server_port) for a in self.assets]
        self.links[2] = self.assets[2].magnet(self.udp.server_address[1],'udp')

    def __enter__(self):
        for s in [self.tracker,self.udp,self.peer]:
            threading.Thread(target=s.serve_forever,daemon=True).start()
        return self

    def __exit__(self,*args):
        for s in [self.tracker,self.udp,self.peer]:
            s.shutdown()
            s.server_close()
