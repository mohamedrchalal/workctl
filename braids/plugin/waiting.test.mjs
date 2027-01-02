import test from 'node:test';
import assert from 'node:assert/strict';
import {fold,hidden,watchAgents} from './waiting.mjs';

const ID='0f8fad5b-d9cb-469f-a165-70867728950e',since=1798700000000;
const agent=(o={})=>({terminalId:null,title:'SECRET chat title',agent:'claude',state:'waiting',stateStartedAt:since,sessionId:'s-1',task:{title:'SECRET task title'},...o});
// A stand-in for Orca with the answers its documentation describes.
function orca(change={}){
  const calls=[],at={
    projects:[{id:'p1',name:'Shop',path:'C:\\Work\\Shop'},{id:'p2',name:'Site',path:'C:/work/site'},{id:'p9',name:'SECRET family',path:'C:/private/family'}],
    workspaces:[
      {id:'w1',kind:'worktree',name:'cart',projectId:'p1',path:'C:/work/shop',branch:'main',hostId:'local'},
      {id:'w2',kind:'worktree',name:'front',projectId:'p2',path:'C:/work/site',branch:'main'},
      {id:'w3',kind:'worktree',name:'Companion desk',projectId:'p1',path:'C:/work/desk',branch:'x'},
      {id:'w4',kind:'folder',name:'SECRET folder',projectId:null,path:'C:/Users/x/.orca/bots/keeper',branch:null},
      {id:'w5',kind:'worktree',name:'SECRET family',projectId:'p9',path:'C:/private/family',branch:'main'},
      {id:'w6',kind:'worktree',name:'far away',projectId:'p1',path:'/srv/shop',branch:'main',hostId:'ssh:box'},
      {id:'w7',kind:'worktree',name:'helper',projectId:'p1',path:'C:/Users/x/.orca/bots/helper/wt',branch:'main'}],
    agents:{w1:[agent()],w2:[],w3:[agent()],w4:[agent()],w5:[agent()],w6:[agent()],w7:[agent()]},...change};
  return {calls,at,host:{async call(method,params){
    calls.push([method,params]);
    if(at.fail?.(method,params))throw Object.assign(Error('SECRET reason'),{code:at.code});
    if(method==='project.list')return {projects:at.projects,truncated:false};
    if(method==='workspace.list')return {workspaces:at.workspaces,truncated:!!at.truncated};
    if(method==='agents.list')return {agents:at.agents[params.workspaceId]};
    if(method==='workspace.open')return {opened:true};
    if(method==='terminal.focus')return {focused:true};
    throw Error('Not allowed: '+method);
  }}};
}
const HIDE=['Companion'];
const service=(links=[],hide=HIDE)=>async path=>{assert.equal(path,'/projects');return {hide,projects:[{root:'C:/work/shop',links},{root:'C:\\work\\site',links:[]}]}};
const watch=(o,links)=>watchAgents(o.host,service(links));
// What a reading says apart from its time.
const said=({at,...r})=>{assert.ok(Math.abs(Date.now()-at)<2000);return r};
// Moves the clock, not the timers.
const later=(t,ms)=>{const now=Date.now;t.after(()=>{Date.now=now});let by=0;Date.now=()=>now()+by;return ms=>{by+=ms}};

