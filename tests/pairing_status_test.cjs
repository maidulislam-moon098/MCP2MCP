// Regression: setup pauses dashboard rendering, but must still show live peer state.
const {readFileSync}=require('node:fs');
const vm=require('node:vm');
const assert=require('node:assert/strict');
const source=readFileSync('desktop/ui/setup.js','utf8').replace(/boot\(\);\s*$/, 'globalThis.check=refreshPairingStatus;');
const nodes={'#pair-live-status':{textContent:''},'#connection':{textContent:'Disconnected',className:'dot'}};
let devices=[{name:'Linux',connected:true}],fail=false;
const ctx={$:s=>nodes[s],rpc:async c=>{if(fail)throw Error('service stopped');return c.op==='status'?{name:'Mac'}:devices;}};
vm.runInNewContext(source,ctx);
(async()=>{
 await ctx.check();assert.match(nodes['#pair-live-status'].textContent,/Connected to Linux/);assert.equal(nodes['#connection'].className,'dot online');
 devices=[{name:'Linux',connected:false}];await ctx.check();assert.match(nodes['#pair-live-status'].textContent,/Waiting/);
 fail=true;await ctx.check();assert.equal(nodes['#connection'].textContent,'Local service unavailable');
 console.log('PASS: pairing page shows live connection, pending pairing and service failure');
})().catch(e=>{console.error(e);process.exitCode=1;});
