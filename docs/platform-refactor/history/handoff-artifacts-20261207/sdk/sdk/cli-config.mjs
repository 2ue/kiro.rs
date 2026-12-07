export function localCliSettings(model) {
 return {general:{enableAutoUpdate:false,enableAutoUpdateNotification:false,checkpointing:{enabled:false}},advanced:{autoConfigureMemory:false},telemetry:{enabled:false,logPrompts:false,useCollector:false},privacy:{usageStatisticsEnabled:false},security:{auth:{selectedType:'gemini-api-key'},folderTrust:{enabled:false}},tools:{core:['list_directory','read_file'],allowed:['list_directory','read_file'],useRipgrep:false},mcpServers:{},hooks:{},model:{name:model,maxSessionTurns:6}};
}
export function localFetchKind(value) {
 const url=new URL(value);
 if(url.protocol==='data:')return 'embedded-data';
 if(url.protocol==='http:'&&['127.0.0.1','localhost','::1','[::1]'].includes(url.hostname))return 'local-http';
 return 'blocked';
}
