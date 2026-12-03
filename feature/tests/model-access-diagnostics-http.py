#!/usr/bin/env python3
# Requires psycopg[binary] and redis; never builds or accesses production.
import concurrent.futures, datetime, http.server, json, os, signal, socket, subprocess, threading, time, urllib.error, urllib.parse, urllib.request, uuid
from pathlib import Path
import psycopg
from psycopg import sql
from psycopg.conninfo import conninfo_to_dict, make_conninfo
from psycopg.types.json import Jsonb
import redis
ROOT=Path(__file__).resolve().parents[2]
ART=Path(os.environ['KIRO_MODEL_DIAGNOSTICS_ARTIFACT_ROOT']).resolve(); ART.mkdir(parents=True,exist_ok=True)
BINARY=Path(os.environ['KIRO_RS_BINARY'])
assert BINARY.is_absolute() and BINARY.is_file(), 'KIRO_RS_BINARY must be an absolute frozen binary'
base={'postgres':{'url':os.environ['KIRO_RS_TEST_POSTGRES_URL']},'redis':{'url':os.environ['KIRO_RS_TEST_REDIS_URL']}}
for value in [base['postgres']['url'],base['redis']['url']]:
 parsed=urllib.parse.urlsplit(value)
 assert parsed.hostname in ['127.0.0.1','localhost'] and parsed.port!=9022, 'only isolated loopback storage is allowed'
assert os.environ.get('KIRO_RS_TEST_POSTGRES_ISOLATED')=='1' and os.environ.get('KIRO_RS_TEST_REDIS_ISOLATED')=='1', 'explicit storage isolation confirmation is required' 
db='kiro_model_diag_'+uuid.uuid4().hex[:12]; prefix='kiro-model-diag-'+uuid.uuid4().hex
pgargs=conninfo_to_dict(base['postgres']['url']); adminargs={**pgargs,'dbname':'postgres'}
pgurl=urllib.parse.urlsplit(base['postgres']['url']); newurl=urllib.parse.urlunsplit(pgurl._replace(path='/'+db))
rc=redis.Redis.from_url(base['redis']['url']); processes=[]; logs=[]; created=False; server=None
state={'mode':'normal','delay':0,'calls':[]}; lock=threading.Lock()
class Fake(http.server.BaseHTTPRequestHandler):
 def log_message(self,*args): pass
 def do_GET(self): self.handle_request()
 def do_POST(self): self.handle_request()
 def handle_request(self):
  q=urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query); origin=q.get('origin',[''])[0]
  raw=self.rfile.read(int(self.headers.get('content-length','0'))); body=json.loads(raw or b'{}')
  with lock: state['calls'].append((self.command,urllib.parse.urlsplit(self.path).path,origin,self.headers.get('authorization'))); mode=state['mode'];delay=state['delay']
  if origin not in ['AI_EDITOR','KIRO_CLI']:
   data={'error':'unexpected inference or auxiliary request'}; self.send_response(400)
  else:
   time.sleep(delay)
   assert self.headers.get('authorization','').startswith('Bearer fixture-')
   assert q.get('profileArn')
   if origin=='KIRO_CLI': assert body['origin']==origin
   if mode=='invalid' and origin=='KIRO_CLI': data={'models':None,'secret':'do-not-expose-fixture'}
   elif 'nextToken' not in q: data={'models':[{'modelId':'common'}],'nextToken':'page-2'}
   else: data={'models':[{'modelId':'claude-sonnet-4' if origin=='AI_EDITOR' else 'other-model'}]}
   self.send_response(200)
  payload=json.dumps(data).encode();self.send_header('content-type','application/json');self.send_header('content-length',str(len(payload)));self.end_headers();self.wfile.write(payload)
def free_port():
 with socket.socket() as sock: sock.bind(('127.0.0.1',0));return sock.getsockname()[1]
