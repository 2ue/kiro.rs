import assert from 'node:assert/strict';
export function disabledKeepalive(evidence,wire,terminalUsage) {
 assert(evidence.events.some(event=>event.frameKind==='comment'),'No real upstream comment frame');
 assert(wire.length>0,'No downstream wire capture');
 assert(!wire.split(/\r?\n/).some(line=>line.startsWith(':')),'DISABLED_KEEPALIVE_LEAK: downstream comment received');
 assert(terminalUsage&&terminalUsage.input>0&&terminalUsage.output>0,'No terminal SDK/CLI usage after disabled keepalive');
 return {keepalivePolicy:'disabled',upstreamCommentObserved:true,downstreamCommentObserved:false,terminalUsage};
}
