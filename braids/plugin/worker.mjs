import {call,commandFor,service} from './client.mjs';
import {watchAgents} from './waiting.mjs';
import {readFileSync} from 'node:fs';

// A build that does not ask for this permission draws no button.
const {capabilities}=JSON.parse(readFileSync(new URL('orca-plugin.json',import.meta.url),'utf8'));
const mayOpen=capabilities.some(c=>c.kind==='workspace:write');

// The frame cannot access network resources. No caller-controlled paths,
// hosts, commands, workspaces or file contents cross this bridge.
export async function fetchSnapshot({index,revision}={},signal,to=service) {
  if(!Number.isInteger(index)||index<0||index>9||typeof revision!=='string'||
      !/^(?:[0-9a-f]{64}|offline)?$/.test(revision))throw Error('Invalid selection');
  const data=await call('/snapshot/'+index,{headers:{'If-None-Match':revision},signal,to});
  if(data.index!==index||!Array.isArray(data.names))throw Error('Service unavailable');
  return data;
}
export default function activate(orca,to=service) {
  const agents=watchAgents(orca.host,path=>call(path,{to}),mayOpen);
  orca.panels.handle('braids.snapshot',async(args,{signal})=>{
    let data;
    try{data=await fetchSnapshot(args,signal,to)}catch(e){
      if(!e.why)throw e;
      return {down:{why:e.why,command:commandFor(to)}};
    }
    const {boot,...shown}=data;
    return {...shown,agents:await agents.read(data.index,boot)};
  });
  // The page names a waiting agent it was shown. The worker knows what that opens.
  orca.panels.handle('braids.open',async args=>{
    if(typeof args?.ref!=='string')throw Error('Invalid selection');
    return agents.open(args.ref);
  });
}
