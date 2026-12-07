import argparse
import json
import pathlib
import sys
import datetime
import urllib.parse
import urllib.request
import socket
import httpx
from google import genai
from google.genai import types
SOURCE='platform-refactor-g7-sdk-synthetic-v1'
class CaptureStream(httpx.SyncByteStream):
    def __init__(self,stream,record):self.stream=stream;self.record=record
    def __iter__(self):
        import base64
        for chunk in self.stream:
            self.record['chunks'].append({'at':datetime.datetime.now(datetime.timezone.utc).isoformat(),'base64':base64.b64encode(chunk).decode()})
            yield chunk
    def close(self):self.stream.close()
class CaptureTransport(httpx.BaseTransport):
    def __init__(self,wire):self.inner=httpx.HTTPTransport();self.wire=wire
    def handle_request(self,request):
        if request.url.host!='127.0.0.1' or request.url.scheme!='http':raise ValueError('Nonlocal SDK request blocked')
        response=self.inner.handle_request(request);record={'url':str(request.url.copy_with(query=None)),'status':response.status_code,'chunks':[]};self.wire.append(record)
        return httpx.Response(response.status_code,headers=response.headers,stream=CaptureStream(response.stream,record),extensions=response.extensions)
    def close(self):self.inner.close()


def local_url(value):
    url=urllib.parse.urlparse(value)
    if url.scheme!='http' or url.hostname!='127.0.0.1' or not url.port or url.username or url.password:
        raise ValueError('URL must be explicit http://127.0.0.1:PORT')
    return value.rstrip('/')

def request(url,method='GET',body=None,headers=None):
    req=urllib.request.Request(url,data=json.dumps(body).encode() if body is not None else None,method=method,headers={'content-type':'application/json',**(headers or {})})
    with urllib.request.urlopen(req,timeout=10) as response:
        return json.load(response)

