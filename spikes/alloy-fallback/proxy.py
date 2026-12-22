"""CONNECT proxy on 127.0.0.1:18999 that prints the groups each ClientHello offers and the version and group selected."""
import socket,sys,threading,struct
def exts(b,i,end):
    while i<end:
        t,l=struct.unpack('>HH',b[i:i+4]); yield t,b[i+4:i+4+l]; i+=4+l
def hello(b):
    if len(b)<6 or b[0]!=22: return None
    n=struct.unpack('>H',b[3:5])[0]
    if len(b)<5+n: return None
    h=b[5:]; t=h[0]; i=4+2+32; i+=1+h[i]
    if t==1:
        i+=2+struct.unpack('>H',h[i:i+2])[0]; i+=1+h[i]
    else: i+=3
    e=i+2+struct.unpack('>H',h[i:i+2])[0]
    return t,dict(exts(h,i+2,e)),h[6:38]
N={0x11ec:'X25519MLKEM768',0x1d:'X25519',0x17:'secp256r1',0x18:'secp384r1'}
nm=lambda x:N.get(x,hex(x))
def pump(s,d):
    buf=b'';done=False
    while True:
        try: x=s.recv(65536)
        except OSError: break
        if not x: break
        if not done:
            buf+=x; r=hello(buf)
            if r:
                done=True;t,e,_=r
                if t==1:
                    g=e.get(10,b'');print('offered',[nm(v) for v in struct.unpack('>%dH'%((len(g)-2)//2),g[2:])],flush=True)
                elif t==2:
                    k=e.get(51);print('negotiated','TLS1.3 '+nm(struct.unpack('>H',k[:2])[0]) if k else 'TLS1.2',flush=True)
        try: d.sendall(x)
        except OSError: break
    for q in (s,d):
        try:q.shutdown(2)
        except OSError:pass
def h(c):
    r=b''
    while b'\r\n\r\n' not in r: 
        x=c.recv(4096)
        if not x: return
        r+=x
    host,port=r.split()[1].decode().rsplit(':',1)
    u=socket.create_connection((host,int(port)),10); c.sendall(b'HTTP/1.1 200 OK\r\n\r\n')
    threading.Thread(target=pump,args=(u,c),daemon=True).start(); pump(c,u)
l=socket.socket();l.setsockopt(1,2,1);l.bind(('127.0.0.1',18999));l.listen()
while True: threading.Thread(target=h,args=(l.accept()[0],),daemon=True).start()
