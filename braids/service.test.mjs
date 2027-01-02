import {test,after} from 'node:test';
import assert from 'node:assert/strict';
import {spawn,execFileSync} from 'node:child_process';
import {createServer,request} from 'node:http';
import {cpSync,existsSync,linkSync,lstatSync,mkdirSync,readFileSync,readdirSync,realpathSync,renameSync,rmdirSync,rmSync,symlinkSync,unlinkSync,writeFileSync} from 'node:fs';
import {createServer as listen} from 'node:net';
import {join,parse} from 'node:path';
import {randomBytes} from 'node:crypto';
import {fixture} from './fixture.mjs';
import {fetchSnapshot} from './plugin/worker.mjs';
import {call,mac,proof,sign} from './plugin/client.mjs';
import {confirmPrivate,preparePrivate,strangers,sweep} from './private-folder.mjs';

// A full copy with its own port, private folder and ledger. Nothing here
// reads the real service.json target, key or ledgers.
const f=fixture(),home=join(f.root,'private'),app=join(f.root,'app');
const port=await new Promise(done=>{const s=listen().listen(0,'127.0.0.1',()=>{const p=s.address().port;s.close(()=>done(p))})});
const to={home,port,command:'C:\\made up\\braids.cmd'};
for(const part of ['braids.mjs','server.mjs','ledger.mjs','sqlite-file.mjs','private-folder.mjs','plugin'])cpSync(new URL(part,import.meta.url),join(app,part),{recursive:true});
writeFileSync(join(app,'plugin','service.json'),JSON.stringify(to));
const braids=(...args)=>new Promise(done=>{
  const p=spawn(process.execPath,[join(app,'braids.mjs'),...args],{env:{...process.env,ORCA_TEST_MARK:'x',WORKCTL_CLAIM:'x'},windowsHide:true});
  let out='';p.stdout.on('data',d=>out+=d);p.stderr.on('data',d=>out+=d);p.on('close',code=>done({code,out}));
});
const ask=(path,headers={})=>new Promise((done,fail)=>request({host:'127.0.0.1',port,path,headers,agent:false},r=>{r.resume();r.on('end',()=>done(r.statusCode))}).on('error',fail).end());
after(async()=>{await braids('stop');f.close()});

