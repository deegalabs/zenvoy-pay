"""Calls two lightwalletd servers with curl and compares the answers. Usage: lightwalletd.py host:port host:port

With --node first, it only prints the node that each server names, 20 times.

Hand-written protobuf, so it needs only python3 and curl. Throwaway.
"""
import hashlib, subprocess, sys
P='https://%s/cash.z.wallet.sdk.rpc.CompactTxStreamer/%s'
def vi(n):
    o=b''
    while n>127: o+=bytes([n&127|128]); n>>=7
    return o+bytes([n])
def f(n,v): return vi(n<<3)+vi(v) if isinstance(v,int) else vi(n<<3|2)+vi(len(v))+v
def dec(b):
    i=0;o=[]
    def rv():
        nonlocal i
        s=r=0
        while 1:
            c=b[i];i+=1;r|=(c&127)<<s;s+=7
            if c<128:return r
    while i<len(b):
        k=rv();w=k&7
        if w==0:v=rv()
        elif w==2:l=rv();v=b[i:i+l];i+=l
        elif w==5:v=b[i:i+4];i+=4
        else:v=b[i:i+8];i+=8
        o.append((k>>3,v))
    return o
def call(h,m,msg):
    r=subprocess.run(['curl','-sS','--http2','-m','30','-H','content-type: application/grpc','-H','te: trailers','--data-binary','@-','-D','/dev/stderr',P%(h,m)],input=b'\0'+len(msg).to_bytes(4,'big')+msg,capture_output=True)
    st=[l for l in r.stderr.decode().splitlines() if 'grpc-' in l.lower() or 'curl' in l]
    b=r.stdout;out=[]
    while len(b)>=5:
        n=int.from_bytes(b[1:5],'big');out.append(b[5:5+n]);b=b[5+n:]
    return out,st
get=lambda m,n:[v for k,v in m if k==n]
TX=['a98cece52a57cf262781b856e03a9cd43f591efc255355cf60c8963281d0b26c','ac10a39ff7b65ff75cff7f847585f95dfbb989513bb69b759b259b8a426534dc']
HT=[4771659,4771664]

sha = lambda bs: hashlib.sha256(b''.join(bs)).hexdigest()[:16]
status = lambda st: ' '.join(l for l in st if l.lower().startswith(('grpc-status:', 'grpc-message:', 'curl')))
if sys.argv[1] == '--node':
    for h in sys.argv[2:]:
        for _ in range(20):
            info = dict(dec(call(h, 'GetLightdInfo', b'')[0][0]))
            print(h, 'height', info[7], 'node', info[13].decode(), info[14].decode())
    sys.exit()
hosts = sys.argv[1:3]
blocks = {}
POOLS = [[], [0], [1], [2], [3], [4], [5], [1, 2, 3, 4, 5]]
for h in hosts:
    print('==', h)
    info = dict(dec(call(h, 'GetLightdInfo', b'')[0][0]))
    print('GetLightdInfo', {k: v.decode() if isinstance(v, bytes) else v for k, v in info.items()})
    print('GetLatestBlock height', get(dec(call(h, 'GetLatestBlock', b'')[0][0]), 1))
    for pools in POOLS:
        msg = f(1, f(1, HT[0])) + f(2, f(1, HT[1])) + (f(3, bytes(pools)) if pools else b'')
        out, st = call(h, 'GetBlockRange', msg)
        blocks[h, str(pools)] = [dec(b) for b in out]
        print('GetBlockRange', *HT, 'poolTypes', pools, 'blocks', len(out), 'sha256', sha(out), status(st))
    for b in blocks[h, '[]']:
        print('  block', get(b, 2)[0], get(b, 3)[0][::-1].hex())
    for t, ht in zip(TX, HT):
        out, st = call(h, 'GetTransaction', f(3, bytes.fromhex(t)[::-1]))
        m = dec(out[0])
        raw = get(m, 1)[0]
        listed = any(get(dec(c), 2)[0][::-1].hex() == t for b in blocks[h, '[]'] if get(b, 2)[0] == ht for c in get(b, 7))
        print('GetTransaction', t, 'height', get(m, 2)[0], 'bytes', len(raw), 'sha256', sha([raw]), 'in its compact block', listed)
    for ht in (4771599, 4771659):
        print('GetTreeState', ht, 'sha256', sha(call(h, 'GetTreeState', f(1, ht))[0]))
    for p, name in enumerate(('sapling', 'orchard', 'ironwood')):
        out = call(h, 'GetSubtreeRoots', f(2, p) if p else b'')[0]
        print('GetSubtreeRoots', name, len(out), 'sha256', sha(out))
print('== compact blocks, field by field')
FEE = 3
for pools in POOLS:
    a, b = (blocks[h, str(pools)] for h in hosts)
    if not a and not b:
        print('poolTypes', pools, 'refused by both')
        continue
    block = set(); tx = set()
    for x, y in zip(a, b, strict=True):
        block |= {k for k, _ in x + y if k != 7 and get(x, k) != get(y, k)}
        for t, u in zip(get(x, 7), get(y, 7), strict=True):
            t, u = dec(t), dec(u)
            tx |= {k for k, _ in t + u if get(t, k) != get(u, k)}
    print('poolTypes', pools, 'block fields that differ', sorted(block), 'transaction fields that differ', sorted(tx), '(fee is field %d)' % FEE)
