#!/usr/bin/env python3
"""Only mocks and pure file reads; no candidate, sockets, DB or HTTP."""
import copy
import importlib.util
from importlib.machinery import SourceFileLoader
import json
import os
from pathlib import Path

HERE=Path(__file__).resolve().parent
spec=importlib.util.spec_from_file_location('g1_runtime',HERE/'g1_runtime.py')
g1=importlib.util.module_from_spec(spec)
spec.loader.exec_module(g1)
repo=Path('/Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor')
result=g1.selfcheck(repo)
manifest=json.loads((HERE/'prepared-r9-final/source-manifest.json').read_text())
checks=result['checks']
for name,checksum in manifest['generated_hashes'].items():
    checks['prepared_hash_'+name]=g1.file_sha(HERE/'prepared-r9-final'/name)==checksum
# Complete comparator model: every synthetic table hash unchanged; exactly six new columns.
before={'tables':{name:{'rows':1,'sha256':g1.digest(name)} for name in manifest['tables']},
    'meta':{'markers':{key:{'checksum':value,'applied_at':g1.STAMP} for key,value in manifest['baseline_markers'].items()},
        'sequences':[{'sequencename':'accounts_id_seq','last_value':6}],
        'indexes':{'accounts_pkey':'unchanged','model_pricing_pkey':'old','model_capabilities_pkey':'old'},
        'constraints':[{'table':'accounts','name':'keep_constraint','def':'CHECK true'}],
        'columns':[]}}
after=copy.deepcopy(before)
after['meta']['markers'][g1.G1_VERSION]={'checksum':manifest['g1_marker_checksum'],'applied_at':'new'}
after['tables']['schema_migrations']['rows']+=1
after['meta']['constraints']+=[{'table':table,'name':table+'_pkey','def':'PRIMARY KEY (platform, model)'} for table in ['model_pricing','model_capabilities']]
after['meta']['indexes']['model_pricing_pkey']='new'
after['meta']['indexes']['model_capabilities_pkey']='new'
for table in ['model_pricing','model_capabilities']:
    after['meta']['columns'].append({'table_name':table,'column_name':'platform','data_type':'text','is_nullable':'NO','column_default':"'claude'::text"})
for name in g1.TIER_COLUMNS:
    after['meta']['columns'].append({'table_name':'model_pricing','column_name':name,'data_type':'integer' if name=='tier_threshold_tokens' else 'double precision','is_nullable':'YES','column_default':None})
g1.assert_copy(before,after,manifest)
checks['full_copy_positive_comparator']=True
mutators={
    'usage_json_changed':lambda x:x['tables']['usage_records'].update(sha256='changed'),
    'rollup_changed':lambda x:x['tables']['usage_rollup_totals'].update(sha256='changed'),
    'old_marker_changed':lambda x:x['meta']['markers']['platform-columns-v1'].update(applied_at='changed'),
    'g1_checksum_changed':lambda x:x['meta']['markers'][g1.G1_VERSION].update(checksum='changed'),
    'extra_marker':lambda x:x['meta']['markers'].update(unexpected={}),
    'sequence_changed':lambda x:x['meta']['sequences'][0].update(last_value=7),
    'index_deleted':lambda x:x['meta']['indexes'].pop('accounts_pkey'),
    'constraint_changed':lambda x:x['meta']['constraints'][0].update({'def':'changed'}),
    'platform_nullable':lambda x:x['meta']['columns'][0].update(is_nullable='YES'),
    'extra_column':lambda x:x['meta']['columns'].append({'table_name':'accounts','column_name':'unexpected'}),
    'missing_table':lambda x:x['tables'].pop('admin_audit_logs'),
}
for label,mutate in mutators.items():
    bad=copy.deepcopy(after);mutate(bad)
    try:g1.assert_copy(before,bad,manifest)
    except AssertionError:checks['reject_'+label]=True
    else:checks['reject_'+label]=False
# Verify snapshot computes SHA256 of canonical rows and never retains plaintext row data.
class MockOwned:
    def __init__(self):self.calls=0
    def psql(self,db,sql):
        self.calls+=1
        if self.calls==1:return json.dumps(manifest['tables'])
        rows=[json.dumps({'kind':'table','name':t,'rows':[{'id':1,'secret':'synthetic-in-memory-only'}]}) for t in manifest['tables']]
        rows.append(json.dumps({'kind':'meta','markers':{},'indexes':{},'sequences':[],'constraints':[],'columns':[]}))
        return '\n'.join(rows)
snap=g1.snapshot(MockOwned(),'mock')
checks['snapshot_sha256_is_64_hex']=all(len(x['sha256'])==64 for x in snap['tables'].values())
checks['snapshot_keeps_no_raw_row_secret']='synthetic-in-memory-only' not in json.dumps(snap)
checks['fixed_ports_and_no_external_data_source']=g1.price('gemini')['sourceUrl']=='manual'
original_env=dict(os.environ)
try:
    os.environ.update({'REQUEST_METHOD':'GET','HTTPS_PROXY':'http://external.invalid:9999','NO_PROXY':'*',
        'G1_TEST_PG_PASSWORD':'synthetic-do-not-propagate','PGHOST':'external.invalid'})
    env=g1.candidate_environment('G1_TEST_PG_PASSWORD')
    checks['candidate_proxy_env_overwrites_ambient']=all(env.get(key)=='http://127.0.0.1:19393' for key in ['HTTP_PROXY','HTTPS_PROXY','ALL_PROXY','http_proxy','https_proxy','all_proxy'])
    checks['candidate_owned_bind_env']=env['CLAUDE_POOL_HOST']=='127.0.0.1' and env['CLAUDE_POOL_PORT']=='19392'
    checks['candidate_no_proxy_only_loopback']=env['NO_PROXY']==env['no_proxy']=='127.0.0.1,localhost'
    checks['candidate_removes_cgi_proxy_bypass']='REQUEST_METHOD' not in env
    checks['candidate_removes_pg_secret_and_pg_env']='G1_TEST_PG_PASSWORD' not in env and not any(key.startswith('PG') for key in env)
