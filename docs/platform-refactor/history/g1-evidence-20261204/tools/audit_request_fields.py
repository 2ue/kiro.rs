#!/usr/bin/env python3
"""Read Rust DTOs and runner AST to reject unknown fixture request fields."""
import ast
import hashlib
import json
import re
from pathlib import Path
repo=Path('/Users/yuanfeijie/Desktop/procode/2ue_kiro.rs-platform-refactor')
here=Path(__file__).resolve().parent
runner=ast.parse((here/'g1_runtime.py').read_text())
sources={}
checks={}

def camel(name):
    parts=name.split('_')
    return parts[0]+''.join(part[:1].upper()+part[1:] for part in parts[1:])

def fields(path,name):
    text=(repo/path).read_text();sources[path]=hashlib.sha256((repo/path).read_bytes()).hexdigest()
    match=re.search(r'\bstruct '+re.escape(name)+r'\s*\{(.*?)^\}',text,re.M|re.S)
    assert match,'Rust struct unavailable: '+name
    return {camel(name) for name in re.findall(r'^\s*(?:pub(?:\([^)]*\))?\s+)?([a-z_][a-z0-9_]*)\s*:',match[1],re.M)}

def fn(name):return next(node for node in ast.walk(runner) if isinstance(node,ast.FunctionDef) and node.name==name)
def keys(node):
    assert isinstance(node,ast.Dict),'request dictionary expected'
    return {key.value for key in node.keys if isinstance(key,ast.Constant) and isinstance(key.value,str)}
def return_dict(name):return next(node.value for node in ast.walk(fn(name)) if isinstance(node,ast.Return) and isinstance(node.value,ast.Dict))
def check(name,actual,allowed):
    checks[name]={'pass':actual<=allowed,'actual_fields':sorted(actual),'unknown_fields':sorted(actual-allowed)}

account=fields('src/accounts/requests.rs','CreateAccountInput')
copy_fields=fields('src/admin/types.rs','CopyAccountRequest')
mapping=fields('src/config/model_mapping.rs','ModelMappingRule')
model_fields=fields('src/common/contracts/models.rs','ModelCapabilityItem')
pricing_fields=fields('src/common/contracts/pricing.rs','ModelPricing')|{'platform','model','source','sourceUrl'}
config_fields=fields('src/config/mod.rs','Config')
pg_fields=fields('src/config/infra.rs','PostgresConfig')
redis_fields=fields('src/config/infra.rs','RedisConfig')
scenario=fields('src/admin/route_scenarios.rs','RouteScenario')
scenario_content=fields('src/admin/route_scenarios.rs','RouteScenarioContent')
test_fields=fields('src/admin/types.rs','AccountTestRequest')
http=fn('http_gate')
base=next(node.value for node in ast.walk(http) if isinstance(node,ast.Assign) and any(isinstance(target,ast.Name) and target.id=='base' for target in node.targets))
check('account_base',keys(base),account)
copy_calls=[]
account_calls=[]
for call in ast.walk(http):
    if not isinstance(call,ast.Call) or not isinstance(call.func,ast.Attribute) or call.func.attr!='api' or len(call.args)<3:continue
    if not isinstance(call.args[0],ast.Constant) or call.args[0].value!='POST':continue
    route=call.args[1]
    if isinstance(route,ast.Constant) and route.value=='/accounts':
        payload=call.args[2]
        if isinstance(payload,ast.BinOp) and isinstance(payload.op,ast.BitOr):
            check('account_payload_'+str(len(account_calls)),keys(payload.right),account);account_calls.append(payload.right)
    elif isinstance(route,ast.JoinedStr) and any(isinstance(item,ast.Constant) and str(item.value).endswith('/copy') for item in route.values):
        check('copy_payload_'+str(len(copy_calls)),keys(call.args[2]),copy_fields);copy_calls.append(call.args[2])
source_payload=next(node for node in account_calls if 'modelMappingRules' in keys(node))
rule_list=next(value for key,value in zip(source_payload.keys,source_payload.values) if key.value=='modelMappingRules')
rule=rule_list.elts[0]
check('copy_source_mapping_actual_rust_dto',keys(rule),mapping)
checks['mapping_has_real_source_target']={'pass':{'source','target'}<=keys(rule) and not {'from','to'}&keys(rule)}
check('manual_price',keys(return_dict('price')),pricing_fields)
check('manual_model',keys(return_dict('model')),model_fields)
config=return_dict('config')
check('runtime_config',keys(config),config_fields)
for key,value in zip(config.keys,config.values):
    if key.value=='postgres':check('postgres_config',keys(value),pg_fields)
    if key.value=='redis':check('redis_config',keys(value),redis_fields)
for node in ast.walk(http):
    if isinstance(node,ast.Assign) and any(isinstance(t,ast.Subscript) and isinstance(t.slice,ast.Constant) and t.slice.value=='routeScenarios' for t in node.targets):
        item=node.value.elts[0];check('route_scenario',keys(item),scenario)
        content=next(v for k,v in zip(item.keys,item.values) if k.value=='content');check('route_scenario_content',keys(content),scenario_content)
# AccountTestRequest.model is required: ensure the specific test route carries it, not an empty object.
loops=[node for node in ast.walk(http) if isinstance(node,ast.For) and isinstance(node.target,ast.Tuple) and any(isinstance(t,ast.Name) and t.id=='payload' for t in node.target.elts)]
probe_loop=next(node for node in loops if isinstance(node.iter,ast.List) and any(isinstance(x,ast.Tuple) and isinstance(x.elts[0],ast.JoinedStr) and any(isinstance(v,ast.Constant) and str(v.value).endswith('/test') for v in x.elts[0].values) for x in node.iter.elts))
test_payload=probe_loop.iter.elts[0].elts[1]
check('account_test',keys(test_payload),test_fields)
checks['account_test_required_model_present']={'pass':'model' in keys(test_payload)}
source=(repo/'src/config/model_mapping.rs').read_text()
checks['mapping_normalizer_drops_empty_source_or_target']={'pass':'(!self.source.is_empty() && !self.target.is_empty()).then_some(self)' in source}
checks['source_response_checked_before_copy']={'pass':(here/'g1_runtime.py').read_text().index("copy source modelMappingRules is nonempty and exact")<(here/'g1_runtime.py').read_text().index("same=owned.api('POST'")}
assert all(item['pass'] for item in checks.values()),checks
result={'status':'passed','dynamic_executed':False,'checks':checks,'count':len(checks),'rust_source_sha256':sources,
    'runner_sha256':hashlib.sha256((here/'g1_runtime.py').read_bytes()).hexdigest(),
    'additional_correction':'AccountTestRequest.model is required; runner now sends gemini-2.5-flash instead of {} so adapter refusal is actually exercised.'}
(here/'request-field-audit.json').write_text(json.dumps(result,ensure_ascii=False,indent=2)+'\n')
print(json.dumps({'status':result['status'],'checks':result['count'],'dynamic_executed':False}))
