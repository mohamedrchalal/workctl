const $=(s,el=document)=>el.querySelector(s),all=(s,el=document)=>Array.from(el.querySelectorAll(s))
const many=(n,f)=>Array.from({length:n},(_,i)=>f(i)).join(''),clamp=(v,a,b)=>Math.max(a,Math.min(b,v)),mix=(a,b,y)=>a+(b-a)*y
const esc=s=>String(s).replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('>','&gt;').replaceAll('"','&quot;').replaceAll("'",'&#39;')
const icons={
 plus:'M5 12h14M12 5v14',minus:'M5 12h14',
 tree:'M12 8V4m0 4a2 2 0 1 0 0-4 2 2 0 0 0 0 4Zm0 0v4m-8 4v-2q0-2 2-2h12q2 0 2 2v2m-8-4v4M2 16h4v4H2zm8 0h4v4h-4zm8 0h4v4h-4z',
 braid:'M3 3c0 5 13 12 13 18M10 3c0 4 11 13 11 18M21 3C21 9 8 15 8 21M15 3C15 8 3 13 3 21',
 menu:'M3 6h18M3 12h18M3 18h18',
 hash:'M10 3 6 21M18 3l-4 18M4 9h17M3 15h17',
 reset:'M4 12a8 8 0 1 1 3 6M4 5v7h7',
 chat:'M5 4h14q2 0 2 2v9q0 2-2 2h-8l-6 4 1-4H5q-2 0-2-2V6q0-2 2-2Zm3 5h8m-8 4h5',
 done:'M4 12l5 5L20 6',
 accept:'M3 12a9 9 0 1 1 18 0 9 9 0 1 1-18 0Zm5 0 3 3 5-6',
 ring:'M4 12a8 8 0 1 0 16 0 8 8 0 0 0-16 0Z',
 lock:'M5 10h14v11H5V10Zm3 0V7a4 4 0 0 1 8 0v3m-4 4v3',
 down:'M6 9l6 6 6-6',
 arrow:'M4 12h16m-6-6 6 6-6 6',back:'M21 12H3m6-6-6 6 6 6',
 cross:'M5 5l14 14M5 19 19 5',expand:'M4 10V4h6m4 0h6v6m0 4v6h-6m-4 0H4v-6',
 tasks:'m3 6 1.5 1.5L7 4.5M10 6h11M3 12l1.5 1.5L7 11m3 1h11M3 18l1.5 1.5L7 17m3 1h11',
 file:'M5 3h9l5 5v13H5V3Zm9 0v5h5m-6 5h3m-8 4h8m-8-4h1',
 clock:'M3 12a9 9 0 1 1 18 0 9 9 0 1 1-18 0Zm9-5v5l4 2',
 info:'M3 12a9 9 0 1 1 18 0 9 9 0 1 1-18 0ZM12 11v5m0-9v.3',
 orbit:'M6 12a6 6 0 1 0 12 0 6 6 0 1 0-12 0Zm-1-1C-5 24 27 7 20 6m-3 0 3-1 1 3',
}
const ic=(k,w=18,full=false)=>`<svg width="${w}" height="${w}" viewBox="0 0 24 24" stroke="currentColor" fill="${full?'currentColor':'none'}" stroke-width="${k==='braid'?2.2:1.75}" stroke-linejoin="round" stroke-linecap="round" aria-hidden="true"><path d="${icons[k]}"/></svg>`
const avatar=(name,size=26)=>{
 if(name===3)return `<span class="ava" style="--as:${size}px" aria-hidden="true"><svg viewBox="0 0 48 48"><circle cx="24" cy="24" r="24" fill="#89ecdc"/><g fill="#207d74"><ellipse cx="24" cy="27" rx="20" ry="15"/><circle cx="13" cy="16" r="9"/><circle cx="35" cy="16" r="9"/></g><ellipse cx="24" cy="32" rx="16" ry="9" fill="#d4f8e3"/><g fill="#f9fff2"><circle cx="13" cy="16" r="6"/><circle cx="35" cy="16" r="6"/></g><circle cx="13" cy="17" r="3"/><circle cx="35" cy="17" r="3"/><path d="M16 31q8 8 16 0" stroke="#11524e" stroke-width="2" fill="none" stroke-linecap="round"/></svg></span>`
 const fox=name===0,cat=name===1,rabbit=name===2
 const bg=fox?'#ffcc95':cat?'#9fc7ff':rabbit?'#c6baff':'#354765',fur=fox?'#c35832':cat?'#385c92':'#6955ab',mask=cat?'#d6edff':'#fff4db'
 const shape=fox?'<path d="M5 11 20 18Q25 16 30 18L43 10 42 25 45 35Q24 52 3 35L6 24Z"/><path fill="#7d3129" d="m8 15 8 6-7 3m31-9-8 6 7 4"/>':cat?'<path d="M6 10 18 18Q24 16 30 18L41 10 42 27C49 48 0 48 6 27Z"/><path d="M9 16 15 21l-6 3m29-8-6 5 6 3" fill="#ffbbb2"/>':'<rect x="10" width="10" height="27" y="2" rx="6" transform="rotate(-14 15 16)"/><rect x="28" width="10" y="2" height="27" rx="6" transform="rotate(14 32 16)"/><ellipse cx="24" cy="30" rx="19" ry="14"/><path d="m12 7 3 10M36 7l-3 10" stroke-width="3.8" stroke="#fdc1bd" stroke-linecap="round"/>'
 const face=fox?'M6 25Q14 25 24 32 33 24 42 25C45 45 4 45 6 25':cat?'M8 28Q12 18 24 27 36 18 40 28C43 45 5 45 8 28':'M8 30Q9 19 24 22 40 19 40 30C42 46 6 46 8 30'
 return `<span class="ava" style="--as:${size}px" aria-hidden="true"><svg viewBox="0 0 48 48"><circle cx="24" cy="24" r="24" fill="${bg}"/>${name==='You'?'<circle cx="24" cy="18" r="9" fill="#b4cbff"/><path d="M7 46q1-21 17-17 16-4 17 17" fill="#b4cbff"/>':`<g fill="${fur}">${shape}</g><path d="${face}" fill="${mask}"/><g fill="#182333"><ellipse cx="16" cy="29" rx="2.3" ry="2.8"/><ellipse cx="32" cy="29" rx="2.3" ry="2.8"/><path d="M21 33q3-1 6 0l-3 3z"/></g><path d="M13 34h2m18 0h2" stroke="#f8998a" stroke-linecap="round" stroke-width="2.8"/>`}</svg></span>`
}
const bt=(op,txt,cl='btn',x='',other='')=>`<button type="button" class="${cl}" data-op="${op}" data-x="${esc(x)}" ${other}>${txt}</button>`
const label=s=>`aria-label="${esc(s)}" title="${esc(s)}"`
const icon=(op,svg,title,x='',cl='icon',w=18)=>bt(op,ic(svg,w),cl,x,label(title))
function rope(ctx,start,stop,type,w,offset=0,dim=false,workers=[],ghost=false){
 const dx=stop.x-start.x,dy=stop.y-start.y
 const total=Math.hypot(dx,dy),len=clamp(total*.39,9,Math.abs(dy)*.69)
 w=Math.min(w,Math.max(3,total*.225))
 const sx=start.x,sy=start.y,ex=stop.x,ey=stop.y
 const bez=(u)=>{let e=1-u;return [sx+dx*u*u*(3-2*u),sy+dy*u*u*(3-2*u)-3*len*e*u*(e-u)]}
 let path=[],distances=[0],n0=122
 for(let j=0;j<=n0;j++){
  let pt=bez(j/n0);path.push(pt)
  if(j)distances.push(distances[j-1]+Math.hypot(pt[0]-path[j-1][0],pt[1]-path[j-1][1]))
 }
 let length=distances[n0],count=Math.max(30,Math.ceil(length/1.95)),center=[],p=0,PI=Math.PI
 for(let j=0;j<=count;j++){
  let d=j/count*length;while(p<n0-1&&distances[p+1]<d)p++
  const t=(d-distances[p])/(distances[p+1]-distances[p]||1),a=path[p],b=path[p+1]
  let x=mix(a[0],b[0],t),y=mix(a[1],b[1],t),f=Math.atan2(b[1]-a[1],b[0]-a[0])
  center.push([x,y,-Math.sin(f),Math.cos(f)])
 }
 const colors=type==='done'?[[59,219,169],[121,241,198],[36,158,147]]:type==='busy'?[[248,162,77],[255,210,135],[227,127,69]]:type==='ready'?[[110,164,230],[175,201,252],[106,147,238]]:[[81,102,146],[122,143,186],[63,85,128]]
 const rgb=(c,r)=>'rgb('+c.map(a=>Math.round(Math.min(255,a*r))).join(' ')+')'
 const turns=Math.max(.55,Math.round(length/(w*9.3)*2)*.5)
 let lanes=workers.map(q=>ink(q.agent).slice(1).match(/../g).map(x=>parseInt(x,16)))
 let n=lanes.length
 if(n===1)w*=.83
 if(n===2)w*=.94
 let knots=center.map(([x,y,m,ny],j)=>{
   const t=j/count,thick=w*(.72+.28*Math.sin(Math.PI*t))
   return lanes.map((c,k)=>{
    const f=offset+turns*2*PI*t+k*2*PI/n,off=n===1?0:Math.sin(f)*thick*.97
    return {x:x+m*off,y:y+ny*off,z:n===1?1:n===2?Math.cos(f):Math.sin(f*2),c,m,n:ny}
   })
 })
 ctx.save();ctx.lineCap='round';ctx.lineJoin='round';ctx.globalAlpha=(ghost?.64:1)*(dim?.62:1)
 ctx.beginPath();center.forEach(([x,y],i)=>i===0?ctx.moveTo(x,y):ctx.lineTo(x,y));ctx.strokeStyle='#0c111a';ctx.lineWidth=n>1?w*3.26:n===1?w*1.38:6;ctx.stroke()
 if(!n){
   const passed=type==='done'
   ctx.strokeStyle=passed?'#55c39e':'#63738e';ctx.lineWidth=passed?2.8:1.8
   if(!passed)ctx.setLineDash([4,5])
   ctx.stroke();ctx.setLineDash([])
 }
 // The three tresses take turns crossing above one another.
 function ribbon(k,a,b,top){
   if(b<=a)return
   let r=w*(top?.9:.87),c1=lanes[k]
   function strip(shift,width,col,cap){
     ctx.lineWidth=width;ctx.strokeStyle=col;ctx.lineCap=cap?'round':'butt';ctx.beginPath()
     for(let j=a;j<=b;j++){
       const q=knots[j][k],x=q.x+q.m*shift,y=q.y+q.n*shift
       if(j===a)ctx.moveTo(x,y);else ctx.lineTo(x,y)
     }
     ctx.stroke()
   }
   strip(0,r+1.75,'#09111d',false)
   strip(0,r,rgb(c1,top?.87:.58),true)
   strip(-r*.035,r*.72,rgb(c1,top?1:.76),true)
   strip(-r*.14,r*.22,rgb(c1,top?1.26:.94),true)
 }
 for(let k=0;k<n;k++)ribbon(k,0,count,false)
 for(let k=0;k<n;k++){
   let from=-1
   for(let i=0;i<=count;i++){
     if(knots[i][k].z>0&&from===-1)from=i
     if((knots[i][k].z<=0||i===count)&&from!==-1){
       ribbon(k,from,i,true)
       from=-1
     }
   }
 }
 if(length>74){
  const h=center[Math.round(count*(length>160?.55:.49))],u=Math.max(4,w*.6)
  ctx.translate(h[0],h[1]);ctx.rotate(Math.atan2(h[3],h[2]));ctx.beginPath();ctx.moveTo(-u,u*.56);ctx.lineTo(0,-u*.50);ctx.lineTo(u,u*.56);ctx.strokeStyle='#101728';ctx.lineWidth=4;ctx.stroke();ctx.strokeStyle=type==='idle'?'#dae4ff':'#f6fcff';ctx.lineWidth=1.7;ctx.stroke()
 }
 ctx.restore()
}