test('private text, hidden names and unlisted projects never appear, not even as a number',async()=>{
  const o=orca(),w=watch(o),seen=await w.read(0);
  assert.deepEqual(said(seen),{list:[{ref:seen.list[0].ref,agent:'claude',since:since/1000,workspace:'cart',tasks:[],opens:'workspace'}],counts:[1,0],partial:false,skipped:0});
  assert.doesNotMatch(JSON.stringify([seen,await w.read(1)]),/SECRET|companion|family|s-1/i);
  // Their agents are not even asked for.
  assert.deepEqual(o.calls.filter(([m])=>m==='agents.list').map(([,p])=>p.workspaceId).sort(),['w1','w2']);
  const named=orca();named.at.agents.w1=[agent({title:'Companion: SECRET'}),agent({agent:'companion'})];
  assert.deepEqual(said(await watch(named).read(0)),{list:[],counts:[0,0],partial:false,skipped:0});
});
test('a disguised hidden name is dropped too, from the list and the counts',async()=>{
  const names=['Com\u200bpanion','com\u202epanion','com\u00adpanion','COMPANIÓN','Com\u0327panion','Ｃｏｍｐａｎｉｏｎ','C o m p a n i o n','c-o-m-p-a-n-i-o-n','c_o.m·p a n i o n','𝐂𝐨𝐦𝐩𝐚𝐧𝐢𝐨𝐧','com\u115fpanion','Соmраnіоn','c0mp4n1on','My Companion 2'];
  for(const name of names)for(const at of ['name','branch','title','agent']){
    const o=orca();
    if(at==='name'||at==='branch')o.at.workspaces[0][at]=name;else o.at.agents.w1=[agent({[at]:name})];
    const r=await watch(o).read(0);
    assert.deepEqual([r.list,r.counts],[[],[0,0]],at+' '+JSON.stringify(name));
  }
  assert.ok(hidden([],'C:\\Users\\x\\.ORCA\\Bots\\helper'),'bots are hidden without any list');
  for(const name of ['cart','company','compare','Zürich 日本','main'])assert.equal(hidden(HIDE,name),false,name);
  // The list itself is read the same way, and every look-alike is found.
  assert.ok(hidden(['C O M P A N I O N'],'companion'));assert.equal(fold('аαɑ4 ԁ 5ѕ 7т'),'aaaadsstt');
  const o=orca();o.at.workspaces[0].name='ca\u200brt\u202e  two';
  assert.equal((await watch(o).read(0)).list[0].workspace,'cart two');
});
test('an ended wait, a moved workspace and a project taken off the list are gone at the next reading',async t=>{
  const go=later(t),o=orca();
  let list=[{root:'C:/work/shop',links:[]},{root:'C:/work/site',links:[]}],boot='b1';
  const w=watchAgents(o.host,async()=>({boot,hide:HIDE,projects:list}));
  const get=async i=>{const r=await w.read(i,boot);return r.list?[r.list.map(a=>a.workspace),r.counts]:r};
  assert.deepEqual(await get(0),[['cart'],[1,0]]);
  o.at.workspaces[0].projectId='p2';go(9500);
  assert.deepEqual([await get(0),await get(1)],[[[],[0,1]],[['cart'],[0,1]]],'it moved with its workspace');
  o.at.workspaces[0].projectId='p9';go(9500);
  assert.deepEqual(await get(1),[[],[0,0]],'it moved out of the list');
  o.at.workspaces[0].projectId='p1';go(9500);
  assert.deepEqual(await get(0),[['cart'],[1,0]]);
  // Shop goes. Site is now project 0, and must not get the agent of Shop, not even once.
  list=[list[1]];boot='b2';
  assert.deepEqual(await get(0),[[],[0]]);
  assert.deepEqual(await w.read(0,'b1'),{pending:true},'numbers from the old list mean nothing');
  list=[{root:'C:/work/shop',links:[]}];boot='b3';
  assert.deepEqual(await get(0),[['cart'],[1]]);
  o.at.agents.w1=[];go(9500);
  assert.deepEqual(await get(0),[[],[0]]);
});
test('a late reading keeps the time it was made, and is not given out after a minute',async t=>{
  const go=later(t),o=orca(),w=watch(o),first=await w.read(0);
  const answer=o.host.call;o.host.call=()=>new Promise(()=>{});
  go(20000);const late=await w.read(0);
  assert.equal(late.at,first.at);assert.equal(late.list.length,1);
  go(41000);assert.deepEqual(await w.read(0),{pending:true});
  // The one that hangs is given up, and a new one is tried.
  o.host.call=answer;go(31000);
  assert.equal((await w.read(0)).list.length,1);
});
test('more than 100 workspaces: the page hears how many were left out, private ones never counted',async()=>{
  const o=orca(),many=(n,name,extra)=>Array.from({length:n},(_,i)=>({id:name+i,kind:'worktree',name:name+i,projectId:'p1',path:'C:/x/'+name+i,...extra}));
  o.at.workspaces=[...many(5,'Companion '),...many(103,'w'),...many(4,'z',{projectId:'p9'})];
  o.at.agents=Object.fromEntries(o.at.workspaces.map(w=>[w.id,[]]));
  const r=await watch(o).read(0);
  assert.equal(r.skipped,3);assert.equal(o.calls.filter(([m])=>m==='agents.list').length,100);
  o.at.workspaces=many(100,'w');
  assert.equal((await watch(o).read(0)).skipped,0);
});
test('no button without the permission to open things',async()=>{
  const opens=async w=>(await w.read(0)).list[0].opens,o=orca();
  assert.equal(await opens(watchAgents(o.host,service(),false)),'','a build that does not ask for it');
  o.host.has=m=>m!=='workspace.open';assert.equal(await opens(watch(o)),'','an Orca that does not offer it');
  const no=orca({fail:m=>m==='workspace.open',code:'capability_denied'}),w=watch(no),[a]=(await w.read(0)).list;
  assert.deepEqual(await w.open(a.ref),{opened:false});
  assert.equal(await opens(w),'','a refusal takes the button away');
  const n=no.calls.length;await w.open(a.ref);assert.equal(no.calls.length,n);
});
test('only agents that need a person are listed, oldest first',async()=>{
  const o=orca();
  o.at.agents.w1=[agent({state:'working'}),agent({state:'done'}),agent({state:'blocked',agent:'codex',stateStartedAt:since+5000}),agent()];
  assert.deepEqual((await watch(o).read(0)).list.map(a=>a.agent),['claude','codex']);
});
test('a task is named only for the exact recorded session, in the same project',async()=>{
  const at=async(session,links,where='w1')=>{const o=orca();o.at.agents={...o.at.agents,w1:[],[where]:[agent({sessionId:session,title:'A',agent:'A'})]};return (await watch(o,links).read(where==='w1'?0:1)).list[0].tasks};
  assert.deepEqual(await at(ID,[[ID,['A']]]),['A']);
  assert.deepEqual(await at(ID.toUpperCase(),[[ID,['A']]]),['A'],'letter case means nothing in a UUID');
  assert.deepEqual(await at('ses_AbC',[['ses_abc',['A']]]),[],'but it may in another kind of ID');
  assert.deepEqual(await at(ID.replace('0f','0e'),[[ID,['A']]]),[]);
  assert.deepEqual(await at(null,[[ID,['A']]]),[]);
  assert.deepEqual(await at(ID,[]),[],'a matching name is not a link');
  assert.deepEqual(await at(ID,[[ID,['A']]],'w2'),[],'not across projects');
});
test('the button opens what it says, and only what was shown',async()=>{
  const o=orca();o.at.agents.w2=[agent({terminalId:'t1'})];
  const w=watch(o),[chat]=(await w.read(0)).list,[term]=(await w.read(1)).list;
  assert.deepEqual([chat.opens,term.opens],['workspace','terminal']);
  assert.deepEqual(await w.open(chat.ref),{opened:true});assert.deepEqual(o.calls.at(-1),['workspace.open',{workspaceId:'w1'}]);
  assert.deepEqual(await w.open(term.ref),{opened:true});assert.deepEqual(o.calls.at(-1),['terminal.focus',{terminalId:'t1'}]);
  const before=o.calls.length;
  for(const ref of ['w1','w4','',undefined])assert.deepEqual(await w.open(ref),{opened:false});
  assert.equal(o.calls.length,before);
  // Everything it can ever ask of Orca.
  assert.deepEqual([...new Set(o.calls.map(([m])=>m))].sort(),['agents.list','project.list','terminal.focus','workspace.list','workspace.open']);
});
test('when Orca cannot be read the page is told so, never "none"',async()=>{
  assert.deepEqual(await watch(orca({fail:m=>m==='workspace.list'})).read(0),{unavailable:true});
  assert.deepEqual(await watch(orca({fail:m=>m==='agents.list',code:'capability_denied'})).read(0),{unavailable:true});
  const some=await watch(orca({fail:(m,p)=>p?.workspaceId==='w2'})).read(0);
  assert.equal(some.partial,true);assert.equal(some.list.length,1);
  assert.equal((await watch(orca({truncated:true})).read(0)).partial,true);
  const slow=orca();slow.host.call=()=>new Promise(()=>{});
  assert.deepEqual(await watch(slow).read(0),{pending:true});
});
test('Orca is asked at most every nine seconds, however often the page asks',async()=>{
  const o=orca(),w=watch(o);
  await Promise.all([w.read(0),w.read(1),w.read(0)]);await w.read(0);
  assert.equal(o.calls.length,4);
});
test('the hide list is empty by default, holds from the next reading, and its absence shows nothing',async()=>{
  const o=orca();let hide=[];
  const w=watchAgents(o.host,path=>service([],hide)(path));
  assert.deepEqual((await w.read(0)).list.map(a=>a.workspace),['cart','Companion desk']);
  hide=['desk'];
  assert.deepEqual((await w.read(0)).list.map(a=>a.workspace),['cart'],'not one more reading with the old list');
  assert.deepEqual(await watchAgents(o.host,async()=>({projects:[{root:'C:/work/shop',links:[]}]})).read(0),{unavailable:true});
});
