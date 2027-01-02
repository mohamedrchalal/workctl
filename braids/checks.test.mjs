import {test} from 'node:test';
import assert from 'node:assert/strict';
import {existsSync,mkdtempSync,readFileSync,readdirSync,rmSync} from 'node:fs';
import {DatabaseSync} from 'node:sqlite';
import {tmpdir} from 'node:os';
import {dirname,join} from 'node:path';
import {createRequire} from 'node:module';
import vm from 'node:vm';
import {fixture} from './fixture.mjs';
import {readLedger,project,links,clean,digest} from './ledger.mjs';
import {openBytes} from './sqlite-file.mjs';
import {fit} from './server.mjs';
const {model,layout}=createRequire(import.meta.url)('./plugin/panel/layout.js');
function using(name,check){
  test(name,()=>{
    const f=fixture();
    try{check(f)}finally{f.close()}
  });
}
using('read-only WAL including committed tasks, no live DB or shared-memory writes',f=>{
  const hashes=()=>readdirSync(dirname(f.path)).map(n=>digest(readFileSync(dirname(f.path)+'/'+n)));
  const before=hashes();
  const first=readLedger(f.path);
  assert.equal(first.tasks.length,12);
  assert.deepEqual(hashes(),before);
  assert.equal(first,readLedger(f.path,first));
  f.db.exec('BEGIN; DELETE FROM tasks');
  assert.equal(readLedger(f.path).tasks.length,12);
  f.db.exec('ROLLBACK');
  f.add('ADDED','New','ready',[]);
  assert.equal(readLedger(f.path,first).tasks.length,13);
});
using('fenced review, task expiry, branch, multi-strand, dependency and parent truth',f=>{
  const result=project(readLedger(f.path),f.now),graph=model(result.tasks,f.now);
  const get=id=>graph.byId.get(id);
  assert.equal(get('TIMEOUT').status,'Expired');
  assert.equal(get('REVIEW').status,'Review claimed');
  assert.deepEqual(get('MISSING').wait,['GONE']);
  assert.deepEqual(get('PARENT').children,['CHILD']);
  assert.equal(get('E').wait.length,4);
  assert.equal(result.events[0].pending,true); // made up for this test: workctl 0.2.0 writes no question events
  const tree=layout(graph,'A');
  assert.equal(tree.nodes.find(n=>n.list[0].segment==='Design').active.length,3);
  assert.equal(tree.nodes.flatMap(n=>n.active).length,4);
  assert.ok(tree.edges.every(e=>e.b.y<e.a.y));
  assert.equal(layout(graph,'PARENT').edges[0].kind,'parent');
  f.db.exec('UPDATE integration_leases SET task_fence=0');
  assert.equal(project(readLedger(f.path),f.now).tasks.find(t=>t.id==='REVIEW').expires,null);
  const expired=model(project(readLedger(f.path),f.now+2000).tasks,f.now+2000);
  assert.equal(expired.byId.get('A').active,false);
});
using('takeover, release, waiting then unblocked, empty',f=>{
  const graph=()=>model(project(readLedger(f.path),f.now).tasks,f.now);
  f.db.exec("UPDATE tasks SET agent='New',fence_token=2 WHERE id='B'");
  assert.equal(graph().byId.get('B').agent,'New');
  f.db.exec("UPDATE tasks SET state='ready',agent=NULL,lease_expires_at=NULL WHERE id='B'");
  const b=graph().byId.get('B');
  assert.equal(b.active,false);assert.ok(b.conflicts.length);
  f.db.exec("UPDATE tasks SET state='done' WHERE id IN ('A','B','C','D')");
  assert.equal(graph().byId.get('E').wait.length,0);
  f.db.exec('DELETE FROM tasks');
  assert.equal(layout(graph()),null);
});
using('cycles, missing references and bounded 2000-task chains',f=>{
  f.add('X','Cycle','ready',['Y']);f.add('Y','Cycle','ready',['X']);
  for(let i=0;i<2000;i++)f.add('N'+i,'Chain','ready',i?['N'+(i-1)]:[]);
  const graph=model(project(readLedger(f.path),f.now).tasks,f.now);
  assert.ok(layout(graph,'X').cycle);
  assert.equal(layout(graph,'N1300').size,70);
  assert.ok(layout(graph,'N1300').truncated);
});
using('future schema is rejected',f=>{
  f.db.exec('PRAGMA user_version=99');
  assert.throws(()=>readLedger(f.path),/format/);
});
test('private locations and credential filtering',()=>{
  assert.doesNotMatch(clean('foo C:\\private\\test; password=foo123; https://invalid.test/secret'),/test|foo123|https/);
});
using('a task stays with the agent that asked, until the record names somebody else',f=>{
  const a='0f8fad5b-d9cb-469f-a165-70867728950e',b='1f8fad5b-d9cb-469f-a165-70867728950e',at=()=>links(readLedger(f.path),f.now);
  const set=(state,agent,summary,expiry=f.now+900)=>f.db.prepare("UPDATE tasks SET state=?,agent=?,summary=?,lease_expires_at=?,fence_token=1 WHERE id='F'").run(state,agent,summary,expiry);
  const review=(agent,until,phase='claimed')=>{f.db.exec("DELETE FROM integration_leases WHERE task_id='F'");if(agent)f.db.prepare("INSERT INTO integration_leases VALUES('F',?,?,?,1)").run(agent,phase,until)};
  set('claimed','ann@'+a.toUpperCase(),'');assert.deepEqual(at(),[[a,['F']]]);
  f.event('F','task_finished','ann@'+a.toUpperCase(),{});
  set('in_review','ann@'+a.toUpperCase(),'Question: blue?',f.now-5);assert.deepEqual(at(),[[a,['F']]],'also after the claim would have run out');
  set('in_review','ann@'+a.toUpperCase(),'Done. No question: all fine.');assert.deepEqual(at(),[],'a finished task without a question waits for nobody');
  set('in_review','ann@'+a,'Question: blue?');assert.deepEqual(at(),[],'the hand-off and the task must name the same agent');
  f.event('F','task_finished','ann@'+a,{});assert.deepEqual(at(),[[a,['F']]]);
  review('bob@'+b,f.now+900);assert.deepEqual(at(),[[b,['F']]],'the reviewer has it');
  review('bob@'+b,f.now-1);assert.deepEqual(at(),[],'a review that ran out names nobody');
  review('bob@'+b,f.now+900,'released');assert.deepEqual(at(),[[a,['F']]],'given back');
  review();set('ready',null,'Question: blue?');assert.deepEqual(at(),[],'reopened');
  set('claimed','bob@'+b,'Question: blue?');assert.deepEqual(at(),[[b,['F']]],'claimed by somebody else');
});
test('nothing here can read Orca’s mail or start a program',()=>{
  const dir=new URL('./',import.meta.url),read=p=>readFileSync(new URL(p,dir),'utf8');
  for(const p of ['server.mjs','ledger.mjs','sqlite-file.mjs','plugin/client.mjs','plugin/worker.mjs','plugin/waiting.mjs','plugin/panel/app.js','plugin/panel/browser.js','plugin/panel/layout.js'])
    assert.doesNotMatch(read(p),/child_process|orchestration|gate-list|\bmail|\bs\.run\b|run_/i,p);
  assert.doesNotMatch(read('braids.mjs')+read('private-folder.mjs'),/orchestration|gate-list|\bmail/i);
});
using('a long task ID keeps the project online and whole',f=>{
  const id='T-SHOW-THE-WHOLE-NAME-OF-A-TASK-EVEN-WHEN-IT-IS-A-VERY-LONG-ONE';
  f.add(id,'Plan','ready',['ROOT']);f.add('AFTER','Plan','ready',[id]);f.event(id,'task_added',null,{});
  const data=project(readLedger(f.path),f.now);
  assert.ok(data.tasks.some(t=>t.id===id));
  assert.deepEqual(data.tasks.find(t=>t.id==='AFTER').deps,[id]);
  assert.equal(data.events[0].task,id);
  f.add('bad\u202eid','Plan','ready',[]);
  assert.throws(()=>readLedger(f.path),/identifier/);
});
test('private text in more shapes is filtered, ordinary text is not',()=>{
  for(const [text,secret] of [['{"token":"abc123def"}','abc123'],["'password': 'hunter2'",'hunter2'],['password is hunter2','hunter2'],
    ['postgres://admin:hunter2@localhost/db','hunter2'],['see /c/Users/sample/notes.txt','sample'],['/mnt/c/Users/sample/x','sample'],
    ['~/.ssh/id_ed25519','ssh'],['%APPDATA%\\orca\\x','orca'],['$env:TEMP\\report','report'],['Authorization: Basic dXNlcjpw','dXNl'],
    ['-H "x-api-key: q1w2e3"','q1w2'],['mail person@example.com now','person'],['ghp_abcdefghijkl123','abcdef']])
    assert.ok(!clean(text).includes(secret),text+' => '+clean(text));
  for(const text of ['Rounds half up. Tests added.','Ratio 3:1, see src/panel/app.js','Question: Which colour?'])assert.equal(clean(text),text);
});