const colors=['#ffb971','#80c4ff','#bf9dff','#6ae3d5']
const face=name=>[...name].reduce((a,c)=>(a*31+c.codePointAt(0))%4,0)
const ink=name=>colors[face(name)]
const portrait=(name,size=26)=>name?avatar(face(name),size):ic('braid',size)
const stamp=n=>n?new Date(n*1000).toLocaleString(undefined,{month:'short',day:'numeric',year:'numeric',hour:'numeric',minute:'2-digit',second:'2-digit'}):'Time unavailable'
const time=n=>new Date(n).toLocaleTimeString(undefined,{hour:'numeric',minute:'2-digit',second:'2-digit'})
const done=list=>list.filter(t=>t.state==='done').length
const narrow=()=>matchMedia('(max-width:760px)').matches
const compact=()=>matchMedia('(max-width:1110px)').matches
const liveApi=window.orca?.plugin
let index=0,names=[],state=null,graph,treeData,groups=[],active=[],expired=[],questions=[],asks=[],asking=[],agents=null,drawnAge='now',down=null,misses=0,reached={}
let page='tree',context='',focus='',pick='',drawer=false,query='',limit=50,filter='All',byTask=false,channelLimit=32
let zoom=1,panX=0,panY=0,held=false,drag=null,suppress=false,disconnected=false,flight=0,timer,refreshing=false
const epoch=()=>Math.floor(Date.now()/1000)
const name=()=>names[index]||'workctl'
const title=s=>s.replaceAll('_',' ').replace(/^./,x=>x.toUpperCase())
const empty=s=>`<p class="empty">${esc(s)}</p>`
const status=t=>t.active?'busy':t.state==='done'?'done':t.late?'expired':t.state==='in_review'?'reviewed':'idle'
// The state itself stays "In review". The words stand beside the task's chat icon.
const ASK='Needs your answer'
const mark=(words=ASK)=>`<span class="ask">${words}</span>`
// An agent that Orca reports as waiting, tied to this task by a recorded session ID.
const AGENT='Agent waiting'
const says=t=>t.question?ASK:t.waits.length?AGENT:''
const footnote=(n,a)=>waiting(n,a).replace('your answer','<span class="keep">your answer</span>').replace(/\d+ agents? (is|are) waiting/,'<span class="keep">$&</span>')
const waiting=(n,a=0)=>[n?n===1?'1 task needs your answer':n+' tasks need your answer':'',a?a===1?'1 agent is waiting':a+' agents are waiting':''].filter(Boolean).join(' · ')
// How far the agents' reading can be trusted. Its time is when it began. After 15
// seconds it is called old and counts for nothing, after a minute it is gone.
const agentAge=()=>{const s=agents?.at?Date.now()-agents.at:0;return s>60000?'gone':s>15000?'old':'now'}
const agentsIn=i=>agentAge()==='now'&&agents?.counts?.[i]||0,needs=i=>(asking[i]||0)+agentsIn(i)
function symbol(t){
  return `<span class="jewel ${t.question&&!t.active?'asks':status(t)}" style="--strand:${ink(t.agent)}">${t.active?portrait(t.agent,25):t.question?ic('chat',16):t.late?ic('clock',17):t.state==='done'?ic('done',19):t.state==='in_review'?ic('file',16):t.wait.length?ic('lock',15):ic('ring',14)}</span>`
}
const latest=()=>state?.events[0]
const task=id=>graph.byId.get(id)
const projectLogo=i=>ic(state?.fixture?'tree':['tree','braid'][i]??'orbit',32)
function prepare(){
  graph=model(state.tasks,epoch())
  active=state.tasks.filter(t=>t.active)
  expired=state.tasks.filter(t=>t.late)
  for(const t of state.tasks)t.waits=[]
  drawnAge=agentAge()
  if(drawnAge==='now')for(const a of agents?.list||[])for(const id of a.tasks)task(id)?.waits.push(a)
  asks=state.tasks.filter(t=>t.question).sort((a,b)=>(b.question.time||0)-(a.question.time||0))
  const channels=new Map()
  for(const t of state.tasks){
    let root=t,seen=new Set([t.id])
    while(root.parent&&task(root.parent)&&!seen.has(root.parent)){
      seen.add(root.parent);root=task(root.parent)
    }
    const group=byTask?root.id:root.segment
    if(!channels.has(group))channels.set(group,[])
    channels.get(group).push(t)
    t.group=group
  }
  groups=[...channels].sort((a,b)=>Number(b[1].some(t=>t.active))-Number(a[1].some(t=>t.active))||Number(done(a[1])===a[1].length)-Number(done(b[1])===b[1].length)||a[0].localeCompare(b[0]))
  questions=state.events.filter(e=>/^(question|task_question|request|permission_request|direct_message|task_blocked)$/.test(e.type))
  if(!task(pick))pick=''
  if(!task(focus))focus=''
}
function header(){
  const n=done(state.tasks),total=state.tasks.length,x=total?n/total:0
  const percent=total?(x>0.99&&x<1?Math.floor(x*100):Math.round(100*x)):'—'
  const count=total?`${n}/${total}`:state.online?'0 tasks':'Offline'
  const ticks=total<=25?total:20,open=[asking.reduce((sum,n)=>sum+(n||0),0),names.reduce((sum,_,i)=>sum+agentsIn(i),0)]
  $('#head').innerHTML=bt('tree',`<span class="symbol">${projectLogo(index)}</span><span class="word"><b>${esc(name())}</b><small>${state.fixture?'Isolated fixture':'workctl · Read only'}</small></span>`,'project','',label('Project task tree'))+
    `<div class="tool">${bt('menu',ic(drawer?'cross':'menu',20),'icon menu '+(open[0]+open[1]?'attn':''),'',label('Projects and channels'+(open[0]+open[1]?' · '+waiting(...open):''))+` aria-expanded="${drawer}" aria-controls="rail"`)}
    <button data-op="progress" class="gauge ${!n?'zero':''}" aria-label="${count} done. Show project progress">
    <span class="rate">${percent}<span>${total?'%':''}</span></span><span class="glass" aria-hidden="true"><span class="bulb"></span><span class="stem"><i class="mercury" style="transform:scaleX(${x})"></i><i class="tip" style="left:${100*x}%"></i></span>
    <span class="ticks">${many(ticks,k=>`<i style="left:${100*k/ticks}%"></i>`)}</span></span><span class="ratio"><b>${count}</b>${total?'<span class="unit"> done</span>':''}</span></button>
    <div class="transport">${bt('source','','quiet','',label('Source and freshness'))}${icon('refresh','reset','Refresh now')}</div></div>`
  freshness()
}
function freshness(){
  if(!state||!$('[data-op=source]'))return
  const stale=!!state.checked&&Date.now()-state.checked>18000
  const word=disconnected?'Disconnected':!state.online?'Offline':stale?'Stale':state.fixture?'Fixture':'Checked'
  const s=$('[data-op=source]')
  s.classList.toggle('hot',!!(disconnected||!state.online||stale))
  s.setAttribute('aria-label','Data source · '+word+(state.checked?' at '+time(state.checked):''))
  s.innerHTML=ic('clock',16)+`<span>${word}<small>${state.checked?time(state.checked):'No reading'}</small></span>`
  $('#app').classList.toggle('stale',!!(disconnected||stale||!state.online))
  for(const button of all('[data-op=refresh]'))button.disabled=refreshing
  for(const el of all('[data-expiry]')){
    const seconds=Number(el.dataset.expiry)-epoch()
    el.textContent=seconds>0?Math.floor(seconds/60)+'m '+String(seconds%60).padStart(2,'0')+'s left':'Expired'
  }
}
function nav(){
  $('#projects').innerHTML='<span class="railtitle">Projects</span>'+names.map((n,i)=>bt('project',projectLogo(i)+'<small>'+esc(n.split(' ')[0].slice(0,8))+'</small>'+(needs(i)?`<small class="ask">${ic('chat',13)}${needs(i)}</small>`:''),'picon '+(i===index?'sel':''),i,label('Open '+n+(needs(i)?' · '+waiting(asking[i],agentsIn(i)):'')))).join('')
  const menu=(op,glyph,text,badge='')=>bt(op,ic(glyph,18)+text+(badge?`<b class="hot">${badge}</b>`:''),'navitem '+(page===op?'sel':''))
  const count=questions.filter(e=>e.pending).length+asks.length+agentsIn(index)
  $('#nav').innerHTML=menu('tree','tree','Task tree')+menu('feed','hash','Main feed')+menu('inbox','chat','Requests',count)+menu('list','tasks','All tasks')+
  `<div class="line"></div><div class="navlabel">${bt('group',(byTask?'Task channels':'Segment channels')+ic('arrow',14),'quiet','',label(byTask?'Group by segment':'Group by main task'))}</div>`+
  groups.slice(0,channelLimit).map(([g,list])=>{
    const occupants=list.filter(t=>t.active),selected=['channel','posts'].includes(page)&&context===g
    return `<div class="channelrow ${selected?'sel':''}">${bt('channel',ic('tree',16)+`<b class="cut">${esc(g)}</b><span class="cnt">${done(list)===list.length?'<span class="good">'+ic('done',16)+'</span>':done(list)+'/'+list.length}</span>`,'channel '+(occupants.length?'active':''),g,label(g+' channel, '+done(list)+' of '+list.length+' done'+(byTask?' · '+(task(g)?.title||''):'')))}
    ${icon('posts','hash',g+' feed',g,'roomhash',16)}</div>`+(occupants.length?'<div class="members">'+occupants.map(t=>bt('detail',portrait(t.agent)+'<span class="cut">'+esc(t.agent||'Unattributed')+'</span>','buddy',t.id,label(t.id+' · '+t.title))).join('')+'</div>':'')
  }).join('')
  if(groups.length>channelLimit)$('#nav').innerHTML+=bt('moreChannels','Show more channels','link')
  $('#resting').innerHTML=bt('activity',ic('braid')+'Agent activity','navitem '+(page==='activity'?'sel':''))+
    bt('idle',ic('ring')+'Idle <span class="cnt">Unknown</span>','navitem '+(page==='idle'?'sel':''))
  $('.navbottom').innerHTML=ic('braid',22)+'workctl <span class="tiny">Read only</span>'
  setDrawer(drawer)
}
function setDrawer(on){
  drawer=on&&narrow()
  $('#app').classList.toggle('drawer',drawer)
  $('#shade').hidden=!drawer
  $('#page').inert=drawer
  $('.menu').setAttribute('aria-expanded',drawer)
  $('.menu').innerHTML=ic(drawer?'cross':'menu',20)
}
function eventLine(e,brief=false){
  const t=task(e.task)
  const action=t?'detail':'feed'
  return bt(action,`${portrait(e.agent,brief?26:31)}<span class="grow"><span class="by"><b class="cut">${esc(e.agent||'workctl')}</b><span class="em">${esc(e.task)}</span></span>
    <span class="sub">${esc(title(e.type))}${e.pending?' · Pending at event':''}</span>${!brief&&(e.text||t?.title)?`<span class="copy">${esc(e.text||t.title)}</span>`:''}
    <small>${stamp(e.time)} · #${e.id}</small></span>`,'event',e.task)
}
function row(t){
  return bt('detail',symbol(t)+`<span class="grow"><span class="by"><b>${esc(t.id)}</b>${says(t)?mark(says(t)):`<span class="${t.late?'hot':'sub'}">${esc(t.status)}</span>`}</span><span class="tasktitle">${esc(t.title)}</span>
    <small>${says(t)?esc(t.status)+' · ':''}${esc(t.group)}${t.agent?' · '+esc(t.agent):''}${t.wait.length?' · Needs '+esc(t.wait.join(', ')):''}</small></span>`,'event',t.id)
}
// Plain text only: every value goes through esc().
function questionText(q){
  if(q.text==null)return '<span class="copy">The question is left out, because this project is very large.</span><small>No chat linked. Answer in workctl.</small>'
  const notes=[q.cut?`Shortened to the first ${q.text.length<=120?120:400} characters. workctl has the rest.`:'',q.hidden?'Parts that looked private are hidden.':''].filter(Boolean).join(' ')
  return `<span class="copy" dir="auto">${esc(q.text)}${q.cut?'…':''}</span>${notes?`<small>${notes}</small>`:''}
    <small>Asked by ${esc(q.agent||'an unnamed agent')} · ${stamp(q.time)}</small><small>No chat linked. Answer in workctl.</small>`
}
const request=t=>bt('show',symbol(t)+`<span class="grow"><span class="by"><b>${esc(t.id)}</b>${mark()}</span><span class="tasktitle">${esc(t.title)}</span>${questionText(t.question)}</span>`,'event',t.id)
// Orca tells the plugin that an agent waits, not what it asks.
function agentText(a){
  const what=a.opens
  return `<span class="copy">${esc(a.agent.replace(/^./,x=>x.toUpperCase()))} in ${esc(a.workspace)}</span>
    <small>Since ${stamp(a.since)}. It asks a question or for permission. Orca does not pass on the text.</small>
    ${!what?'<small>Look for this workspace in Orca’s sidebar.</small>':bt('reach','Open '+what,'btn',a.ref,`aria-label="${esc(`Open ${what} ${a.workspace}, where ${a.agent} waits`)}"`)}${what&&reached[a.ref]?`<small>${esc(reached[a.ref])}</small>`:''}`
}
const agentCard=a=>`<div class="event waits"><span class="jewel asks">${ic('chat',16)}</span><span class="grow"><b class="ask">${agentAge()==='old'?'Agent was waiting':AGENT}</b>${agentText(a)}
  ${a.tasks.map(id=>bt('detail','Task '+esc(id),'link relation',id)).join('')}</span></div>`
