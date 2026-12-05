import { spawn } from 'node:child_process';
import { dirname,resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { mkdirSync,writeFileSync } from 'node:fs';
import { SOURCE,JS_SDK,jsSdkIdentity,ownedPath,options,validateOptions } from './common.mjs';
const here=dirname(fileURLToPath(import.meta.url));
const opts=validateOptions(options({python:{type:'string',default:resolve(here,'venv/bin/python')},'js-sdk-path':{type:'string',default:JS_SDK},'cli-workspace':{type:'string'},clients:{type:'string',default:'python,js,cli'}}));
if(!opts['cli-workspace'])throw new Error('--cli-workspace required and must match mock startup');
opts['cli-workspace']=ownedPath(opts['cli-workspace'],'cli-workspace');
const clients=opts.clients.split(',');if(!clients.every(x=>['python','js','cli'].includes(x)))throw new Error('clients only python,js,cli');mkdirSync(opts.out,{recursive:true,mode:0o700});
const selectedJsSdk=clients.includes('js')?jsSdkIdentity(opts['js-sdk-path']):null;
const args=['--base-url',opts['base-url'],'--mock-url',opts['mock-url'],'--request-key',opts['request-key'],'--admin-key',opts['admin-key'],'--out',opts.out,'--model',opts.model,'--versions',opts.versions];const runs=[];
for(const client of clients){const command=client==='python'?opts.python:process.execPath;const script=resolve(here,client==='python'?'python-matrix.py':client==='js'?'js-matrix.mjs':'cli-matrix.mjs');const clientArgs=[script,...args,...(client==='cli'?['--cli-workspace',opts['cli-workspace']]:client==='js'?['--sdk-path',opts['js-sdk-path']]:[])];const result=await new Promise(resolveRun=>{const child=spawn(command,clientArgs,{stdio:['ignore','pipe','pipe'],env:client==='python'?{PATH:process.env.PATH,PYTHONNOUSERSITE:'1',PYTHONDONTWRITEBYTECODE:'1',TMPDIR:opts.out,NO_PROXY:'127.0.0.1,localhost',no_proxy:'127.0.0.1,localhost'}:{...process.env,TMPDIR:opts.out,HTTP_PROXY:'',HTTPS_PROXY:'',ALL_PROXY:'',http_proxy:'',https_proxy:'',all_proxy:''}});let stdout='',stderr='';child.stdout.on('data',x=>stdout+=x);child.stderr.on('data',x=>stderr+=x);child.on('error',error=>stderr+=String(error));child.on('close',(code,signal)=>resolveRun({client,code,signal,stdout,stderr,...(client==='js'?{sdk:selectedJsSdk}:{})}));});runs.push(result);writeFileSync(resolve(opts.out,`${client}-runner.log`),result.stdout+result.stderr);writeFileSync(resolve(opts.out,'matrix-results.json'),JSON.stringify({source:SOURCE,serial:true,runs},null,2)+'\n');console.log(JSON.stringify({client,code:result.code}));}
if(runs.some(run=>run.code!==0))process.exitCode=1;