test('start, second start, status, stop',async()=>{
  assert.deepEqual([(await braids('status')).code,(await braids('stop')).code],[1,0]);
  let r=await braids('start');
  assert.equal(r.code,1);assert.match(r.out,/Missing .*sources\.json/);
  writeFileSync(join(home,'sources.json'),JSON.stringify({projects:[{name:'Fixture',root:f.root,fixture:true}]}));
  mkdirSync(join(home,'tmp','braids-abc123'));
  r=await braids('start');
  assert.equal(r.code,0,r.out);assert.match(r.out,/^Started\./);assert.match(r.out,/Fixture: 1 of 12 done/);
  const {pid}=await call('/status',{to});
  const key=readFileSync(join(home,'panel.key'),'utf8');
  assert.deepEqual(readdirSync(join(home,'tmp')),[],'leftover copies are swept');
  r=await braids('start');
  assert.equal(r.code,0);assert.match(r.out,/^Already running, nothing changed\./);
  assert.equal((await call('/status',{to})).pid,pid);
  assert.equal(readFileSync(join(home,'panel.key'),'utf8'),key,'a second start leaves the key alone');
  assert.match((await braids('status')).out,/^Running\./);
  assert.equal((await fetchSnapshot({index:0,revision:''},undefined,to)).tasks.length,12);
  assert.deepEqual(await Promise.all([ask('/stop'),ask('/stop',{'X-Braids':'read','Sec-Fetch-Site':'same-origin'}),ask('/status'),ask('/snapshot/0'),
    ask('/snapshot/0',{'X-Braids':key}),ask('/snapshot/0',{'X-Braids':'read','Sec-Fetch-Site':'cross-site'})]),[404,404,404,403,403,403]);
  r=await braids('stop');
  assert.equal(r.code,0);assert.match(r.out,/^Stopped\./);
  assert.throws(()=>process.kill(pid,0),'stopped means the process has ended');
  assert.equal((await braids('status')).code,1);
});
test('a browser needs the key, and gets it once through a link',async()=>{
  assert.match((await braids('open')).out,/Not running/);
  await braids('start');
  const page={'Sec-Fetch-Site':'same-origin'},url='http://127.0.0.1:'+port;
  const get=(path,headers={})=>new Promise((done,fail)=>request({host:'127.0.0.1',port,path,headers:{...page,...headers},agent:false},r=>{let b='';r.on('data',d=>b+=d);r.on('end',()=>done({status:r.statusCode,body:b,proof:r.headers['x-braids-proof']}))}).on('error',fail).end());
  // What any program can copy from a browser is not enough any more.
  for(const h of [{},{'X-Braids':'read'},{'X-Braids':'web'},{'X-Braids':'read','Sec-Fetch-Mode':'cors',Referer:url+'/'}])assert.equal((await get('/snapshot/0',h)).status,403);
  const {boot,command}=JSON.parse((await get('/hello')).body);
  assert.equal(command,to.command);
  assert.equal((await get('/pair')).status,403,'no code was asked for');
  const r=await braids('open'),code=/#open=([a-f0-9]{32})/.exec(r.out)[1];
  assert.equal(r.code,0);assert.ok(r.out.includes(url+'/#open='));
  assert.equal((await get('/pair',{'X-Braids-Code':'0'.repeat(32)})).status,403);
  const {key}=JSON.parse((await get('/pair',{'X-Braids-Code':code})).body);
  assert.equal((await get('/pair',{'X-Braids-Code':code})).status,403,'a code works once');
  const signed=(path,{k=key,b=boot,time=Date.now(),nonce=randomBytes(16).toString('hex')}={})=>({'X-Braids':['web',time,nonce,mac(Buffer.from(k,'hex'),'web',b,path,time,nonce)].join('.')});
  const first=signed('/snapshot/0',{nonce:'ab'.repeat(16)}),good=await get('/snapshot/0',first);
  assert.equal(good.status,200);assert.equal(good.proof,proof(Buffer.from(key,'hex'),'ab'.repeat(16),good.body));
  assert.doesNotMatch(good.body,/"root"|"links"|"agents"|"boot"/);
  assert.equal((await get('/snapshot/0',first)).status,403,'a copied signature is refused at once');
  // Two open tabs that ask at the same moment, again and again.
  assert.deepEqual([...new Set((await Promise.all(Array.from({length:20},()=>get('/snapshot/0',signed('/snapshot/0'))))).map(r=>r.status))],[200]);
  const twice=sign(readFileSync(join(home,'panel.key'),'utf8'),'/status').header;
  assert.deepEqual([await ask('/status',{'X-Braids':twice}),await ask('/status',{'X-Braids':twice})],[200,404],'the same for the plugin');
  for(const bad of [signed('/snapshot/1'),signed('/snapshot/0',{k:'0'.repeat(64)}),signed('/snapshot/0',{b:'0'.repeat(32)}),signed('/snapshot/0',{time:Date.now()-31000})])assert.equal((await get('/snapshot/0',bad)).status,403);
  for(const path of ['/projects','/open','/status','/stop'])assert.equal((await get(path,signed(path))).status,404,path+' is not for a browser');
  assert.notEqual(key,readFileSync(join(home,'panel.key'),'utf8'),'the plugin has another key');
  await braids('stop');await braids('start');
  const next=JSON.parse((await get('/hello')).body).boot;
  assert.notEqual(next,boot);
  assert.equal((await get('/snapshot/0',signed('/snapshot/0'))).status,403,'an old signature is no use after a restart');
  assert.equal((await get('/snapshot/0',signed('/snapshot/0',{b:next}))).status,200,'the browser stays connected');
  await braids('stop');
});
test('the plugin tells a stopped service from a wrong one, and gives the command',async()=>{
  const {default:activate}=await import('./plugin/worker.mjs');
  const handlers={};
  activate({host:{call:async()=>{throw Error('no')}},panels:{handle:(m,h)=>handlers[m]=h}},to);
  const read=()=>handlers['braids.snapshot']({index:0,revision:''},{});
  assert.deepEqual(await read(),{down:{why:'stopped',command:to.command}});
  const other=createServer((q,r)=>r.end('{}'));
  await new Promise(done=>other.listen(port,'127.0.0.1',done));
  try{assert.deepEqual(await read(),{down:{why:'trouble',command:to.command}})}finally{other.closeAllConnections();await new Promise(done=>other.close(done))}
  await braids('start');
  const up=await read();
  assert.equal(up.tasks.length,12);assert.deepEqual(up.agents,{unavailable:true},'the ledger shows without Orca');
  await braids('stop');
  // Without a command of its own in service.json, it learns the one the service left.
  const plain={home,port};handlers['braids.snapshot']=null;
  activate({host:{call:async()=>{throw Error('no')}},panels:{handle:(m,h)=>handlers[m]=h}},plain);
  assert.equal((await read()).down.command,to.command);
  const {commandFor}=await import('./plugin/client.mjs');
  assert.equal(commandFor({home:join(f.root,'none')}),'braids.cmd');
});
test('a claim that records a session ties the agent to the task, and the ID stays inside',async()=>{
  const id='0f8fad5b-d9cb-469f-a165-70867728950e',set=(name,until)=>f.db.prepare('UPDATE tasks SET agent=?,lease_expires_at=? WHERE id=?').run(name,until,'A');
  const now=Math.floor(Date.now()/1000);
  await braids('start');
  try{
    // The service reads a ledger at most every 2.2 seconds.
    const linked=async()=>{await new Promise(r=>setTimeout(r,2300));return (await call('/projects',{to})).projects};
    assert.deepEqual(await linked(),[{root:f.root,links:[]}]);
    assert.deepEqual((await call('/projects',{to})).hide,[],'nothing is hidden unless the list says so');
    set('claude-1@'+id,now+900);
    assert.deepEqual((await linked())[0].links,[[id,['A']]]);
    const shown=await fetchSnapshot({index:0,revision:''},undefined,to);
    assert.equal(shown.tasks.find(t=>t.id==='A').agent,'claude-1');assert.doesNotMatch(JSON.stringify(shown),new RegExp(id));
    set('claude-1@'+id,now-5);assert.deepEqual((await linked())[0].links,[],'an old claim links nothing');
    set('claude-1@home',now+900);assert.deepEqual((await linked())[0].links,[],'only a full session ID counts');
  }finally{set('Robin',now+1800);await braids('stop')}
});
test('a program named in the project list is never started, and nothing about it is shown',async()=>{
  const file=join(home,'sources.json'),good=readFileSync(file),trace=join(f.root,'trace.txt');
  // Would leave a file if the service started it.
  const program=join(f.root,'orca.cmd');writeFileSync(program,'@echo x>"'+trace+'"\r\n');
  try{
    for(const orca of [program,process.execPath]){
      writeFileSync(file,JSON.stringify({orca,projects:[{name:'Fixture',root:f.root,run:'run_madeup1',orca}]}));
      assert.equal((await braids('start')).code,0);
      for(let i=0;i<2;i++){
        assert.doesNotMatch(JSON.stringify(await fetchSnapshot({index:0,revision:''},undefined,to)),/run_madeup|"run"|orca/i);
        await new Promise(r=>setTimeout(r,600));
      }
      await braids('stop');
    }
    assert.ok(!readdirSync(f.root).includes('trace.txt'));
  }finally{await braids('stop');writeFileSync(file,good)}
});
test('a broken project list is explained, not hidden',async()=>{
  const file=join(home,'sources.json'),good=readFileSync(file);
  writeFileSync(file,'{');
  const r=await braids('start');
  writeFileSync(file,good);
  assert.equal(r.code,1);assert.match(r.out,/did not start[\s\S]*JSON/);
  for(const hide of ['desk',['desk',1],['desk','--']]){
    writeFileSync(file,JSON.stringify({...JSON.parse(good),hide}));
    const bad=await braids('start');
    writeFileSync(file,good);
    assert.equal(bad.code,1);assert.match(bad.out,/"hide" in sources\.json must be a list/);
  }
});
test('status and stop clear leftover copies, but not beside a running service',async()=>{
  const old=join(home,'tmp','braids-old123'),lay=()=>{mkdirSync(old);writeFileSync(join(old,'snapshot.db'),'x')};
  for(const verb of ['status','stop']){lay();await braids(verb);assert.deepEqual(readdirSync(join(home,'tmp')),[],verb)}
  await braids('start');lay();await braids('status');
  assert.equal(readdirSync(join(home,'tmp')).length,1,'a running service is left alone');
  await braids('stop');assert.deepEqual(readdirSync(join(home,'tmp')),[]);
});
test('two starts at once leave one service',async()=>{
  const both=await Promise.all([braids('start'),braids('start')]);
  assert.deepEqual(both.map(r=>r.code),[0,0],both.map(r=>r.out).join('\n'));
  assert.deepEqual(both.map(r=>r.out.split(' Task braids')[0]).sort(),['Already running, nothing changed.','Started.'],'only one of them started it');
  assert.match((await braids('status')).out,/^Running\./);
  assert.match((await braids('stop')).out,/^Stopped\./);
});
test('another program on the port learns no key, feeds nothing and is left alone',async()=>{
  const seen=[];
  const other=createServer((q,r)=>{seen.push(q.headers['x-braids']);r.end(JSON.stringify({index:0,names:['Fake'],tasks:[],events:[]}))});
  await new Promise(done=>other.listen(port,'127.0.0.1',done));
  try{
    await assert.rejects(fetchSnapshot({index:0,revision:''},undefined,to),/unavailable/);
    const key=readFileSync(join(home,'panel.key'),'utf8');
    assert.ok(seen.length&&seen.every(h=>!h.includes(key)));
    for(const verb of ['start','stop','status']){
      const r=await braids(verb);
      assert.equal(r.code,3,verb);assert.match(r.out,/used by another program/);
    }
    assert.ok(other.listening);
    let touched=0;other.on('connection',()=>touched++);
    for(const verb of ['start','stop','status'])await braids(verb);
    assert.equal(touched,0,'the command never connects to a program that is not ours');
  }finally{other.closeAllConnections();await new Promise(done=>other.close(done))}
});
test('only this account and SYSTEM can open the private folder',{skip:process.platform!=='win32'},()=>{
  const acl=execFileSync('icacls.exe',[join(home,'panel.key')],{encoding:'utf8'}).replace(join(home,'panel.key'),'');
  assert.equal(acl.split('\n').filter(l=>/:\(/.test(l)).length,2,acl);
  assert.doesNotMatch(acl,/Sandbox|Users|Everyone/i);
});
test('rights that others were given directly are taken away, and keys they could read are replaced',{skip:process.platform!=='win32'},async()=>{
  const icacls=(...args)=>execFileSync('icacls.exe',args,{encoding:'utf8'});
  const entries=path=>icacls(path).replace(path,'').split('\n').filter(l=>/:\(/.test(l)).length;
  const read=name=>readFileSync(join(home,name),'utf8');
  await braids('stop');
  const keys=[read('panel.key'),read('web.key')];
  // Administrators on the folder gives the key files what they had on GitHub's
  // computer. Everyone is on one file only, so the folder's rights do not matter to it.
  icacls(home,'/grant','*S-1-5-32-544:(OI)(CI)F','*S-1-5-32-546:(OI)(CI)R');
  icacls(join(home,'sources.json'),'/grant','*S-1-1-0:R');
  // An account that no longer exists, which icacls can neither add nor remove.
  execFileSync(join(process.env.SystemRoot,'System32','WindowsPowerShell','v1.0','powershell.exe'),['-NoProfile','-NonInteractive','-Command',
    "$ErrorActionPreference='Stop';$d=New-Object IO.DirectoryInfo $env:BRAIDS_TEST;$a=$d.GetAccessControl('Access');"+
    "$a.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule((New-Object Security.Principal.SecurityIdentifier 'S-1-5-21-9-9-9-1234'),'Read','ContainerInherit,ObjectInherit','None','Allow')));$d.SetAccessControl($a)"],
    {env:{...process.env,BRAIDS_TEST:home}});
  assert.deepEqual([entries(home),entries(join(home,'panel.key')),entries(join(home,'sources.json'))],[5,5,6]);
  let r=await braids('start');
  assert.equal(r.code,0,r.out);
  for(const path of [home,...['panel.key','web.key','sources.json','service.pid','tmp'].map(n=>join(home,n))])assert.equal(entries(path),2,icacls(path));
  const fresh=[read('panel.key'),read('web.key')];
  assert.ok(fresh[0]!==keys[0]&&fresh[1]!==keys[1],'both keys are new');
  await braids('stop');
  icacls(join(home,'web.key'),'/grant','*S-1-1-0:R');
  r=await braids('start');
  assert.equal(r.code,0,r.out);assert.equal(entries(join(home,'web.key')),2);
  const kept=read('web.key');
  assert.ok(kept!==fresh[1],'a key that was open on its own is new too');
  await braids('stop');
  await braids('start');
  assert.ok(read('web.key')===kept,'a key nobody else could read stays');
  await braids('stop');
});
test('it refuses to start when the rights cannot be corrected or checked',{skip:process.platform!=='win32'},async()=>{
  const file=join(home,'stubborn.txt');
  writeFileSync(file,'x');
  // The owner may read this file but not change its rights.
  execFileSync('icacls.exe',[file,'/inheritance:r','/grant:r','*S-1-1-0:R','*S-1-3-4:R']);
  try{
    const r=await braids('start');
    // An elevated administrator may be able to correct it all the same.
    if(r.code===0)confirmPrivate(home);
    else{
      assert.match(r.out,/It did not start\.\nOther accounts can open the private folder[^]*stubborn\.txt: /);
      assert.equal((await braids('status')).code,1);
    }
    await braids('stop');
    execFileSync('icacls.exe',[join(home,'web.key'),'/grant','*S-1-1-0:R']);
    assert.throws(()=>confirmPrivate(home),/Other accounts can open[^]*web\.key: WD/);
  }finally{rmSync(file,{force:true})}
  const root=process.env.SystemRoot;
  process.env.SystemRoot=join(f.root,'no-tools');
  try{assert.throws(()=>preparePrivate(home),/no-tools/)}finally{process.env.SystemRoot=root}
});
const windows={skip:process.platform!=='win32'};
const rights=path=>execFileSync('icacls.exe',[path],{encoding:'utf8'}).replace(path,'').split('\n').filter(l=>/:\(/.test(l)).map(l=>l.trim()).join('\n');
const grant=(path,...who)=>execFileSync('icacls.exe',[path,'/grant',...who]);
test('nothing in tmp stays open to another account, at any depth, and nothing there is lost',windows,async()=>{
  await braids('start');await braids('stop');
  const deep=join(home,'tmp','one','two'),own=join(home,'tmp','braids-shared');
  mkdirSync(deep,{recursive:true});mkdirSync(own);
  const all=[join(home,'tmp','loose.txt'),join(deep,'loose é.txt'),join(own,'notes.txt')];
  for(const path of all){writeFileSync(path,'kept');grant(path,'*S-1-1-0:R')}
  grant(deep,'*S-1-5-32-544:(OI)(CI)F');
  execFileSync('attrib.exe',['+h','+s',all[1]]);
  try{
    const key=readFileSync(join(home,'web.key'),'utf8'),r=await braids('start');
    assert.equal(r.code,0,r.out);
    for(const path of [...all,deep])assert.equal(rights(path).split('\n').length,2,path+'\n'+rights(path));
    await braids('stop');
    for(const path of all)assert.equal(readFileSync(path,'utf8'),'kept',path);
    assert.ok(readFileSync(join(home,'web.key'),'utf8')===key,'the keys were not open');
  }finally{await braids('stop');for(const name of ['one','braids-shared','loose.txt'])rmSync(join(home,'tmp',name),{recursive:true,force:true})}
});
// Every case has something outside that must stay exactly as it is, and another
// account on the private folder that must still be there: nothing was changed.
test('a link, a file with two names or the wrong kind of entry stops the start before anything changes',windows,async()=>{
  const outside=join(f.root,'outside'),inner=join(outside,'braids-abcdef'),file=join(outside,'file.txt');
  mkdirSync(inner,{recursive:true});
  for(const path of [file,join(inner,'snapshot.db')]){writeFileSync(path,'{"projects":[]}');grant(path,'*S-1-1-0:R')}
  const state=()=>[outside,file,inner,join(inner,'snapshot.db'),home].map(p=>rights(p)).join('\n')+readFileSync(file)+readFileSync(join(inner,'snapshot.db'));
  const junction=p=>symlinkSync(outside,p,'junction');
  const byVolume=(to,p)=>{
    const drive=parse(realpathSync.native(to)).root,volume=execFileSync('mountvol.exe',[drive,'/L'],{encoding:'utf8'}).trim();
    execFileSync('cmd.exe',['/d','/c','mklink','/J',p,volume+realpathSync.native(to).slice(drive.length)]);
    assert.ok(!lstatSync(p).isSymbolicLink());
  };
  const cases=[
    ['tmp',junction,/is a link to another place/],
    ['tmp',p=>writeFileSync(p,'x'),/is not a folder/],
    ['sources.json',p=>linkSync(file,p),/more than one name/],
    ['sources.json',junction,/is a link to another place/],
    ['panel.key',p=>linkSync(file,p),/more than one name/],
    ['web.key',p=>mkdirSync(p),/is not a file/],
    ['web.key',junction,/is a link to another place/],
    ['service.log',p=>linkSync(file,p),/more than one name/],
    [join('tmp','deeper'),junction,/is a link to another place/],
    [join('tmp','gone'),p=>symlinkSync(join(f.root,'nowhere'),p,'junction'),/is a link to another place/],
    [join('tmp','gone'),p=>{mkdirSync(join(f.root,'nowhere'));byVolume(join(f.root,'nowhere'),p);rmdirSync(join(f.root,'nowhere'))},/is a link to another place/],
    // By the number of the volume: lstat calls this an ordinary folder.
    [join('tmp','volume'),p=>byVolume(outside,p),/is a link to another place/],
  ];
  grant(home,'*S-1-5-32-546:(OI)(CI)R');
  try{
    for(const [name,make,why] of cases){
      const path=join(home,name),aside=join(f.root,'aside'),had=existsSync(path);
      if(had)renameSync(path,aside);
      try{
        make(path);
        const before=state();
        const r=await braids('start');
        assert.equal(r.code,1,name+': '+r.out);
        assert.match(r.out,/^It did not start\.\nTask braids does not use its private folder as it is: /);
        assert.ok(r.out.includes(path),r.out);assert.match(r.out,why);assert.match(r.out,/Then start again\./);
        for(const verb of ['status','stop'])await braids(verb);
        assert.equal(state(),before,name);
      }finally{
        // Removes the link and not what it leads to.
        try{rmdirSync(path)}catch{unlinkSync(path)}
        if(had)renameSync(aside,path);
      }
    }
    // The same for the private folder itself.
    const real=join(f.root,'real');
    renameSync(home,real);
    mkdirSync(join(real,'tmp','braids-abc123'));
    try{
      for(const make of [()=>symlinkSync(real,home,'junction'),()=>byVolume(real,home)]){
        make();
        try{
          const r=await braids('start');
          await braids('stop');
          assert.equal(r.code,1,r.out);assert.match(r.out,/is a link to another place/);
          assert.ok(existsSync(join(real,'tmp','braids-abc123')));
        }finally{rmdirSync(home)}
      }
    }finally{renameSync(real,home)}
  }finally{execFileSync('icacls.exe',[home,'/remove','*S-1-5-32-546'])}
  const r=await braids('start');
  assert.equal(r.code,0,r.out);
  await braids('stop');
  assert.deepEqual(readdirSync(join(home,'tmp')),[]);
});
test('clearing leftovers never goes through a link',windows,async()=>{
  const outside=join(f.root,'outside2'),inner=join(outside,'braids-abcdef'),tmp=join(home,'tmp');
  mkdirSync(inner,{recursive:true});writeFileSync(join(inner,'snapshot.db'),'kept');
  const kept=()=>assert.equal(readFileSync(join(inner,'snapshot.db'),'utf8'),'kept');
  rmdirSync(tmp);symlinkSync(outside,tmp,'junction');
  try{for(const verb of ['status','stop']){await braids(verb);kept()}sweep(home);kept()}
  finally{rmdirSync(tmp);mkdirSync(tmp)}
  // The link appears while the service runs, and the service is stopped.
  assert.equal((await braids('start')).code,0);
  rmdirSync(tmp);symlinkSync(outside,tmp,'junction');
  try{await braids('stop');kept()}finally{rmdirSync(tmp);mkdirSync(tmp)}
});
test('an access list names the others, however Windows writes them',()=>{
  const me='S-1-5-21-1-2-3-1001',admin='S-1-5-21-1-2-3-500';
  assert.deepEqual(strangers(`D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;${me})`,me),[]);
  assert.deepEqual(strangers(`D:AI(A;ID;FA;;;SY)(A;ID;FA;;;BA)(A;ID;FA;;;${me})(A;;FR;;;S-1-5-21-9-9-9-1005)`,me),['BA','S-1-5-21-9-9-9-1005']);
  assert.deepEqual(strangers('D:P(A;;FA;;;SY)(A;;FA;;;LA)',admin),[]);
  assert.deepEqual(strangers('D:P(A;;FA;;;SY)(A;;FA;;;LA)',me),['LA']);
  assert.deepEqual(strangers('D:NO_ACCESS_CONTROL',me),['WD']);
});
test('a fourth project opens, and its question shows from the first one until it is answered',async()=>{
  const g=fixture(),file=join(home,'sources.json'),good=readFileSync(file);
  try{
    writeFileSync(file,JSON.stringify({projects:[{name:'One',root:f.root},{name:'Two',root:f.root},{name:'Gone',root:join(f.root,'none')},{name:'Four',root:g.root}]}));
    assert.equal((await braids('start')).code,0);
    const read=index=>fetchSnapshot({index,revision:''},undefined,to);
    const four=await read(3);
    assert.equal(four.names[four.index],'Four');assert.equal(four.tasks.length,12);
    await assert.rejects(read(4),/unavailable/);
    const until=async want=>{
      for(let i=0;i<30;i++){if(JSON.stringify((await read(0)).asking)===JSON.stringify(want))return;await new Promise(r=>setTimeout(r,200))}
      assert.deepEqual((await read(0)).asking,want);
    };
    await until([0,0,null,0]);
    // g.db stays open, as when workctl writes while others hold the ledger.
    g.db.exec("UPDATE tasks SET state='in_review',summary='Question: Which one?' WHERE id='F'");
    await until([0,0,null,1]);
    g.db.exec("UPDATE tasks SET state='ready' WHERE id='F'");
    await until([0,0,null,0]);
  }finally{await braids('stop');writeFileSync(file,good);g.close()}
});