function details(t){
  const list=(heading,ids)=>ids.length?`<h3>${heading}</h3>${ids.map(id=>task(id)?bt('detail',esc(id)+' · '+esc(task(id).status),'link relation',id):`<p class="hot">${esc(id)} is missing</p>`).join('')}`:''
  const log=state.events.filter(e=>e.task===t.id)
  return `<div class="detail">
    <div class="by">${symbol(t)}<b>${esc(t.status)}</b>${bt('channel',esc(t.group),'link',t.group)}</div>
    <h2 dir="auto">${esc(t.title)}</h2><p class="tiny">Updated ${stamp(t.updated)}</p>
    ${t.question?`<div class="asked"><h3>${mark()}</h3>${questionText(t.question)}</div>`:''}
    ${t.waits.map(a=>`<div class="asked"><h3>${mark(AGENT)}</h3>${agentText(a)}</div>`).join('')}
    ${t.agent?bt('agent',portrait(t.agent)+esc(t.agent),'link owner',t.agent):'<p class="sub">No agent recorded</p>'}
    ${t.expires?`<p class="${t.late?'hot':'sub'}">${t.review?'Review':'Task'} lease · ${stamp(t.expires)}<br><span data-expiry="${t.expires}"></span></p>`:''}
    ${t.conflicts.map(x=>`<p class="hot">${esc(x)}</p>`).join('')}
    ${list('Parent',t.parent?[t.parent]:[])}${list('Children',t.children)}${list('Depends on',t.deps)}${list('Needed by',t.next)}
    ${bt('locate',ic('tree')+'Show branch','btn',t.id)}
    ${t.summary?`<h3>Handoff</h3><p class="copy" dir="auto">${esc(t.summary)}</p>`:t.summary===null?'<h3>Handoff</h3><p class="copy">Left out, because this project is very large. workctl has it.</p>':''}
    <h3>Ledger history</h3>${log.length?log.map(e=>eventLine(e,true)).join(''):empty('No recent events for this task.')}
    </div>`
}
function activity(){
  return (active.length?active.map(row).join(''):empty('No task or review is claimed now.'))+
    (active.length?'<p class="intro tiny">A claim does not prove that an agent is running.</p>':'')+
    (expired.length?`<h3 class="smallhead">Expired leases</h3>${expired.map(row).join('')}`:'')+
    `<div class="cap"> <h2>Latest activity</h2>${bt('feed','Main feed '+ic('arrow',15),'link')}</div>`+
    (latest()?state.events.slice(0,6).map(e=>eventLine(e,true)).join(''):empty('No events recorded.'))
}