def main():
    parser=argparse.ArgumentParser()
    for name in ['base-url','mock-url','request-key','admin-key','out']:parser.add_argument('--'+name,required=True)
    parser.add_argument('--versions',default='v1beta,v1');parser.add_argument('--model',default='gemini-g7-synthetic')
    args=parser.parse_args();args.base_url=local_url(args.base_url);args.mock_url=local_url(args.mock_url)
    if any(not key.startswith('synthetic-') for key in [args.request_key,args.admin_key]):raise ValueError('Keys must start synthetic-')
    if urllib.parse.urlparse(args.base_url).path.rstrip('/').endswith(('/v1','/v1beta')):raise ValueError('base-url is route root without version')
    versions=args.versions.split(',')
    if any(v not in ['v1','v1beta'] for v in versions):raise ValueError('Versions must be v1/v1beta')
    wire=[]
    out=pathlib.Path(args.out).resolve();runtime_root=pathlib.Path(__file__).resolve().parent.parent/'runtime'
    if not out.is_relative_to(runtime_root) or out==runtime_root:raise ValueError('Output must be under owned worktree G7 runtime')
    out.mkdir(mode=0o700,parents=True,exist_ok=True);results=[]
    control_headers={'x-g7-control-key':args.admin_key}
    def control(scenario,run_id):return request(args.mock_url+'/__g7/control','POST',{'scenario':scenario,'runId':run_id},control_headers)
    def events():return request(args.mock_url+'/__g7/events',headers=control_headers)
    def text(response):return ''.join(part.text or '' for candidate in response.candidates or [] for part in candidate.content.parts or [])
    def dump(value):return value.model_dump(mode='json',exclude_none=True) if hasattr(value,'model_dump') else value
    def prepare():
        base=urllib.parse.urlsplit(args.base_url);admin=f'{base.scheme}://{base.netloc}/api/admin'
        headers={'authorization':'Bearer '+args.admin_key,'x-api-key':args.admin_key}
        data=request(admin+'/accounts?platform=gemini',headers=headers)
        accounts=[a for a in data.get('accounts',[]) if a.get('platform')=='gemini' and a.get('baseUrl','').rstrip('/')==args.mock_url]
        assert len(accounts)>=2,'Failover needs >=2 Gemini accounts pointing at exact mock-url'
        for account in accounts:
            for operation in ['cooldown/clear','auto-disabled/clear']:request(f'{admin}/accounts/{account["id"]}/{operation}','POST',{},headers)
        return [a['id'] for a in accounts]
    for version in versions:
        client=genai.Client(vertexai=False,api_key=args.request_key,http_options=types.HttpOptions(base_url=args.base_url,api_version=version,timeout=20000,retry_options=types.HttpRetryOptions(attempts=1),client_args={'trust_env':False,'transport':CaptureTransport(wire)}))
        contents=[types.Content(role='user',parts=[types.Part(text='G7 synthetic client acceptance')])]
        for scenario in ['normal','stream','tool','countTokens','models','failover','heartbeat','posterror']:
            wire_start=len(wire)
            record={'client':'python','version':version,'scenario':scenario,'source':SOURCE,'startedAt':datetime.datetime.now(datetime.timezone.utc).isoformat()};detail={};chunks=[];caught=None
            try:
                if scenario=='failover':detail['resetAccountIds']=prepare()
                control('normal' if scenario in ['countTokens','models'] else scenario,f'python-{version}-{scenario}')
                if scenario=='normal':
                    response=client.models.generate_content(model=args.model,contents=contents);assert 'G7_OK' in text(response);detail['response']=dump(response)
                elif scenario=='tool':
                    tool=types.Tool(function_declarations=[types.FunctionDeclaration(name='synthetic_weather',description='Synthetic temperature',parameters={'type':'OBJECT','properties':{'city':{'type':'STRING'}},'required':['city']})])
                    config=types.GenerateContentConfig(tools=[tool],automatic_function_calling=types.AutomaticFunctionCallingConfig(disable=True))
                    response=client.models.generate_content(model=args.model,contents=contents,config=config);call=response.function_calls[0]
                    assert call.name=='synthetic_weather' and call.args['city']=='fixture-city'
                    returned=client.models.generate_content(model=args.model,contents=[*contents,response.candidates[0].content,types.Content(role='user',parts=[types.Part(function_response=types.FunctionResponse(id=call.id,name=call.name,response={'temperature':23,'city':call.args['city']}))])],config=config)
                    assert 'G7_TOOL_RESULT_OK' in text(returned);detail.update(call=dump(call),returned=dump(returned))
                elif scenario=='countTokens':
                    response=client.models.count_tokens(model=args.model,contents=contents);assert response.total_tokens>0;detail['response']=dump(response)
                elif scenario=='models':
                    listed=[]
                    for item in client.models.list(config={'page_size':10}):
                        listed.append(dump(item))
                        if len(listed)>=50:break
                    assert any(args.model in item.get('name','') for item in listed)
                    item=client.models.get(model=args.model);assert args.model in item.name;detail.update(listed=listed,item=dump(item))
                else:
                    try:
                        for chunk in client.models.generate_content_stream(model=args.model,contents=contents):chunks.append({'text':text(chunk),'raw':dump(chunk)})
                    except Exception as error:caught={'name':type(error).__name__,'message':str(error),'code':getattr(error,'code',None)}
                    output=''.join(item['text'] for item in chunks);detail.update(output=output,chunks=chunks,exception=caught)
                    if scenario=='posterror':
                        assert 'G7_BEFORE_ERROR' in output,'Missing first text before error'
                        assert caught,'SILENT_STREAM_ERROR: SDK ended successfully after Google error'
                        assert caught['code']==503,f'Expected APIError503, got {caught}'
                    else:assert not caught and 'G7_OK' in output,f'Unexpected stream outcome {caught}'
                evidence=events();record['evidence']=evidence
                if scenario=='failover':
                    requests=[e for e in evidence['events'] if e['kind']=='request' and e.get('action') in ['generateContent','streamGenerateContent']]
                    first=next((r for r in requests if r['outcome']=='pre-output-503'),None);success=next((r for r in requests if r['outcome']=='failover-success'),None)
                    assert first and success and requests.index(first)<requests.index(success) and first['accountHash']!=success['accountHash'],'No different-account failover proof'
                if scenario=='heartbeat':
                    import base64
                    assert any(e.get('frameKind')=='comment' for e in evidence['events'])
                    downstream=b''.join(base64.b64decode(chunk['base64']) for item in wire[wire_start:] for chunk in item['chunks']).decode()
                    assert downstream,'No downstream wire capture'
                    assert not any(line.startswith(':') for line in downstream.splitlines()),'DISABLED_KEEPALIVE_LEAK: downstream comment received'
                    terminal=chunks[-1]['raw'].get('usage_metadata',{}) if chunks else {}
                    assert terminal.get('prompt_token_count',0)>0 and terminal.get('candidates_token_count',0)>0,'No terminal SDK usage after disabled keepalive'
                    detail['keepalivePolicy']='disabled'
                    detail['keepalive']={'upstreamCommentObserved':True,'downstreamCommentObserved':False,'terminalUsage':terminal}
                if scenario=='tool':assert any(e.get('functionPairing',{}).get('valid') for e in evidence['events'])
                record['status']='PASS'
            except Exception as error:
                record.update(status='FAIL',error={'name':type(error).__name__,'message':str(error)})
                try:record['evidence']=events()
                except Exception:pass
            detail['wire']=wire[wire_start:]
            record['detail']=detail;results.append(record)
            (out/'python-results.json').write_text(json.dumps({'source':SOURCE,'client':'google-genai','results':results},ensure_ascii=False,indent=2)+'\n')
        client.close()
    counts={'pass':sum(r['status']=='PASS' for r in results),'fail':sum(r['status']=='FAIL' for r in results)}
    print(json.dumps(counts));return bool(counts['fail'])
if __name__=='__main__':sys.exit(main())
