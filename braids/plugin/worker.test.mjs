import test from 'node:test';
import assert from 'node:assert/strict';
import activate,{fetchSnapshot} from './worker.mjs';
import {accepts,sign} from './client.mjs';

test('registers one read and one open operation, nothing else',async()=>{
  const methods=[];
  activate({host:{call(){throw Error('called too early')}},panels:{handle:(method,handler)=>methods.push([method,handler])}});
  assert.deepEqual(methods.map(([m])=>m),['braids.snapshot','braids.open']);
  for(const args of [undefined,{},{ref:1},{ref:['x']}])await assert.rejects(methods[1][1](args),/Invalid/);
  assert.deepEqual(await methods[1][1]({ref:'C:/x',workspaceId:'w1'}),{opened:false},'an unknown ref opens nothing');
  await assert.rejects(methods[0][1]({index:'0',revision:''},{}),/Invalid/);
});
test('no caller-selected commands or paths',async()=>{
  for(const index of [-1,1.2,'../../',10,null,'1?path=','file:']){
    await assert.rejects(fetchSnapshot({index,revision:''}),/Invalid/);
  }
  await assert.rejects(fetchSnapshot({index:1,revision:'a\r\nX-other:1'}),/Invalid/);
});
test('a signature is bound to its key, path and time',()=>{
  const key='a'.repeat(64),{header,nonce}=sign(key,'/snapshot/0');
  assert.equal(accepts(key,'/snapshot/0',header),nonce);
  assert.equal(accepts(key,'/stop',header),null);
  assert.equal(accepts('b'.repeat(64),'/snapshot/0',header),null);
  assert.equal(accepts(key,'/snapshot/0',sign(key,'/snapshot/0',Date.now()-31000).header),null);
  for(const bad of [undefined,'read',key,'..',header+'0'])assert.equal(accepts(key,'/snapshot/0',bad),null);
});