// What `workctl finish` leaves: the state, the summary and one event.
function finish(f,id,summary,agent='asker',time=f.now){
  if(!f.db.prepare('SELECT 1 FROM tasks WHERE id=?').get(id))f.add(id,'Ask','ready',['ROOT']);
  f.db.prepare("UPDATE tasks SET state='in_review',agent=?,summary=?,lease_expires_at=NULL WHERE id=?").run(agent,summary,id);
  f.db.prepare('INSERT INTO events VALUES(NULL,?,?,?,?,?)').run(id,'task_finished',agent,JSON.stringify({summary}),time);
}
const shown=(f,id)=>project(readLedger(f.path),f.now).tasks.find(t=>t.id===id);
using('only a hand-off that begins with "Question:" is a question',f=>{
  for(const [text,want] of [['Question: Blue or green?','Blue or green?'],['  question:Blue?','Blue?'],['Question:\nFirst line','First line']]){
    finish(f,'Q',text);assert.equal(shown(f,'Q').question?.text,want,text);
  }
  for(const text of ['Rounds half up. Tests added.','Done. Question: is this right?','Questions: none','Question 3 is solved','Question answered: blue','Open question: colour?','No question','"Question: x"','Question:','Question:   ',null]){
    finish(f,'Q',text);assert.equal(shown(f,'Q').question,undefined,String(text));
  }
  assert.equal(shown(f,'REVIEW').question,undefined,'an ordinary review');
});
using('a question clears when reopened, claimed, finished without one or done, and can come back',f=>{
  finish(f,'Q','Question: One?','first',f.now-60);
  assert.deepEqual(shown(f,'Q').question,{text:'One?',agent:'first',time:f.now-60});
  // workctl keeps the old summary after a reopen and a new claim.
  for(const state of ['ready','claimed','done']){
    f.db.prepare('UPDATE tasks SET state=?,lease_expires_at=? WHERE id=?').run(state,state==='claimed'?f.now+60:null,'Q');
    assert.equal(shown(f,'Q').question,undefined,state);
  }
  finish(f,'Q','Blue it is.');assert.equal(shown(f,'Q').question,undefined);
  finish(f,'Q','Question: Two?','second',f.now);
  assert.deepEqual(shown(f,'Q').question,{text:'Two?',agent:'second',time:f.now});
});
using('a question is no strand, stands in its own box and keeps the name of who asked',f=>{
  finish(f,'Q','Question: One?');finish(f,'R','Fine.');finish(f,'S','Fine.');
  const graph=()=>model(project(readLedger(f.path),f.now).tasks,f.now);
  let g=graph();
  assert.equal(g.byId.get('Q').active,false);assert.equal(g.byId.get('Q').status,'In review');
  const boxes=layout(g,'Q').nodes;
  assert.deepEqual(boxes.find(n=>n.list.some(t=>t.id==='Q')).list.map(t=>t.id),['Q']);
  assert.equal(boxes.find(n=>n.list.some(t=>t.id==='R')).list.length,2,'ordinary siblings still share a box');
  // A reviewer took it: that is a real lease, and the question stays open.
  f.db.prepare("INSERT INTO integration_leases VALUES('Q','Reader','claimed',?,1)").run(f.now+900);
  g=graph();
  assert.equal(g.byId.get('Q').status,'Review claimed');assert.equal(g.byId.get('Q').agent,'Reader');
  assert.equal(g.byId.get('Q').question.agent,'asker');
});
using('a question passes the private-text filter and the length limit, and says so',f=>{
  finish(f,'Q','Question: Is password=hunter2 right, or C:\\Users\\sample\\x, or person@example.com?');
  let q=shown(f,'Q').question;
  assert.doesNotMatch(JSON.stringify(q),/hunter2|sample|person@/);assert.equal(q.hidden,true);assert.equal(q.cut,undefined);
  finish(f,'Q','Question: '+'word '.repeat(100)+'token=abc123');
  q=shown(f,'Q').question;
  assert.ok(q.text.length<=400);assert.equal(q.cut,true);assert.doesNotMatch(JSON.stringify(shown(f,'Q')),/abc123/);
  finish(f,'Q','Question: Short and plain?');
  assert.deepEqual(Object.keys(shown(f,'Q').question),['text','agent','time']);
});
// The page's own scripts, without a browser. `port` stands for the tree's window.
function open({narrow=false,port=null,live=false}={}){
  const nothing=()=>{},find=s=>s==='.port'?port:null;
  const page=vm.createContext({window:{addEventListener:nothing,...(live?{orca:{plugin:{request:()=>new Promise(nothing)}}}:{})},document:{addEventListener:nothing,querySelector:find,querySelectorAll:()=>[]},
    matchMedia:()=>({matches:narrow}),setInterval:nothing,setTimeout:nothing,clearTimeout:nothing,AbortSignal,fetch:()=>new Promise(nothing)});
  for(const part of ['layout.js','browser.js','app.js'])vm.runInContext(readFileSync(new URL('./plugin/panel/'+part,import.meta.url),'utf8'),page);
  return page;
}
const load=(page,f)=>{page.data=JSON.stringify({online:true,...project(readLedger(f.path),Math.floor(Date.now()/1000))});vm.runInContext('state=JSON.parse(data);prepare()',page)};
const text=html=>html.replace(/<[^>]*>/g,' ').replace(/\s+/g,' ');
using('the page shows a question as plain text everywhere, with the words',f=>{
  const bad='<img src=x onerror=alert(1)>"\'&';
  finish(f,'Q','Question: '+bad+' '+'word '.repeat(100)+' token=abc','<b>asker</b>');
  const page=open();
  page.data=JSON.stringify({online:true,...project(readLedger(f.path),Math.floor(Date.now()/1000))});
  const views=vm.runInContext("state=JSON.parse(data);focus='Q';prepare();({requests:requests(),row:row(task('Q')),details:details(task('Q')),tree:tree()})",page);
  for(const [name,html] of Object.entries(views)){
    assert.match(html,/Needs your answer/,name);
    assert.doesNotMatch(html,/<img|<b>asker/,name);
  }
  for(const name of ['requests','details']){
    assert.match(views[name],/&lt;img src=x onerror=alert\(1\)&gt;&quot;&#39;&amp;/);
    assert.match(views[name],/No chat linked\. Answer in workctl\./);assert.match(views[name],/Shortened to the first 400 characters/);
    assert.match(views[name],/Parts that looked private are hidden/);assert.match(views[name],/Asked by &lt;b&gt;asker/);
    assert.doesNotMatch(views[name],/<(?:input|textarea|form|a)\b/);
  }
  assert.doesNotMatch(vm.runInContext("row(task('REVIEW'))+details(task('REVIEW'))",page),/Needs your answer/);
});

test('the reader gives the rows SQLite gives, for committed work only',()=>{
  let seed=7;const random=n=>(seed=seed*48271%2147483647)%n;
  for(const size of [512,1024,4096,65536]){
    const root=mkdtempSync(join(tmpdir(),'braid-test-')),path=join(root,'x.db'),db=new DatabaseSync(path),other=new DatabaseSync(path);
    try{
      db.exec('PRAGMA page_size='+size+'; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; PRAGMA cache_size=5; CREATE TABLE t(id INTEGER PRIMARY KEY,a TEXT,b REAL,c BLOB,d)');
      const value=()=>[()=>null,()=>'é🌲x'.repeat(random(size)),()=>random(9)-4,()=>-(2**47)+random(99),()=>2n**62n+BigInt(random(99)),()=>random(99)/7,()=>Buffer.alloc(random(size*3),random(255)),()=>0,()=>1][random(9)]();
      const put=n=>{for(let i=0;i<n;i++)db.prepare('INSERT OR REPLACE INTO t(id,a,b,c,d) VALUES(?,?,?,?,?)').run(random(4)?random(900):-random(2**31),'t'.repeat(random(size*4)),random(99)/4,Buffer.alloc(random(90),1),value())};
      const same=label=>{
        const read=openBytes(readFileSync(path),existsSync(path+'-wal')?readFileSync(path+'-wal'):Buffer.alloc(0));
        const get=other.prepare('SELECT * FROM t ORDER BY id');get.setReadBigInts(true);
        const want=get.all().map(r=>Object.values(r)),plain=v=>typeof v==='number'&&Number.isInteger(v)?BigInt(v):v instanceof Uint8Array?Buffer.from(v).toString('hex'):v;
        const got=[...read.rows(read.tables.get('t').root)].map(([id,row])=>[id,...row.slice(1)]);
        assert.ok(want.length>50);
        assert.deepEqual(got.map(r=>r.map(plain)),want.map(r=>r.map((v,i)=>i===2&&Number.isInteger(v)?BigInt(v):plain(v))),size+' '+label);
      };
      put(150);same('all in the -wal file');
      db.exec('PRAGMA wal_checkpoint(FULL)');same('checkpointed, old -wal kept');
      db.exec('DELETE FROM t WHERE id%3=0');put(30);same('new -wal over an old one');
      const earlier=digest(readFileSync(path+'-wal'));
      db.exec('BEGIN; DELETE FROM t WHERE id%2=0');put(120);
      assert.notEqual(digest(readFileSync(path+'-wal')),earlier,'unfinished work is in the file');
      same('unfinished work is ignored');
      db.exec('ROLLBACK');same('rolled back');put(20);same('written after a rollback');
      db.exec('PRAGMA wal_checkpoint(TRUNCATE)');same('empty -wal');
    }finally{db.close();other.close();rmSync(root,{recursive:true,force:true})}
  }
});
using('a column added later has its default, and a damaged file is refused',f=>{
  f.db.exec("ALTER TABLE tasks ADD COLUMN extra TEXT DEFAULT 'x'");
  assert.equal(readLedger(f.path).tasks.length,12);
  f.db.exec('PRAGMA wal_checkpoint(TRUNCATE)');
  const file=readFileSync(f.path);
  assert.throws(()=>openBytes(file.subarray(0,300),Buffer.alloc(0)),/Unreadable/);
  assert.throws(()=>[...openBytes(Buffer.concat([file.subarray(0,4096),Buffer.alloc(file.length-4096,255)]),Buffer.alloc(0)).rows(2)],/Unreadable/);
});
using('reading puts no copy of the ledger on the disk',f=>{
  assert.doesNotMatch(readFileSync(new URL('./ledger.mjs',import.meta.url),'utf8')+readFileSync(new URL('./sqlite-file.mjs',import.meta.url),'utf8'),/writeFile|mkdtemp|copyFile|createWriteStream|backup|VACUUM/i);
  const before=readdirSync(dirname(f.path));readLedger(f.path);
  assert.deepEqual(readdirSync(dirname(f.path)),before);
});
using('tree warnings stay beside the answer link, and other projects are named',f=>{
  finish(f,'Q','Question: One?');
  for(let i=0;i<90;i++)f.add('N'+i,'Chain','ready',i?['N'+(i-1)]:[]);
  for(const narrow of [false,true]){
    const page=open({narrow});load(page,f);
    vm.runInContext("names=['Garden','Cart','Shop']",page);
    const at=(asking,focus)=>{page.counts=asking;page.at=focus;return vm.runInContext("asking=counts;focus=at;tree().split('footline')[1]",page).split('data-op="branches"')[0]};
    const one=at([1,0,0],'N45');
    assert.match(text(one),/1 task needs your answer/);assert.match(text(one),/Large branch, only part is shown · \d+ waiting on dependencies · 1 expired/);
    assert.doesNotMatch(one,/\shidden\b/);assert.match(one,/<span class="keep">your answer<\/span>/);
    const two=text(at([1,1,0],'')),three=text(at([1,1,2],'')),away=(vm.runInContext('asks=[]',page),text(at([0,1,0],'')));
    if(narrow){assert.match(two,/Also 1 in Cart/);assert.match(three,/Also in 2 other projects/);assert.match(away,/Cart: 1 task needs/)}
    else assert.doesNotMatch(two,/Also/); // the project list is on screen
  }
});
using('a selected task in a very long branch is readable, and zoom stays on it',f=>{
  for(let i=0;i<90;i++)f.add('N'+i,'S-'+i,'ready',i?['N'+(i-1)]:[]);
  finish(f,'Q','Question: Where am I?');f.db.exec("UPDATE tasks SET depends_on='[\"N40\"]' WHERE id='Q'");
  for(const [cw,ch,narrow] of [[1040,700,false],[500,560,true],[320,480,true]]){
    const wheel={style:{}},canvas={getContext:()=>new Proxy({},{get:(o,k)=>o[k]??(()=>{}),set:()=>true})},port={clientWidth:cw,clientHeight:ch};
    const page=open({narrow,port});page.devicePixelRatio=1;
    page.document.querySelector=s=>s==='.port'?port:s==='#thread'?canvas:s==='.wheel'?wheel:s.startsWith('[data-op')?{}:null;
    load(page,f);
    const place=code=>{
      vm.runInContext(code,page);
      const [,x,y,s]=wheel.style.transform.match(/translate\((.+)px,(.+)px\) scale\((.+)\)/).map(Number),n=vm.runInContext('selected()',page);
      return {s,x:x+n.x*s,y:y+n.y*s};
    };
    const inside=p=>assert.ok(p.x>0&&p.x<cw&&p.y>0&&p.y<ch,JSON.stringify([cw,p]));
    const whole=place("focus='Q';treeData=layout(graph,focus,narrow());paint()");
    assert.ok(whole.s<.3,'the whole branch does not fit: '+whole.s);
    const p=place('land()');assert.ok(p.s>=.95,'readable: '+p.s);inside(p);
    for(const op of ['in','in','out','out','out'])inside(place("adjust('"+op+"')"));
    assert.equal(place("adjust('fit')").s,whole.s);
    for(let i=0;i<8;i++)inside(place("adjust('in')"));
  }
});
using('Expired and In review both find a review whose claim ran out',f=>{
  finish(f,'Q','Fine.');f.db.prepare("INSERT INTO integration_leases VALUES('Q','Reader','claimed',?,1)").run(f.now-60);
  const page=open();load(page,f);
  const found=filter=>{page.want=filter;return vm.runInContext("page='list';filter=want;limit=500;findRows()",page)};
  for(const filter of ['Expired','In review'])assert.match(text(found(filter)),/\bQ\b/,filter);
  assert.match(text(found('Expired')),/TIMEOUT/);
  assert.match(text(found('In review')),/REVIEW/);assert.doesNotMatch(text(found('In review')),/TIMEOUT/);
  assert.match(text(found('Review claimed')),/REVIEW/);assert.match(text(found('Claimed')),/\bA\b/);
});
using('a claim is called a claim, never work in progress',f=>{
  const page=open();load(page,f);
  const html=vm.runInContext("[tree(),activity(),...state.tasks.map(t=>row(t)+details(t)),...['source','list','branches','progress'].map(p=>{page=p;return other()})].join(' ')",page);
  assert.match(html,/Claimed/);assert.match(html,/A claim does not prove that an agent is running/);
  assert.doesNotMatch(html.replace(/class="[^"]*"/g,''),/\bWorking\b|\bReviewing\b|\bactive\b/i);
});
using('a waiting agent shows as plain text, tied to a task or on its own, and never as "none" when unknown',f=>{
  const page=open();load(page,f);
  assert.match(vm.runInContext('requests()',page),/shown only in the Task braids panel inside Orca/,'the browser says where to look');
  const inOrca=open({live:true});load(inOrca,f);
  const see=agents=>{inOrca.agentData=JSON.stringify(agents);return vm.runInContext("agents=JSON.parse(agentData);prepare();({requests:requests(),tree:tree(),row:row(task('A')),details:details(task('A')),free:row(task('B'))})",inOrca)};
  const one=(ref,tasks,extra={})=>({ref,agent:'claude',since:1798700000,workspace:'<img src=x>',tasks,opens:'workspace',...extra});
  const v=see({list:[one('r1',['A']),one('r2',[],{agent:'codex',opens:'terminal'})],counts:[2],partial:true,skipped:3,at:Date.now()});
  for(const html of [v.row,v.details,v.tree])assert.match(html,/Agent waiting/);
  assert.doesNotMatch(v.free,/Agent waiting/);
  assert.match(v.requests,/Claude in &lt;img[\s\S]*Open workspace[\s\S]*Task A[\s\S]*Not linked to a task[\s\S]*Codex[\s\S]*Open terminal/);
  assert.match(v.requests,/some agents may be missing\. 3 workspaces were not checked/);
  assert.match(see({list:[],counts:[0],skipped:1,at:Date.now()}).requests,/1 workspace was not checked/);
  const bare=see({list:[one('r1',['A'],{opens:''})],counts:[1],at:Date.now()});
  assert.doesNotMatch(bare.requests+bare.details,/data-op="reach"/);assert.match(bare.requests,/Look for this workspace in Orca’s sidebar/);
  // Old: said with its time, and it marks and counts nothing.
  const old=see({list:[one('r1',['A'])],counts:[1],at:Date.now()-16000});
  assert.match(old.requests,/This is an old reading, from \d[\s\S]*Agent was waiting/);assert.match(old.tree,/Agents: old reading from \d/);
  assert.doesNotMatch(old.row+old.details+old.tree+old.requests,/Agent waiting|agent is waiting/);
  const gone=see({list:[one('r1',['A'])],counts:[1],at:Date.now()-61000});
  assert.match(gone.requests,/has not answered since/);assert.doesNotMatch(gone.requests+gone.tree+gone.row,/cart|img|was waiting|Agent waiting/);
  assert.doesNotMatch(v.requests+v.details,/<img|<input|approve|deny/i);
  assert.match(see({list:[],counts:[0],partial:false,at:Date.now()}).requests,/No agent is waiting in the workspaces that were checked/);
  for(const [state,words] of [[{unavailable:true},/did not say/],[{pending:true},/Asking Orca/]]){
    const text=see(state).requests;assert.match(text,words);assert.doesNotMatch(text,/No agent is/);
  }
});
test('a very large project loses its least useful text and says so, never a task or a mark',()=>{
  const make=(n,asks)=>({tasks:Array.from({length:n},(_,i)=>({id:'TASK-'+i,title:'A title of the usual length '+i,segment:'S'+i%9,state:i<asks?'in_review':'done',agent:'a',deps:[],conflicts:[],
    summary:i<asks?'':'s'.repeat(300),...(i<asks?{question:{text:'q'.repeat(400),agent:'a',time:1}}:{})})),events:Array.from({length:2500},(_,i)=>({id:i,task:'TASK-1',type:'task_finished',agent:'a',time:1,text:'e'.repeat(200)}))});
  const small=fit(make(50,5));
  assert.deepEqual(small.left,[]);assert.equal(small.tasks[0].question.text.length,400);
  for(const [n,asks] of [[2500,0],[2500,600],[3500,1500]]){
    const before=make(n,asks),after=fit(before);
    assert.ok(Buffer.byteLength(JSON.stringify(after))<=850000);
    assert.ok(after.left.length);assert.equal(after.tasks.length,n);
    assert.equal(after.tasks.filter(t=>t.question).length,asks,'every mark stays');
    assert.equal(after.left[0],'handoffs of done tasks');
  }
  const page=open();page.data=JSON.stringify({online:true,...fit(make(3500,1500))});
  const html=vm.runInContext("state=JSON.parse(data);prepare();page='source';other()+tree()+details(task('TASK-3400'))",page);
  assert.match(text(html),/leaves out: handoffs of done tasks/);assert.match(text(html),/some text left out/);assert.match(text(html),/Left out, because this project is very large/);
  assert.throws(()=>fit(make(20000,0)),/Limit/);
});