def api(port,path,method='GET',data=None,timeout=55):
 req=urllib.request.Request(f'http://127.0.0.1:{port}/api/admin'+path,data=json.dumps(data).encode() if data is not None else (b'' if method=='POST' else None),method=method,headers={'x-api-key':'fixture-admin','content-type':'application/json'})
 try:
  with urllib.request.urlopen(req,timeout=timeout) as response:return response.status,json.load(response)
 except urllib.error.HTTPError as error:return error.code,json.load(error)
def start(port):
 log=open(ART/f'service-{port}.log','w');logs.append(log)
 env={key:value for key,value in os.environ.items() if not key.startswith(('KIRO_RS_POSTGRES_', 'KIRO_RS_REDIS_', 'KIRO_RS_OBSERVABILITY_REDIS_', 'KIRO_CAPTURE_', 'KIRO_REQUEST_CAPTURE_')) and key!='KIRO_API_KEY'}
 env.update({'KIRO_RS_HOST':'127.0.0.1','KIRO_RS_PORT':str(port),'RUST_LOG':'warn'})
 proc=subprocess.Popen([str(BINARY),'--config',str(ART/'config.json')],env=env,stdout=log,stderr=log);processes.append(proc)
 for _ in range(120):
  if proc.poll() is not None:raise AssertionError('owned service exited; inspect redacted log locally')
  try:
   if api(port,'/system/version',timeout=1)[0]==200:return
  except Exception:pass
  time.sleep(.25)
 raise AssertionError('owned service startup timeout')
