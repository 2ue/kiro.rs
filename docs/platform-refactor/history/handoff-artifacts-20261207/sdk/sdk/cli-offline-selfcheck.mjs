import assert from 'node:assert/strict';
import vm from 'node:vm';
import {readFileSync,writeFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {localCliSettings,localFetchKind} from './cli-config.mjs';
const checks=[];const check=(name,fn)=>{fn();checks.push(name)};
const settings=localCliSettings('gemini-g7-synthetic');
check('ripgrep acquisition disabled',()=>assert.equal(settings.tools.useRipgrep,false));
check('update and telemetry disabled',()=>{assert.equal(settings.general.enableAutoUpdate,false);assert.equal(settings.general.enableAutoUpdateNotification,false);assert.equal(settings.telemetry.enabled,false)});
check('only real read tools remain',()=>assert.deepEqual(settings.tools.core,['list_directory','read_file']));
check('memory relaunch configured off',()=>assert.equal(settings.advanced.autoConfigureMemory,false));
check('data resource is local',()=>assert.equal(localFetchKind('data:application/octet-stream;base64,AGFzbQEAAA=='),'embedded-data'));
check('remote HTTP and HTTPS blocked',()=>{assert.equal(localFetchKind('https://github.com/microsoft/ripgrep-prebuilt/releases/download/test'),'blocked');assert.equal(localFetchKind('http://example.com'),'blocked')});
check('loopback HTTP allowed',()=>assert.equal(localFetchKind('http://127.0.0.1:39488/cc'),'local-http'));
// Execute the real preload in a VM with inert transport stubs, without opening sockets.
const logs=[],calls=[];
const socketPrototype={connect(){throw Error('No sockets in selfcheck')}};
const modules={
 'node:path':await import('node:path'),
 'node:fs':{appendFileSync(_path,value){logs.push(JSON.parse(value))}},
 'node:os':{homedir:()=>'/unowned'},
 'node:http':{request(){throw Error('No HTTP in selfcheck')},get(){throw Error('No HTTP in selfcheck')}},
 'node:https':{request(){throw Error('No HTTPS in selfcheck')},get(){throw Error('No HTTPS in selfcheck')}},
 'node:net':{Socket:{prototype:socketPrototype}},
 'node:tls':{connect(){throw Error('No TLS in selfcheck')}},
 'node:dns':{lookup(){throw Error('No DNS in selfcheck')}},
 'node:module':{syncBuiltinESMExports(){}}
};
const here=resolve('target/platform-refactor-validation/g7/sdk'),runtime=resolve(here,'../runtime');
const context=vm.createContext({require:name=>modules[name],__dirname:here,process:{env:{G7_NETWORK_LOG:runtime+'/offline-network.jsonl',GEMINI_CLI_HOME:runtime+'/offline-home',TMPDIR:runtime+'/offline-temp'}},URL,Buffer,Date,Response,ReadableStream,fetch:async(input)=>{calls.push(String(input));return new Response('offline-embedded')}});
vm.runInContext(readFileSync(resolve(here,'cli-local-only.cjs'),'utf8'),context);
const response=await context.fetch('data:application/octet-stream;base64,AGFzbQEAAA==');
assert.equal(await response.text(),'offline-embedded');checks.push('real guard passes embedded data without network');
assert(logs.some(row=>row.kind==='embedded-data'));checks.push('embedded resource separately recorded');
await assert.rejects(()=>context.fetch('https://github.com/microsoft/ripgrep-prebuilt/releases/download/test'));
assert.equal(calls.length,1);assert(logs.some(row=>row.kind==='blocked'&&row.host==='github.com'));checks.push('real guard blocks remote before transport');
const runner=readFileSync(resolve(here,'cli-matrix.mjs'),'utf8');
check('real child relaunch explicitly disabled',()=>assert(runner.includes("GEMINI_CLI_NO_RELAUNCH:'true'")));
check('timeout owns detached process group',()=>{assert(runner.includes('detached:true'));assert(runner.includes('process.kill(-child.pid,signal)'))});
check('strict network oracle retained',()=>assert(runner.includes("assert(!run.network.some(event=>event.kind==='blocked')")));
check('strict posterror oracle retained',()=>assert(runner.includes("assert(run.code!==0||errors.length>0,'SILENT_STREAM_ERROR")));
check('tool pairing oracle retained',()=>{assert(runner.includes("e.functionPairing?.name==='list_directory'&&e.functionPairing.valid"));assert(runner.includes("e.functionPairing?.name==='read_file'&&e.functionPairing.valid"))});
const result={mode:'pure configuration and VM guard checks; no CLI, server, sockets or requests',checks:checks.length,names:checks,errors:0};writeFileSync(resolve(here,'cli-offline-selfcheck.json'),JSON.stringify(result,null,2)+'\n');console.log(JSON.stringify(result));
