// Unfinished components use real links only. Completed roots provide context for short branches.
function model(tasks,now) {
  const byId=new Map(tasks.map(t=>[t.id,t]));
  for(const t of tasks){
    t.next=[];t.children=[];t.wait=t.deps.filter(id=>byId.get(id)?.state!=='done');
    t.active=t.expires>now;t.late=t.expires!=null&&!t.active;
    t.status=t.active?(t.review?'Review claimed':'Claimed'):t.late?(t.review?'Review expired':'Expired'):
      t.state==='done'?'Done':t.state==='in_review'?'In review':t.state==='blocked'?'Blocked':
      t.wait.length?'Waiting':t.conflicts.length?'Conflict':t.state==='ready'?'Ready':t.state;
  }
  for(const t of tasks){
    for(const id of t.deps)byId.get(id)?.next.push(t.id);
    if(t.parent)byId.get(t.parent)?.children.push(t.id);
  }
  const related=t=>[...t.deps,...t.next,...t.children,...(t.parent?[t.parent]:[])];
  const open=new Set(tasks.filter(t=>t.state!=='done').map(t=>t.id));
  const pending=new Set(tasks.filter(t=>open.has(t.id)).map(t=>t.id)),branches=[];
  for(const id of pending){
    const part=[id];pending.delete(id);
    for(const item of part){
      const t=byId.get(item);
      if(!t)continue;
      for(const adj of related(t))if(pending.delete(adj))part.push(adj);
      if(!t.wait.length&&t.deps.length===1)for(const d of t.deps){
        for(const peer of byId.get(d)?.next||[]){
          if(byId.get(peer).deps.length===1&&!byId.get(peer).wait.length&&pending.delete(peer))part.push(peer);
        }
      }
    }
    const branch=part.map(k=>byId.get(k));
    // Show a completed baseline when the whole branch has no unfinished
    // prerequisites at its roots. Do not join unrelated open chains through history.
    const base=new Set(branch.flatMap(t=>t.deps));
    for(const k of base)if(byId.get(k)?.state==='done')branch.push(byId.get(k));
    branches.push(branch);
  }
  const score=part=>Number(part.some(t=>t.active))*1e6+part.filter(t=>t.state!=='done').length*1000+part.length;
  branches.sort((a,b)=>score(b)-score(a));
  return {byId,branches,related};
}
function layout({byId,branches,related},focus,small=false){
  let part=branches.find(p=>p.some(t=>t.id===focus)) || (!byId.has(focus)&&branches[0]);
  const seed=byId.get(focus)||part?.find(t=>t.active)||part?.[0]||byId.values().next().value;
  if(!seed)return null;
  const slim=small&&part?.length>7&&seed.state!=='done'&&part.filter(t=>t.state!=='done').length>4;
  const domain=part?new Set(part.filter(t=>!slim||t.state!=='done').map(t=>t.id)):null;
  const queue=[seed],seen=new Set([seed.id]);
  for(const t of queue){
    for(const id of related(t)){
      if(!seen.has(id)&&byId.has(id)&&(!domain||domain.has(id))) {
        queue.push(byId.get(id));seen.add(id);
      }
    }
    if(queue.length>70)break;
  }
  const tasks=queue.slice(0,70), included=new Set(tasks.map(t=>t.id));
  // Bundle siblings only if they have identical incoming and outgoing
  // dependencies, channel, and parent. Never contract an internal edge. A task
  // that needs a person stands alone, so its box has room for the words.
  const grouped=new Map(),nodes=[],nodeFor=new Map();
  for(const t of tasks){
    const key=JSON.stringify([t.segment,t.parent,t.deps.slice().sort(),t.next.slice().sort(),t.children.length||t.question||t.waits?.length?t.id:null]);
    let node=grouped.get(key);
    if(!node || node.list.length===4 || !(t.deps.length||t.next.length||t.parent)) {
      node={list:[],level:0,in:new Set(),out:new Set(),id:nodes.length};
      grouped.set(key,node);nodes.push(node);
    }
    node.list.push(t);nodeFor.set(t.id,node);
  }
  const edges=[];
  for(const t of tasks){
    for(const [from,to,kind] of [...t.deps.map(id=>[id,t.id,'dep']),...(t.parent?[[t.id,t.parent,'parent']]:[])]){
      if(!included.has(from)||!included.has(to))continue;
      const a=nodeFor.get(from),b=nodeFor.get(to);
      if(!edges.some(e=>e.a===a&&e.b===b&&e.kind===kind)) edges.push({a,b,kind});
      a.out.add(b);b.in.add(a);
    }
  }
  const order=nodes.filter(n=>!n.in.size);
  for(const n of nodes)n.left=n.in.size;
  for(const n of order)for(const out of n.out){
    out.level=Math.max(out.level,n.level+1);
    if(--out.left===0)order.push(out);
  }
  const cycle=order.length<nodes.length;
  // A cyclic region has no topological order. Place it separately and mark
  // backward links; the detail list always carries exact directed pairs.
  const rest=nodes.filter(n=>n.left);
  for(const n of rest)n.level=order.length+rest.indexOf(n);
  // Keep independent prerequisites directly beneath their first consumer.
  for(const n of [...order].reverse())if(n.out.size&&!n.in.size)n.level=Math.min(...[...n.out].map(x=>x.level))-1;
  const levels=Math.max(...nodes.map(n=>n.level))+1;
  const rows=Array.from({length:levels},()=>[]);
  for(const n of nodes){
    n.active=n.list.filter(t=>t.active);
    n.width=Math.max(n.list[0].question||n.list[0].waits?.length?(small?172:190):small?(n.list[0].id.length>=10||n.list[0].status.length>10?150:126):168,38+46*n.list.length);
    rows[n.level].push(n);
  }
  let width=small?322:560;
  const gap=small?16:52,step=levels<=4?166:nodes.some(n=>n.active.length)?130:small?81:108;
  const height=(levels-1)*step+(nodes.some(n=>n.active.length)?174:small?102:129);
  for(const row of rows){
    row.sort((a,b)=>a.list[0].id.localeCompare(b.list[0].id,undefined,{numeric:true}));
    row.w=row.reduce((sum,n)=>sum+n.width+gap,0)-gap;
    width=Math.max(width,row.w+(small?24:72));
  }
  for(const row of rows){
    let x=(width-row.w)/2;
    for(const n of row){
      n.x=x+n.width/2;n.y=height-(small?49:60)-step*n.level;x+=n.width+gap;
    }
  }
  return {nodes,edges,width,height,cycle,seed:seed.id,size:tasks.length,truncated:queue.length>tasks.length};
}
if(typeof module!=='undefined')module.exports={model,layout};
