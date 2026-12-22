"""Answers every POST with chain id 97: HTTPS on 127.0.0.1:18998, plain HTTP on 127.0.0.1:18997. HTTPS redirects a POST to
/redirect to the plain server, which prints each request it gets. Usage: rpc_server.py cert.pem key.pem"""
import http.server, ssl, sys, threading


class Handler(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        request = self.rfile.read(int(self.headers['content-length']))
        if self.path == '/redirect':
            self.send_response(307)
            self.send_header('location', 'http://127.0.0.1:18997/')
            self.send_header('content-length', '0')
            self.end_headers()
            return
        if self.server.server_port == 18997:
            print('plain http server received', request.decode(), flush=True)
        body = b'{"jsonrpc":"2.0","id":0,"result":"0x61"}'
        self.send_response(200)
        self.send_header('content-type', 'application/json')
        self.send_header('content-length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


plain = http.server.HTTPServer(('127.0.0.1', 18997), Handler)
threading.Thread(target=plain.serve_forever, daemon=True).start()
server = http.server.HTTPServer(('127.0.0.1', 18998), Handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(sys.argv[1], sys.argv[2])
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()
