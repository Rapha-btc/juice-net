"""Local HTTP tests: deny-by-default routing, limits, framing, CORS and isolation."""
from contextlib import contextmanager
import http.client
import http.server
import importlib.util
import json
from pathlib import Path
import socket
import threading
import time
import unittest

spec=importlib.util.spec_from_file_location('gateway',Path(__file__).resolve().parents[1]/'rpc-gateway.py')
gateway=importlib.util.module_from_spec(spec);spec.loader.exec_module(gateway)
ADDRESS='ST000000000000000000002AMW42H'
READ=f'/v2/contracts/call-read/{ADDRESS}/token/get-balance'
BODY=json.dumps({'sender':ADDRESS,'arguments':[]}).encode()

@contextmanager
def servers(limits=None,connections=16):
    calls=[]
    class Upstream(http.server.BaseHTTPRequestHandler):
        def dispatch(self):
            body=self.rfile.read(int(self.headers.get('Content-Length','0')))
            calls.append((self.command,self.path,body,dict(self.headers)))
            self.send_response(200);self.send_header('Content-Type','application/json')
            self.send_header('Set-Cookie','should-not-leak=1');self.end_headers();self.wfile.write(b'{"okay":true}')
        do_GET=dispatch;do_POST=dispatch
        def log_message(self,*_):pass
    upstream=http.server.ThreadingHTTPServer(('127.0.0.1',0),Upstream)
    public=gateway.Gateway(('127.0.0.1',0),upstream.server_address,limits,connections)
    threads=[threading.Thread(target=s.serve_forever,daemon=True) for s in [upstream,public]]
    for t in threads:t.start()
    try:yield public,upstream,calls
    finally:
        for s in [public,upstream]:s.shutdown();s.server_close()
        for t in threads:t.join()

def request(server,method,path,body=None,headers=None):
    conn=http.client.HTTPConnection(*server.server_address,timeout=3)
    try:
        conn.request(method,path,body,headers or {})
        response=conn.getresponse();return response.status,dict(response.getheaders()),response.read()
    finally:conn.close()

class PublicGateway(unittest.TestCase):
    def test_exact_wallet_routes_forward_and_preserve_binary_transaction(self):
        with servers() as (public,upstream,calls):
            paths=['/v2/info',f'/v2/accounts/{ADDRESS}?proof=0',
                f'/v2/accounts/{ADDRESS}.safe',f'/v2/withdrawal/stx/2/{ADDRESS}/0/10',
                f'/v2/withdrawal/ft/2/{ADDRESS}/0/{ADDRESS}/token/10',
                f'/v2/withdrawal/nft/2/{ADDRESS}/0/{ADDRESS}/nft/1']
            for path in paths:self.assertEqual(request(public,'GET',path)[0],200)
            self.assertEqual(request(public,'POST',READ,BODY,{'Content-Type':'application/json'})[0],200)
            raw=b'\x80\x00\xffsigned-transaction'
            self.assertEqual(request(public,'POST','/v2/transactions',raw,{'Content-Type':'application/octet-stream'})[0],200)
            self.assertEqual(calls[-1][2],raw)

    def test_l2_token_balance_reads_and_ft_withdrawal_proofs_forward(self):
        # Juice net sBTC / USDCx copies: wallets read get-balance and fetch FT proofs.
        operator='SPXZZE18W5CB42N8V353MNYT6Z62DVN2T1R2Z55B'
        me='SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T'
        with servers() as (public,upstream,calls):
            for token in ['sbtc-l2','usdcx-l2']:
                path=f'/v2/contracts/call-read/{operator}/{token}/get-balance'
                self.assertEqual(request(public,'POST',path,json.dumps({'sender':me,'arguments':[]}).encode(),{'Content-Type':'application/json'})[0],200)
                self.assertEqual(calls[-1][1],path)
                proof=f'/v2/withdrawal/ft/3502/{me}/0/{operator}/{token}/50000'
                self.assertEqual(request(public,'GET',proof)[0],200)
                self.assertEqual(calls[-1][1],proof)

    def test_observer_admin_and_other_rpc_routes_never_reach_upstream(self):
        with servers() as (public,upstream,calls):
            for method,path in [('POST','/new_block'),('POST','/new_mempool_tx'),('GET','/v2/neighbors'),
              ('GET','/v2/headers/10'),('GET','/v2/contracts/interface/a/b'),('POST','/v2/map_entry/a/b/c'),
              ('GET','/v2/transactions'),('GET','/v2/transactions/abc'),('POST','/v2/info'),
              ('GET','/admin'),('GET','/v2/info/../new_block'),('GET','//v2/info'),
              ('GET','http://evil.test/v2/info'),('GET','/v2%2finfo'),('GET','/v2/%252e%252e/new_block'),
              ('GET','/v2/info?endpoint=/new_block'),('GET',f'/v2/accounts/{ADDRESS}?proof=0&proof=1')]:
                with self.subTest(method=method,path=path):self.assertEqual(request(public,method,path)[0],404)
            self.assertEqual(request(public,'PUT','/v2/info')[0],501)
            self.assertEqual(calls,[])

    def test_peer_rate_limit_cannot_be_bypassed_with_forwarded_headers(self):
        now=[0.0]
        limits=gateway.Limits(2,1,clock=lambda:now[0])
        with servers(limits) as (public,upstream,calls):
            for n in range(2):self.assertEqual(request(public,'GET','/v2/info',headers={'X-Forwarded-For':str(n)})[0],200)
            status,headers,_=request(public,'GET','/v2/info',headers={'X-Forwarded-For':'new-address'})
            self.assertEqual(status,429);self.assertEqual(headers['Retry-After'],'60')
            self.assertEqual(len(calls),2)
            now[0]=30;self.assertEqual(request(public,'GET','/v2/info')[0],200)
            for expected in [200,429]:self.assertEqual(request(public,'POST','/v2/transactions',b'x',{'Content-Type':'application/octet-stream'})[0],expected)

    def test_global_limit_and_client_memory_are_bounded(self):
        limits=gateway.Limits(1,1,clock=lambda:0)
        self.assertEqual(sum(limits.take(str(i),'read') for i in range(100)),10)
        for i in range(11000):limits.take(str(i),'read')
        self.assertLessEqual(len(limits.clients),10000)

    def test_headers_and_credentials_are_not_forwarded_or_reflected(self):
        with servers() as (public,upstream,calls):
            status,headers,_=request(public,'GET','/v2/info',headers={'Authorization':'secret','Cookie':'secret','X-Forwarded-For':'fake','Origin':'chrome-extension://test'})
            self.assertEqual(status,200);self.assertEqual(headers['Access-Control-Allow-Origin'],'*')
            self.assertNotIn('Set-Cookie',headers)
            for field in ['Authorization','Cookie','X-Forwarded-For','Origin']:self.assertNotIn(field,calls[0][3])

    def test_cors_preflight_is_allowed_only_for_a_permitted_operation(self):
        with servers() as (public,upstream,calls):
            self.assertEqual(request(public,'OPTIONS',READ,headers={'Access-Control-Request-Method':'POST'})[0],204)
            self.assertEqual(request(public,'OPTIONS','/new_block',headers={'Access-Control-Request-Method':'POST'})[0],404)
            self.assertEqual(calls,[])

    def test_body_and_query_validation_rejects_before_forwarding(self):
        with servers() as (public,upstream,calls):
            cases=[('POST',READ,b'{}',{'Content-Type':'application/json'},400),
                   ('POST',READ,BODY,{'Content-Type':'text/plain'},415),
                   ('POST','/v2/transactions',b'x',{'Content-Type':'application/octet-stream','Content-Length':'2097153'},413),
                   ('POST','/v2/transactions',b'x',{'Content-Type':'application/octet-stream','Transfer-Encoding':'chunked'},400),
                   ('GET','/v2/info',b'x',{},400)]
            for method,path,body,headers,expected in cases:
                with self.subTest(path=path,expected=expected):self.assertEqual(request(public,method,path,body,headers)[0],expected)
            self.assertEqual(calls,[])

    def test_upstream_failure_does_not_change_destination(self):
        public=gateway.Gateway(('127.0.0.1',0),('127.0.0.1',1))
        thread=threading.Thread(target=public.serve_forever,daemon=True);thread.start()
        try:self.assertEqual(request(public,'GET','/v2/info')[0],502)
        finally:public.shutdown();public.server_close();thread.join()

    def test_connection_limit_rejects_extra_slow_clients(self):
        with servers(connections=1) as (public,upstream,calls):
            idle=socket.create_connection(public.server_address,timeout=2)
            try:
                time.sleep(.1)
                self.assertEqual(request(public,'GET','/v2/info')[0],503)
                self.assertEqual(calls,[])
            finally:idle.close()