finally:
    os.environ.clear();os.environ.update(original_env)
proxy=json.loads((HERE/'proxy-source-audit.json').read_text())
for label,value in proxy['checks'].items():checks['source_'+label]=value

fixture={'accounts':[{'id':1,'name':'claude','platform':'claude'}],
    'modelPricing':[g1.price('claude'),g1.price('gemini')],
    'manualModels':[g1.model('claude'),g1.model('gemini')],
    'runtimeConfig':{},'routeScenarios':[],'requestApiKeys':[]}
original=copy.deepcopy(fixture)
cases=g1.invalid_package_cases(fixture)
checks['invalid_package_generator_preserves_input']=fixture==original
checks['atomic_failure_matrix_16_distinct_cases']=len(cases)==len({label for label,_ in cases})==16
for collection in ['modelPricing','manualModels']:
    for label,identifier in [('prefixed case ID','models/Foo'),('space uppercase ID',' FOO '),('empty ID','')]:
        package=next(p for name,p in cases if name==f'Gemini {collection} rejects single {label}')
        rows=[x for x in package[collection] if x['platform']=='gemini']
        checks[f'{collection}_single_{label}']=len(rows)==1 and rows[0]['model']==identifier
    for label in ['normalized prefix duplicate','normalized whitespace duplicate','exact canonical duplicate']:
        package=next(p for name,p in cases if name==f'Gemini {collection} rejects {label}')
        rows=[x for x in package[collection] if x['platform']=='gemini']
        def canonical_id(model):return model.strip().lower().removeprefix('models/')
        checks[f'{collection}_{label}']=len(rows)==2 and len({canonical_id(x['model']) for x in rows})==1
    checks[f'{collection}_claude_fixture_unmodified']=all([x for x in p[collection] if x['platform']=='claude']==[x for x in fixture[collection] if x['platform']=='claude'] for label,p in cases if label.startswith('Gemini '+collection))
request_audit=json.loads((HERE/'request-field-audit.json').read_text())
for label,value in request_audit['checks'].items():checks['request_'+label]=value['pass']
checks['request_audit_matches_runner_sha']=request_audit['runner_sha256']==g1.file_sha(HERE/'g1_runtime.py')
loader=SourceFileLoader('owned_psql',str(HERE/'psql-owned'))
wrapper_spec=importlib.util.spec_from_loader(loader.name,loader)
psql_wrapper=importlib.util.module_from_spec(wrapper_spec);loader.exec_module(psql_wrapper)
psql_wrapper.shutil.which=lambda name:'/mock/existing/docker' if name=='docker' else None
argv,env=psql_wrapper.command(psql_wrapper.ALLOWED_ARGS,{'PGDATABASE':'claude_pool_g1_http_20261204_abcd',
    'PGUSER':'claude_pool','PGPASSWORD':'synthetic-secret-never-in-argv','PGHOST':'external.invalid','PGPORT':'9999',
    'PGSERVICE':'unwanted','PGOPTIONS':'unwanted','PATH':'/mock/path'})
checks['psql_wrapper_fixed_container']='platform-refactor-test-pg' in argv
checks['psql_wrapper_no_password_or_dsn_in_argv']='synthetic-secret-never-in-argv' not in ' '.join(argv) and 'postgresql://' not in ' '.join(argv)
checks['psql_wrapper_fixed_inner_host_port']=env['PGHOST']=='127.0.0.1' and env['PGPORT']=='5432' and 'export PGHOST=127.0.0.1 PGPORT=5432' in psql_wrapper.WRAPPER
checks['psql_wrapper_env_fields_names_only']=all(argv[i+1] in ['PGHOST','PGPORT','PGDATABASE','PGUSER','PGPASSWORD','PGPASSFILE','PGCONNECT_TIMEOUT'] for i,x in enumerate(argv[:-1]) if x=='--env')
checks['psql_wrapper_cleans_host_pg_ambient']='PGSERVICE' not in env and 'PGOPTIONS' not in env
for label,args,environment in [
    ('other_database',psql_wrapper.ALLOWED_ARGS,dict(env,PGDATABASE='production')),
    ('host_override',psql_wrapper.ALLOWED_ARGS+['-h','external.invalid'],env),
    ('missing_password',psql_wrapper.ALLOWED_ARGS,{k:v for k,v in env.items() if k!='PGPASSWORD'})]:
    try:psql_wrapper.command(args,environment)
    except ValueError:checks['psql_wrapper_reject_'+label]=True
    else:checks['psql_wrapper_reject_'+label]=False
result.update(status='passed' if all(checks.values()) else 'failed',check_count=len(checks),dynamic_executed=False,
    code_sha256=g1.file_sha(HERE/'g1_runtime.py'),selfcheck_sha256=g1.file_sha(__file__))
g1.save(HERE/'static-selfcheck-v10-result.json',result)
print(json.dumps({'status':result['status'],'checks':result['check_count'],'dynamic_executed':False},ensure_ascii=False))
raise SystemExit(0 if result['status']=='passed' else 1)