function tree(){
  treeData=layout(graph,focus,narrow())
  if(!treeData)return `<div class="blank"><h1>${esc(name())}</h1>${empty('This ledger contains no tasks.')}${bt('menu','Switch project','btn menu')}${bt('source','Data source','link')}</div>`
  const {nodes,size,cycle,truncated}=treeData
  const visibleActive=nodes.flatMap(n=>n.active).length
  const chosen=task(pick)
  // A narrow window hides the project switcher, so what waits in other projects is named here.
  const stale=drawnAge==='old'&&agents.counts.some(Boolean)?`Agents: old reading from ${time(agents.at)}`:''
  const far=narrow()?names.map((_,i)=>i).filter(i=>i!==index&&needs(i)):[],own=needs(index)>0
  const calls=(own?bt('inbox',ic('chat',17)+`<span>${footnote(asks.length,agentsIn(index))}</span>`,'link ask'):'')+
    (far.length===1?bt('project',(own?'':ic('chat',17))+`<span>${own?'Also '+needs(far[0])+' in '+esc(names[far[0]]):esc(names[far[0]])+': '+footnote(asking[far[0]],agentsIn(far[0]))}</span>`,'link ask',far[0]):
      far.length?bt('menu',(own?'':ic('chat',17))+`<span>${own?'Also':'You are needed'} in ${far.length} other projects</span>`,'link ask'):'')
  const controls=icon('in','plus','Zoom in')+icon('out','minus','Zoom out')+icon('fit','expand','Fit branch')
  const goal=bt('progress',`<span class="diamond"><svg width="33" height="33" viewBox="0 0 40 40" aria-hidden="true"><path d="M8.5 20q11.3 19.8 23 0" fill="none" stroke="currentColor" stroke-width="4" stroke-linecap="round"/><g fill="currentColor"><circle cx="13" cy="14" r="2.2"/><circle cx="27" cy="14" r="2.2"/></g></svg></span><span class="goaltext">${state.tasks.length-done(state.tasks)} open<small>Project progress</small></span>`,'target','',label('Show project progress'))
  const blocked=state.tasks.filter(t=>t.state!=='done'&&t.wait.length).length
  const cap=chosen?esc(chosen.id):'Agent activity'
  const warnings=[cycle?'Cycle detected, check task links':'',truncated?'Large branch, only part is shown':'',blocked+' waiting on dependencies',expired.length+' expired',state.left?.length?'some text left out, see Data source':'',stale].filter(Boolean)
  return `<div class="scape">
    <section class="treezone"><div class="treename pair"><h1>${ic('tree',19)}<span>${narrow()?esc(name()):'Task tree'}</span></h1>
    <div class="key"><span class="good">${ic('accept',15)}Done</span>${bt('activity',ic('braid',16)+(visibleActive===active.length?'':visibleActive+' of ')+active.length+' claimed strand'+(active.length===1?'':'s'),'strandcount','',label('One strand per claimed task or review'))}<span>${ic('ring',14)}Waiting</span></div></div>
    <div class="port" tabindex="0" aria-label="Task graph. Use arrow keys to pan, plus and minus to zoom, zero to fit.">
    <canvas id="thread" aria-hidden="true"></canvas>${goal}<div class="wheel">
    ${nodes.map(n=>{
      const t=n.list[0],multi=n.list.length>1
      const cls=n.active.length?'busy':t.question?'asks':n.list.every(t=>t.state==='done')?'done':n.list.some(t=>t.late)?'late':''
      return `<div class="station ${multi?'multi':'single'} ${cls} ${n.list.includes(chosen)?'lit':''}" style="left:${n.x}px;top:${n.y}px;width:${n.width}px">
        ${bt(multi?'channel':'detail',`<span class="cut">${esc(multi?t.group:t.id)}</span>${multi?`<span class="tiny">${done(n.list)}/${n.list.length}</span>`:''}`,'channelhit',multi?t.group:t.id,label(multi?t.group:says(t)?t.id+' · '+says(t)+' · '+t.title:t.title))}
        <div class="crew">${!multi?symbol(t):n.list.map(t=>bt('detail',symbol(t),'cell '+(t.id===pick?'focus':''),t.id,label(t.id+' · '+(says(t)||t.status)+' · '+t.title))).join('')}
        ${multi?'':`<span class="tiny cut ${t.waits.length?'hot':''}">${esc(says(t)||t.status)}</span>`}</div></div>`
    }).join('')}
    </div>
    ${bt('list',ic('tasks',16)+`<span>${truncated?'Nearby':focus?'Branch':'Showing'} ${size} of ${state.tasks.length}</span>`,'quiet scope','',label('Find another branch'))}
    <div class="zoomtools" role="group" aria-label="Zoom task tree">${controls}</div></div>
    <div class="footline"><div class="foot">${calls?`<div class="calls">${calls}</div>`:''}<div class="row">${ic(cycle||truncated?'info':'tree',17)}<span>${warnings.join(' · ')}</span></div></div>
    ${bt('branches','Branches '+ic('arrow',15),'link')}</div></section>
    <aside class="side sc ${chosen?'chosen':''}" aria-label="${cap}"><div class="cap"><h2>${cap}</h2>${chosen?icon('close','cross','Close details'):`<span class="tiny">${active.length} claimed</span>`}</div>
    ${chosen?details(chosen):activity()}</aside></div>`
}
// The scale at which the whole branch fits, and the box of the selected task.
function view(){
  const port=$('.port')
  if(!port||!treeData)return
  const cw=port.clientWidth,ch=port.clientHeight
  return {cw,ch,fit:Math.min(cw/treeData.width,Math.max(80,ch-(narrow()?106:72))/treeData.height,1.15)}
}
const selected=()=>treeData?.nodes.find(n=>n.list.some(t=>t.id===(pick||focus)))
function inView(n){
  const {cw,ch,fit}=view(),s=fit*zoom,x=(cw-treeData.width*s)/2+panX+n.x*s,y=(ch-treeData.height*s)/2+panY+n.y*s
  return x>0&&x<cw&&y>0&&y<ch
}
// In a branch too long to read at once, go to the selected box at a readable size.
function land(){
  const fit=view()?.fit
  held=fit<.8&&!!selected()
  if(held)zoom=clamp(1/fit,1,maxZoom())
  paint()
}
function paint(){
  const canvas=$('#thread')
  if(!canvas||!treeData)return
  const {width:w,height:h,nodes,edges}=treeData
  const port=$('.port'),cw=port.clientWidth,ch=port.clientHeight
  if(!cw||!ch)return
  const scale=view().fit*zoom,dpr=Math.min(devicePixelRatio,2)
  const dx=(cw-w*scale)/2,dy=(ch-h*scale)/2+(narrow()?5:16)
  const target=held&&selected()
  if(target){panX=cw/2-target.x*scale-dx;panY=ch/2-target.y*scale-dy}
  panX=clamp(panX,-Math.max(0,-dx+50),Math.max(0,-dx+50))
  panY=clamp(panY,-Math.max(0,-dy+(narrow()?76:52)),Math.max(0,-dy+(narrow()?76:52)))
  const x=dx+panX,y=dy+panY
  $('.wheel').style.transform=`translate(${x}px,${y}px) scale(${scale})`
  $('[data-op=in]').disabled=zoom>=maxZoom()
  $('[data-op=out]').disabled=zoom<=1
  canvas.width=Math.round(cw*dpr);canvas.height=Math.round(ch*dpr)
  const c=canvas.getContext('2d')
  c.scale(dpr,dpr);c.translate(x,y);c.scale(scale,scale)
  // Long edges bypass intervening stations on outside tracks. A fork
  // shares one live stem, irrespective of how many tasks depend on it.
  let lane=0
  for(const {a,b,kind} of edges){
    const passed=a.list.every(t=>t.state==='done')
    const braid=a.out.size===1&&b.level===a.level+1&&kind==='dep'
    const pad=n=>narrow()&&n.list.length===1?28:36
    const start={x:a.x,y:a.y-pad(a)-(a.active.length&&!braid?24:0)},end={x:b.x,y:b.y+pad(b)}
    const dim=pick&&![...a.list,...b.list].some(t=>t.id===pick)
    if(b.level===a.level+1&&kind==='dep') {
      rope(c,start,end,passed?'done':a.active.length?'busy':'idle',a.active.length?9:5,0,dim,braid?a.active:[])
    }else {
      const left=(a.x+b.x)<w || ((a.x+b.x)===w&&lane%2===0)
      const track=left?Math.max(6,w*.044-(lane%3)*9):Math.min(w-6,w*.956+(lane%3)*9)
      lane++
      const reversed=b.level<=a.level
      c.save();c.lineWidth=2;c.strokeStyle=reversed?'#ff9da2':kind==='parent'?'#c2b8ff':passed?'#55c39e':'#8092ae'
      if(!passed)c.setLineDash(kind==='parent'?[2,4]:[5,5])
      if(dim)c.globalAlpha=.48
      c.beginPath();c.moveTo(start.x,start.y)
      const r=Math.min(32,Math.abs(end.y-start.y)*.2)
      c.bezierCurveTo(start.x,start.y-22,track,start.y-6,track,start.y-r)
      c.lineTo(track,end.y+r)
      c.bezierCurveTo(track,end.y+6,end.x,end.y+22,end.x,end.y)
      c.stroke();c.restore()
    }
  }
  for(const n of nodes)if(n.active.length&&!(n.out.size===1&&edges.some(e=>e.a===n&&e.kind==='dep'&&e.b.level===n.level+1))) {
    const end=n.y-(n.out.size?narrow()&&n.list.length===1?52:60:96)
    rope(c,{x:n.x,y:n.y-(narrow()?27:34)},{x:n.x,y:end},'busy',9,.5,false,n.active)
  }
}
function maxZoom(){return Math.max(5,1.2/(view()?.fit||1),(treeData?.height||0)/Math.max(60,($('.port')?.clientHeight||120)-42)*1.6,(treeData?.width||0)/Math.max(100,$('.port')?.clientWidth||375)*1.6)}
function reset(){zoom=1;panX=panY=0;held=false}
function adjust(op){
  if(op==='fit')reset()
  else {
    const before=zoom,n=selected()
    if(n&&inView(n))held=true
    zoom=clamp(zoom*(op==='in'?1.35:1/1.35),1,maxZoom())
    panX*=zoom/before;panY*=zoom/before
    if(zoom===1)reset()
  }
  paint()
}
function progress(){
  return `<p class="intro">${done(state.tasks)} of ${state.tasks.length} tasks are done. Each ledger task counts once. In review still counts as open.</p>`+
    groups.map(([g,list])=>bt('channel',`<span class="grow"><span class="pair"><b>${esc(g)}</b>${done(list)}/${list.length}</span><progress max="${list.length}" value="${done(list)}"></progress></span>`,'event',g)).join('')
}
function waitingAgents(){
  const note=s=>`<p class="intro">${s}</p>`,head='<h2 class="smallhead">Agents in Orca</h2>'
  if(!liveApi)return head+note('Agents that wait are shown only in the Task braids panel inside Orca.')
  if(!agents||agents.pending)return head+note('Asking Orca which agents wait…')
  if(agentAge()==='gone')return head+note(`Orca has not answered since ${time(agents.at)}, so it is not known which agents wait.`)
  if(agents.unavailable)return head+note('Orca did not say which agents wait, so some may be missing here.')
  const tied=agents.list.filter(a=>a.tasks.length),loose=agents.list.filter(a=>!a.tasks.length)
  const gaps=[agents.partial?'Orca could not list every workspace, so some agents may be missing.':'',agents.skipped?`${agents.skipped===1?'1 workspace was':agents.skipped+' workspaces were'} not checked, because the listed projects have more than 100 together. Agents that wait there are missing.`:''].filter(Boolean).join(' ')
  return head+(agentAge()==='old'?`<p class="intro hot">This is an old reading, from ${time(agents.at)}. Some of these waits may be over.</p>`:note(`Checked at <time>${time(agents.at)}</time>.${agents.list.length?'':' No agent is waiting in the workspaces that were checked.'}`))+(gaps?note(gaps):'')+tied.map(agentCard).join('')+
    (loose.length?`<h3 class="smallhead">Not linked to a task</h3>${loose.map(agentCard).join('')}`:'')
}
function requests(){
  return (asks.length?`<p class="intro">${waiting(asks.length)}. Select ${asks.length===1?'it':'one'} to see it in the tree.</p>${asks.map(request).join('')}`:empty('No task in this project is asking you something.'))+
    waitingAgents()+
    (questions.length?'<h2>workctl records</h2>'+questions.map(e=>eventLine(e)).join(''):'')+
    '<p class="intro">Read only: you cannot answer from here. Private conversations and screen streams are unavailable.</p>'
}
function source(){
  return `<div class="detail"><h2>${esc(name())} · ${state.fixture?'Isolated fixture':'Local workctl ledger'}</h2><p class="copy">${state.checked?'Last successful read <time id="success">'+stamp(state.checked/1000)+'</time>':'No successful reading.'} ${state.online?'Ledger format '+state.version+'.':'Waiting for the ledger.'}</p>
  <p>${state.checked?state.tasks.length+' tasks · '+state.count+' events · '+active.length+' current claims':'Task and event counts unavailable.'}</p>
  <p class="copy">A read-only copy is checked every five seconds while visible. After 18 seconds without a fresh reading the view is stale. If the source disconnects, counts reflect the last reading.</p>
  <p class="copy">${state.hasParent?'Task channels follow recorded parents. Violet lines show parent links.':'No parent field. Switch between segment channels and individual tasks in the sidebar. Each node represents a task or siblings with identical links.'} Dependencies point up. A solid line means the prerequisite is done. Dashed links still need work.</p>
  <p class="copy">A strand means an unexpired task or review lease. A lease does not prove a running process. Ready is a ledger state. Local checkout and branch blockers are not tested here.</p>
  <p class="copy">A task needs your answer when it is in review and its newest handoff begins with “Question:”. That is how workctl agents ask.</p>
  <p class="copy">An agent is waiting when Orca says it needs a person. Only workspaces of the listed projects are looked at, about every ten seconds. After 15 seconds without a new reading it is called old, after a minute it goes. An agent is tied to a task only when workctl’s record names its session ID.</p>
  ${state.left?.length?`<p class="copy hot">This project is very large, so the view leaves out: ${esc(state.left.join(', '))}. Every task, state and link is here. workctl has the rest.</p>`:''}
  <p class="copy">Only the latest 2,500 events are shown. Event text and handoffs are shortened and filtered. No attachment index or worker roster is exposed by this ledger.</p>
  ${bt('tree','Task tree','btn')} ${bt('refresh','Refresh now','btn')}</div>`
}
function findRows(){
  const matches=s=>String(s).toLowerCase().includes(query.trim().toLowerCase())
  let content=[],render=row
  if(page==='list'||page==='channel'){
    content=state.tasks.filter(t=>(page==='list'||t.group===context)&&
      (filter==='All'||(filter==='Open'?t.state!=='done':filter==='Waiting'?t.wait.length>0:filter==='Expired'?t.late:filter==='In review'?t.state==='in_review':t.status===filter))&&
      matches([t.id,t.title,t.group,t.agent,t.status,t.question?ASK:''].join(' '))).sort((a,b)=>Number(!!b.question)-Number(!!a.question)||Number(b.active)-Number(a.active)||Number(a.state==='done')-Number(b.state==='done'))
  }else if(page==='branches'){
    content=graph.branches.filter(list=>list.some(t=>matches(t.id+' '+t.title)))
    render=list=>bt('locate',ic('tree')+`<span class="grow"><b>${esc(list.map(t=>t.id).slice(0,5).join(' · '))}${list.length>5?' …':''}</b><small>${list.length} tasks · ${done(list)} done · ${list.filter(t=>t.active).length} claimed</small></span>`,'event',list[0].id)
  }else {
    content=state.events.filter(e=>(page!=='posts'||task(e.task)?.group===context)&&(page!=='agent'||e.agent===context)&&matches([e.task,e.agent,e.text,title(e.type),task(e.task)?.title].join(' ')))
    render=e=>eventLine(e)
  }
  return `<div class="resultcount tiny">${content.length} ${['list','channel'].includes(page)?content.length===1?'task':'tasks':page==='branches'?content.length===1?'open branch':'open branches':content.length===1?'event':'events'}${!['list','channel','branches'].includes(page)&&state.count>state.events.length?' · recent history only':''}</div>`+
   (content.length?content.slice(0,limit).map(render).join(''):empty(query?'No matches. Try a different task or agent.':'Nothing recorded here.'))+
   (content.length>limit?bt('more','Show more','btn'):'')
}
function other(){
  const titles={list:'All tasks',feed:'Main feed',activity:'Agent activity',detail:pick,channel:context,posts:context+' feed',branches:'Open branches',agent:context,idle:'Idle',inbox:'Requests',progress:'Project progress',source:'Data source'}
  let body
  switch(page){
    case 'progress':body=progress();break
    case 'activity':body=activity();break
    case 'source':body=source();break
    case 'detail':body=task(pick)?details(task(pick)):empty('Task unavailable.');break
    case 'idle':body=empty('No worker roster is available. Past lease holders may have finished their sessions.');break
    case 'inbox':body=requests();break
    default:
      body=`<div class="find"><input type="search" aria-label="Search this view" placeholder="Search tasks and agents" value="${esc(query)}">
      ${['list','channel'].includes(page)?`<select aria-label="Status filter">${['All','Open','Claimed','Review claimed','Expired','Waiting','Ready','In review','Done'].map(s=>`<option ${filter===s?'selected':''}>${s}</option>`).join('')}</select>`:''}</div>
      <div id="results">${findRows()}</div>`
  }
  return `<div class="sc reading"><div class="column"><div class="cap"><h1>${esc(titles[page])}</h1>
    ${page==='channel'?bt('posts','Feed','link',context):page==='posts'?bt('channel','Tasks','link',context):''}
    ${icon('back','cross','Return to previous view')}</div>${body}</div></div>`
}