try:
 with psycopg.connect(**adminargs,autocommit=True) as conn:conn.execute(sql.SQL('CREATE DATABASE {}').format(sql.Identifier(db)));created=True
 server=http.server.ThreadingHTTPServer(('127.0.0.1',0),Fake);thread=threading.Thread(target=server.serve_forever,daemon=True);thread.start()
 p1,p2=free_port(),free_port()
 config={'host':'127.0.0.1','port':p1,'postgres':{'url':newurl,'maxConnections':6},'redis':{'url':base['redis']['url'],'keyPrefix':prefix},'adminApiKey':'fixture-admin','apiKey':'fixture-request','kiroUpstreamBaseUrl':f'http://127.0.0.1:{server.server_port}','kiroUpstreamResponseTimeoutSecs':3,'credentialRpm':0,'defaultEndpoint':'ide'}
 (ART/'config.json').write_text(json.dumps(config));os.chmod(ART/'config.json',0o600)
 start(p1)
 creds=[{'refreshToken':f'fixture-refresh-{i}','accessToken':f'fixture-access-{i}','expiresAt':(datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(hours=1)).isoformat(),'authMethod':'social','profileArn':'arn:aws:codewhisperer:us-east-1:123456789012:profile/MODELTEST','endpoint':'ide','disabled':False,'warmupRemaining':0} for i in range(1,5)]
 # Seed only the freshly-created owned DB; OAuth import intentionally refreshes tokens and is outside this diagnostic test.
 processes[0].send_signal(signal.SIGTERM);processes[0].wait(timeout=15)
 with psycopg.connect(**{**pgargs,'dbname':db}) as conn:
  for id,credential in enumerate(creds,1):
   credential['id']=id
   conn.execute('INSERT INTO credentials (id, data) VALUES (%s,%s)',(id,Jsonb(credential)))
 ids=[1,2,3,4]
 start(p1)
 # Startup catalog refreshes are excluded from the explicit probe accounting below.
 time.sleep(.25)
 with psycopg.connect(**{**pgargs,'dbname':db}) as conn:
  before=conn.execute('SELECT id,data FROM credentials ORDER BY id').fetchall()
 assert api(p1,f'/credentials/{ids[0]}/model-diagnostics')[1] is None
 status,first=api(p1,f'/credentials/{ids[0]}/model-diagnostics','POST');assert status==200,(status,first)
 assert first['comparison']=='claude_only_in_ide';assert [s['httpSends'] for s in first['sources']]==[2,2]
 start(p2)
 assert api(p2,f'/credentials/{ids[0]}/model-diagnostics')[1]==first
 hits=len(state['calls']);assert api(p2,f'/credentials/{ids[0]}/model-diagnostics','POST')[0]==409;assert len(state['calls'])==hits
 rc.delete(prefix+f':model_diagnostics:account:{ids[0]}');state['mode']='invalid'
 status,failed=api(p2,f'/credentials/{ids[0]}/model-diagnostics','POST');assert status==200,(status,failed)
 assert failed['comparison']=='inconclusive';assert failed['sources'][1]['current'] is None
 assert failed['sources'][1]['lastSuccess']==first['sources'][1]['current'];assert 'do-not-expose-fixture' not in json.dumps(failed)
 assert api(p1,f'/credentials/{ids[1]}/model-diagnostics')[1] is None
 state['mode']='normal';state['delay']=.35
 with concurrent.futures.ThreadPoolExecutor(3) as executor:
  outcomes=list(executor.map(lambda id:api(p1 if id%2 else p2,f'/credentials/{id}/model-diagnostics','POST')[0],ids[1:]))
 assert sorted(outcomes)==[200,200,409],outcomes
 canceled_id=ids[1:][outcomes.index(409)]
 hits=len(state['calls'])
 canceled=socket.create_connection(('127.0.0.1',p1))
 canceled.sendall((f'POST /api/admin/credentials/{canceled_id}/model-diagnostics HTTP/1.1\r\nHost: 127.0.0.1\r\nx-api-key: fixture-admin\r\nContent-Length: 0\r\n\r\n').encode())
 for _ in range(40):
  if len(state['calls'])>hits:break
  time.sleep(.025)
 assert len(state['calls'])>hits
 canceled.close()
 for _ in range(80):
  if api(p2,f'/credentials/{canceled_id}/model-diagnostics')[1] is not None:break
  time.sleep(.1)
 else:raise AssertionError('client disconnect prevented report persistence')
 for _ in range(40):
  if not list(rc.scan_iter(match=prefix+':model_diagnostics:slot:*')):break
  time.sleep(.05)
 else:raise AssertionError('global slots leaked after client disconnect')
 with psycopg.connect(**{**pgargs,'dbname':db}) as conn:
  after=conn.execute('SELECT id,data FROM credentials ORDER BY id').fetchall()
 assert after==before,'diagnostics changed credential configuration'
 with lock:unexpected=[c[:3] for c in state['calls'] if c[2] not in ['AI_EDITOR','KIRO_CLI']]
 assert not unexpected,unexpected
 result={'passed':True,'checks':['fresh report null','same identity two origins paginated','persistent GET across two service instances','cross-instance cooldown sends zero HTTP','last good retained after malformed catalog','raw response not exposed','account isolation','global two-slot gate across replicas','credential configuration unchanged','client disconnect still persists and releases slots','zero inference calls'],'globalGateStatuses':sorted(outcomes)}
 (ART/'http-result.json').write_text(json.dumps(result,indent=2));print(json.dumps(result))
finally:
 for process in processes:
  if process.poll() is None:process.send_signal(signal.SIGTERM)
 for process in processes:
  try:process.wait(timeout=15)
  except subprocess.TimeoutExpired:process.kill();process.wait()
 for log in logs:log.close()
 if server:server.shutdown();server.server_close()
 keys=list(rc.scan_iter(match=prefix+':*'))
 if keys:rc.delete(*keys)
 if created:
  with psycopg.connect(**adminargs,autocommit=True) as conn:
   conn.execute('SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname=%s AND pid<>pg_backend_pid()',(db,))
   conn.execute(sql.SQL('DROP DATABASE {}').format(sql.Identifier(db)))
 (ART/'cleanup.json').write_text(json.dumps({'ownedServicesStopped':all(p.poll() is not None for p in processes),'ownedDatabaseDropped':created,'ownedRedisKeysRemaining':len(list(rc.scan_iter(match=prefix+':*')))}))
