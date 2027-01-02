import {randomUUID} from 'node:crypto';

// Which agents wait for a person, in the workspaces of the listed projects only.
// Three questions to Orca, all read only: project.list, workspace.list and, for
// each allowed workspace, agents.list. Chat titles, task titles and session IDs
// in the answers stay in this file: only the fields named in `entry` leave it.
const slash=p=>String(p??'').replaceAll('\\','/').replace(/\/+$/,'').toLowerCase();
const plain=(s,n)=>String(s??'').replace(/\p{Default_Ignorable_Code_Point}/gu,'').replace(/[\s\p{C}]+/gu,' ').trim().slice(0,n);
// The list of projects already keeps other chats out. This is a second lock, for
// Orca's bots and for the names under "hide" in sources.json. It reads a name as
// a person would: without invisible characters, accents, spacing and punctuation,
// and with look-alike letters as the letters they look like.
const TWINS={а:'a',α:'a',ɑ:'a',4:'a',с:'c',ϲ:'c',ԁ:'d',е:'e',ҽ:'e',3:'e',ɡ:'g',г:'r',һ:'h',і:'i',ι:'i',ı:'i',1:'i',l:'i','|':'i',ӏ:'i',ј:'j',к:'k',κ:'k',ո:'n',о:'o',ο:'o',օ:'o',0:'o',р:'p',ρ:'p',ѕ:'s',5:'s',т:'t',τ:'t',7:'t',υ:'u',ս:'u',ν:'v',ѵ:'v',ԝ:'w',х:'x',χ:'x',у:'y',γ:'y'};
export const fold=v=>[...String(v??'').normalize('NFKD').toLowerCase().replace(/[\p{M}\p{Default_Ignorable_Code_Point}]/gu,'')].map(c=>TWINS[c]??c).join('').replace(/[^\p{L}\p{N}]/gu,'');
export const hidden=(hide,...values)=>values.some(v=>hide.some(name=>fold(v).includes(fold(name)))||/\/\.orca\/bots(\/|$)/.test(slash(v)));
const local=x=>(x.hostId??'local')==='local';
// Letter case means nothing in a UUID. Any other kind of ID is compared as it is.
const session=id=>/^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(id??'')?id.toLowerCase():id;

const HOLD=9000;     // a reading is used again for this long
const SLOW=1500;     // the ledger does not wait longer than this for Orca
const KEEP=60000;    // an older reading is not given out at all
const GIVE_UP=30000; // a reading that takes this long is started again
const MOST=100;      // workspaces in one reading, for Orca's limit of 200 calls in 10 s
const REFUSED=['capability_denied','consent_required','unknown_method','not_permitted'];

export function watchAgents(host,ask,mayOpen=true) {
  let last=null,flight=null,refused=false;
  const refs=new Map(); // ref -> what its button opens
  // Without the permission to open things there is no button.
  const canOpen=()=>mayOpen&&!refused&&['workspace.open','terminal.focus'].every(m=>host.has?.(m)??true);
  async function look(roots,hide) {
    // Read anew each time, so a workspace that moved to another project goes with it.
    const [known,all]=await Promise.all([host.call('project.list'),host.call('workspace.list')]);
    const index=new Map();
    for(const p of known.projects) {
      const i=roots.findIndex(root=>slash(root)===slash(p.path));
      if(i>=0&&local(p))index.set(p.id,i);
    }
    const places=all.workspaces.filter(w=>w.kind==='worktree'&&local(w)&&index.has(w.projectId)&&!hidden(hide,w.name,w.path,w.branch));
    const todo=places.slice(0,MOST).map(w=>({id:w.id,name:plain(w.name,60)||'Unnamed workspace',project:index.get(w.projectId)}));
    const found=[];
    let partial=!!(known.truncated||all.truncated);
    await Promise.all(Array.from({length:4},async()=>{
      for(let w;(w=todo.shift());) {
        let agents;
        try{({agents}=await host.call('agents.list',{workspaceId:w.id}))}catch(e){
          if(REFUSED.includes(e?.code))throw e;
          partial=true;continue;
        }
        for(const a of agents)if((a.state==='waiting'||a.state==='blocked')&&!hidden(hide,a.title,a.agent,a.task?.title))found.push([w,a]);
      }
    }));
    return {found,partial,skipped:Math.max(0,places.length-MOST)};
  }
  function begin(roots,hide,key) {
    const mine={key,at:Date.now()};
    flight=mine;
    mine.done=look(roots,hide).then(({found,...rest})=>{
      if(flight!==mine)return;
      const now=new Map(),entries=found.map(([w,a])=>{
        // The same wait keeps its ref, so a redraw keeps the focus on its button.
        const same=[w.id,a.sessionId,a.terminalId,a.agent,a.stateStartedAt].join('\n');
        const ref=[...refs].find(([,r])=>r.same===same)?.[0]??randomUUID();
        now.set(ref,{same,workspaceId:w.id,terminalId:a.terminalId});
        return {project:w.project,session:session(a.sessionId),terminal:!!a.terminalId,
          entry:{ref,agent:plain(a.agent,24)||'agent',since:Math.floor(a.stateStartedAt/1000),workspace:w.name}};
      }).sort((a,b)=>a.entry.since-b.entry.since);
      refs.clear();for(const [ref,r] of now)refs.set(ref,r);
      // Its age counts from the moment it began.
      last={key,at:mine.at,entries,...rest};flight=null;
    },e=>{if(flight===mine){forget();flight=null}throw e});
    mine.done.catch(()=>{});
    return mine;
  }
  const forget=()=>{last=null;refs.clear()};
  return {
    // For the project on screen, plus a number for each listed project. `boot`
    // is the run of the service that gave the page its project numbers.
    async read(index,boot) {
      try{
        const service=await ask('/projects'),{projects,hide}=service,roots=projects.map(p=>p.root),key=JSON.stringify([roots,hide]);
        // A service that does not say what to hide: show nothing.
        if(!Array.isArray(hide))throw Error('No hide list');
        if(service.boot!==boot)return {pending:true};
        // Another list of projects or of names to hide: nothing read for the old one is used.
        if(last&&last.key!==key)forget();
        if(!last||Date.now()-last.at>HOLD){
          const mine=flight?.key===key&&Date.now()-flight.at<GIVE_UP?flight:begin(roots,hide,key);
          let timer;
          const late=new Promise(done=>{timer=setTimeout(done,SLOW)});
          await Promise.race([mine.done,late]).finally(()=>clearTimeout(timer));
        }
        if(last?.key!==key||Date.now()-last.at>KEEP)return {pending:true};
        const button=canOpen();
        return {at:last.at,partial:last.partial,skipped:last.skipped,counts:projects.map((_,i)=>last.entries.filter(e=>e.project===i).length),
          list:last.entries.filter(e=>e.project===index).map(e=>({...e.entry,
            // Only an ID that workctl's own record holds now ties an agent to a task.
            tasks:e.session?projects[index].links.find(([id])=>id===e.session)?.[1]??[]:[],
            opens:!button?'':e.terminal?'terminal':'workspace'}))};
      }catch{forget();return {unavailable:true}}
    },
    // Opens only what the last reading showed. The page can name nothing else.
    async open(ref) {
      const to=refs.get(ref);
      if(!to||!canOpen())return {opened:false};
      try{
        if(to.terminalId)return {opened:(await host.call('terminal.focus',{terminalId:to.terminalId})).focused===true};
        return {opened:(await host.call('workspace.open',{workspaceId:to.workspaceId})).opened===true};
      }catch(e){
        if(REFUSED.includes(e?.code))refused=true;
        return {opened:false};
      }
    }
  };
}