// What stands in the way of a fresh reading, and the command that helps.
function blocked(){
  const [head,body,verb]={
    stopped:['The view’s service is not running','Start it with this command in PowerShell. This page then comes back by itself.','start'],
    trouble:['The view’s service does not answer as it should','This command says what is wrong.','status'],
    locked:['This browser is not connected yet','Run this command in PowerShell. It prints a link that connects this browser once.','open'],
    expired:['That link no longer works','It was used already, or is older than five minutes. This command prints a new one.','open'],
  }[down.why]
  return `<div class="down"><h2>${head}</h2><p>${body}${state.tasks.length?' Below is the last reading.':''}</p><code>${esc(down.command||'braids.cmd')} ${verb}</code></div>`
}
const historyStack=[]
function draw(preserve=false){
  const old=document.activeElement,op=old?.dataset.op,x=old?.dataset.x
  const navScroll=$('#nav').scrollTop,scroll=$('.reading,.side')?.scrollTop||0
  const cursor=old?.selectionStart
  prepare();header();nav()
  const missing=!state.online&&!state.tasks.length&&page!=='source'
  $('#view').innerHTML=(down?blocked():'')+(missing?down?'':empty('Ledger unavailable. Retrying automatically.'):page==='tree'?tree():other())
  $('#nav').scrollTop=navScroll
  if(preserve){
    const sc=$('.reading,.side')
    if(sc)sc.scrollTop=scroll
    const target=old?.matches('input,select')?$(old.tagName):all('button').find(b=>b.dataset.op===op&&b.dataset.x===x&&b.getClientRects().length)
    target?.focus({preventScroll:true})
    if(cursor!=null&&target?.setSelectionRange)target.setSelectionRange(cursor,cursor)
  }
  freshness();paint()
}
function visit(next,g='',id=''){
  if(page!==next||g!==context||id!==pick){
    historyStack.push({page,context,pick,focus,query,limit,filter,top:$('.reading,.side')?.scrollTop||0})
    if(historyStack.length>25)historyStack.shift()
  }
  held=false;drawer=false;context=g;pick=id;query='';filter='All';limit=50;page=next
  draw()
  const el=$(pick?'.side.chosen h2,.reading h1':'#view h1')
  if(el){el.tabIndex=-1;el.focus({preventScroll:true})}
}
function back(){
  if(drawer){setDrawer(false);$('.menu').focus();return}
  const prev=historyStack.pop()
  if(!prev){visit('tree');return}
  held=false
  ;({page,context,pick,focus,query,limit,filter}=prev)
  draw()
  const sc=$('.reading,.side')
  if(sc)sc.scrollTop=prev.top
  $('.reading button,.station button')?.focus({preventScroll:true})
}
function switchProject(i){
  if(i===index){setDrawer(false);return}
  index=i;state=null;byTask=false;channelLimit=32;disconnected=false;drawer=false;historyStack.length=0
  agents=null;reached={};reset();treeData=null;focus=pick=context=query='';filter='All';limit=50;page='tree'
  $('#view').innerHTML=empty('Reading ledger…')
  $('#head').innerHTML=$('#nav').innerHTML=$('#resting').innerHTML=$('#projects').innerHTML=''
  $('#news').textContent=''
  $('#shade').hidden=true;$('#app').classList.remove('drawer');$('#page').inert=false
  poll()
}
document.addEventListener('click',e=>{
  const b=e.target.closest('[data-op]')
  if(!b||b.disabled||!state)return
  if(suppress&&b.closest('.port')){suppress=false;return}
  const {op,x}=b.dataset
  switch(op){
    case 'menu':setDrawer(!drawer);$(drawer?'#projects button':'.menu').focus();break
    case 'project':switchProject(+x);break
    case 'group':
      byTask=!byTask;channelLimit=32
      if(['channel','posts'].includes(page))page='tree'
      historyStack.length=0;draw(true)
      $('[data-op=group]').focus({preventScroll:true});break
    case 'moreChannels':channelLimit+=40;nav();break
    case 'refresh':poll();break
    case 'tree':reset();focus='';visit('tree');break
    case 'close':case 'back':back();break
    case 'detail':if(task(x))visit(page==='tree'&&!compact()?'tree':'detail','',x);break
    case 'locate':reset();visit('tree');focus=x;draw();$('.port')?.focus();break
    case 'show':
      if(!task(x)){draw(true);break}
      // A narrow window has no room beside the tree, so the details stay closed.
      reset();visit('tree','',compact()?'':x);focus=x;draw();land()
      all('.station [data-op=detail]').find(b=>b.dataset.x===x)?.focus({preventScroll:true});break
    case 'reach':reach(x);break
    case 'in':case 'out':case 'fit':adjust(op);break
    case 'more':limit+=50;$('#results').innerHTML=findRows();break
    default:visit(op,x||'')
  }
})
document.addEventListener('input',e=>{
  if(e.target.matches('.find input,.find select')){
    if(e.target.matches('select'))filter=e.target.value
    else query=e.target.value
    limit=50;$('#results').innerHTML=findRows()
    $('.reading').scrollTop=0
  }
})
document.addEventListener('keydown',e=>{
  if(!state)return
  if(e.key==='Escape'&&(drawer||pick||focus||page!=='tree')){e.preventDefault();back();return}
  if(!e.target.closest('.port'))return
  if(['+','=','-','0'].includes(e.key)){e.preventDefault();adjust(e.key==='-'?'out':e.key==='0'?'fit':'in')}
  if(e.key.startsWith('Arrow')){
    e.preventDefault();held=false
    panX+=e.key==='ArrowLeft'?48:e.key==='ArrowRight'?-48:0
    panY+=e.key==='ArrowUp'?48:e.key==='ArrowDown'?-48:0
    paint()
  }
})
document.addEventListener('pointerdown',e=>{
  suppress=false
  if(e.button||!e.target.closest('.port')||e.target.closest('.zoomtools,.scope'))return
  drag={x:e.clientX,y:e.clientY,px:panX,py:panY,id:e.pointerId,port:e.target.closest('.port')}
})
document.addEventListener('pointermove',e=>{
  if(!drag||drag.id!==e.pointerId)return
  const dx=e.clientX-drag.x,dy=e.clientY-drag.y
  if(!suppress&&Math.hypot(dx,dy)<5)return
  if(!drag.port.isConnected){drag=null;return}
  drag.port.setPointerCapture(drag.id);suppress=true
  held=false;panX=drag.px+dx;panY=drag.py+dy;paint()
})
for(const type of ['pointerup','pointercancel'])document.addEventListener(type,()=>{drag=null})
document.addEventListener('wheel',e=>{
  if(e.target.closest('.port')&&!e.ctrlKey){e.preventDefault();adjust(e.deltaY<0?'in':'out')}
},{passive:false})
window.addEventListener('resize',()=>{if(state){draw(true);if(held)land()}})
// Only a click gets here. It shows a place in Orca and answers nothing.
async function reach(ref){
  const what=agents?.list?.find(a=>a.ref===ref)?.opens==='terminal'?'terminal':'workspace'
  const {opened}=await liveApi.request('braids.open',{ref},{timeoutMs:8000}).catch(()=>({opened:false}))
  reached={[ref]:opened?`Orca opened the ${what}.`:`Orca did not open the ${what}. Look for it in Orca’s sidebar.`}
  draw(true);$('#news').textContent=reached[ref]
}
// A new reading with the same content needs no new page, only its new time.
const sameAgents=a=>JSON.stringify({...a,at:!!a?.at})
async function poll(){
  const id=++flight
  clearTimeout(timer)
  const revision=state?.revision||''
  refreshing=true;freshness()
  try{
    let data
    if(liveApi)data=await liveApi.request('braids.snapshot',{index,revision},{timeoutMs:6500})
    else data=await browserView('/snapshot/'+index,revision,AbortSignal.timeout(6500))
    if(data.down)throw Object.assign(Error('down'),{down:data.down})
    if(id!==flight||data.index!==index)return
    const changed=!data.unchanged
    disconnected=false;names=data.names
    const news=JSON.stringify(data.asking)!==JSON.stringify(asking)||sameAgents(data.agents)!==sameAgents(agents)||drawnAge!=='now'||!!down
    const met=new Set(agents?.list?.map(a=>a.ref)),arrived=(data.agents?.list||[]).filter(a=>!met.has(a.ref))
    down=null;misses=0;agents=data.agents??null
    const away=names.filter((_,i)=>i!==index&&(data.asking?.[i]||0)>(asking[i]||0))
    asking=data.asking||[]
    if(changed){
      const prior=state,known=new Set(asks.map(t=>t.id))
      if(!prior)byTask=!!data.hasParent
      state=data
      if(!state.online&&prior?.tasks.length)state={...prior,online:false,revision:data.revision}
      draw(!!prior)
      const fresh=asks.filter(t=>!known.has(t.id)).map(t=>t.id)
      if(prior)$('#news').textContent=!state.online?'Source offline. Showing last reading.':fresh.length?ASK+': '+fresh.join(', '):arrived.length?AGENT+': '+arrived.map(a=>a.workspace).join(', '):'Ledger updated'
    }else {
      state.checked=data.checked
      if(news){draw(true);$('#news').textContent=away.length?ASK+': '+away.join(', '):arrived.length?AGENT+': '+arrived.map(a=>a.workspace).join(', '):'Project list updated'}
      if(page==='inbox'&&agents?.at&&$('.intro time'))$('.intro time').textContent=time(agents.at)
      if(page==='source'&&$('#success'))$('#success').textContent=stamp(data.checked/1000)
    }
  }catch(err){
    if(id!==flight)return
    disconnected=true
    const was=JSON.stringify(down)
    // One slow answer is not worth a message. Two in a row are.
    down=err.down&&(err.down.why!=='trouble'||misses++||!state)?err.down:null
    if(state&&JSON.stringify(down)!==was){
      draw(true)
      if(down)$('#news').textContent=$('.down h2').textContent
    }
    if(!state){
      state={online:false,checked:0,tasks:[],events:[],count:0,revision:''}
      draw()
    }
  }finally{
    if(id===flight){
      refreshing=false;freshness()
      timer=setTimeout(poll,document.hidden?15000:5000)
    }
  }
}
setInterval(()=>{
  if(!state)return
  if(active.some(t=>t.expires<=epoch())||agentAge()!==drawnAge)draw(true)
  freshness()
},1000)
if(!liveApi)window.addEventListener('hashchange',()=>{if(location.hash)poll()})
// The wide view is an editor to Orca, which expects it to ask for its (empty) file once.
window.orca?.document?.get?.().catch(()=>{})
document.addEventListener('visibilitychange',()=>{if(!document.hidden&&!refreshing)poll()})
poll()