class IndexRoutes(unittest.TestCase):
    def test_index_routes_and_query_validation(self):
        r=gateway.route
        self.assertEqual(r('GET','/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs'),'read')
        self.assertEqual(r('GET','/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs?limit=50&before=123'),'read')
        self.assertIsNone(r('GET','/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs?limit=51'))
        self.assertIsNone(r('GET','/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs?limit=0'))
        self.assertIsNone(r('GET','/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs?other=1'))
        self.assertIsNone(r('POST','/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs'))
        A='/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/activity'
        self.assertEqual(r('GET',A),'read')
        self.assertEqual(r('GET',A+'?limit=20&before=1764790000.3502.1'),'read')
        self.assertEqual(r('GET',A+'?before=1764790000'),'read')
        self.assertIsNone(r('GET',A+'?limit=51'))
        self.assertIsNone(r('GET',A+'?before=1.2.3.4'))
        self.assertIsNone(r('GET',A+'?before=abc'))
        self.assertIsNone(r('GET',A+'?evil=1'))
        self.assertIsNone(r('POST',A))
        self.assertIsNone(r('GET','/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs?before=1.2'))
        self.assertEqual(r('GET','/v2/juice/tx/0x'+'ab'*32),'read')
        self.assertIsNone(r('GET','/v2/juice/tx/0x12'))
        self.assertIsNone(r('GET','/v2/juice/admin'))

    def test_index_paths_go_to_the_index_port(self):
        hits=[]
        class Idx(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                hits.append(self.path);self.send_response(200);self.send_header('Content-Type','application/json');self.end_headers();self.wfile.write(b'{"results":[]}')
            def log_message(self,*_):pass
        idx=http.server.ThreadingHTTPServer(('127.0.0.1',0),Idx)
        t=threading.Thread(target=idx.serve_forever,daemon=True);t.start()
        try:
            with servers() as (public,upstream,calls):
                public.index_upstream=idx.server_address
                self.assertEqual(request(public,'GET','/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs?limit=5')[0],200)
                self.assertEqual(hits,['/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs?limit=5'])
                self.assertEqual(calls,[])
        finally:idx.shutdown();idx.server_close()

if __name__=='__main__':unittest.main(verbosity=2)
