import {DatabaseSync} from 'node:sqlite';
import {mkdtempSync,mkdirSync,rmSync} from 'node:fs';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import {createInterface} from 'node:readline';
import {pathToFileURL} from 'node:url';
import {start} from './server.mjs';

export function fixture(){
  const root=mkdtempSync(join(tmpdir(),'braid-test-'));
  const path=join(root,'.git','workctl.db');
  mkdirSync(join(root,'.git'));
  const db=new DatabaseSync(path);
  db.exec("PRAGMA journal_mode=WAL; CREATE TABLE tasks(id TEXT PRIMARY KEY,title,segment,state,agent,lease_expires_at,depends_on,allow_hotspot,scope_paths,fence_token,summary,updated_at,parent_id); CREATE TABLE events(id INTEGER PRIMARY KEY,task_id,event_type,agent,payload,created_at); CREATE TABLE integration_leases(task_id,agent,phase,expires_at,task_fence)");
  const now=Math.floor(Date.now()/1000);
  const add=(id,segment,state,deps,agent=null,parent=null,expiry=agent?now+1800:null)=>{
    db.prepare('INSERT INTO tasks VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)').run(id,id==='E'?'A long title '.repeat(45)+'<img src=x onerror=alert(1)>':segment+' / '+id,segment,state,agent,expiry,JSON.stringify(deps),0,JSON.stringify([segment+'/**']),1,'',now,parent);
  };
  add('ROOT','Plan','done',[]);
  add('A','Design','claimed',['ROOT'],'Robin');
  add('B','Design','claimed',['ROOT'],'Jade');
  add('C','Design','claimed',['ROOT'],'Kai');
  add('D','Build','claimed',['ROOT'],'River');
  add('E','Review','ready',['A','B','C','D']);
  add('F','Finish','ready',['E']);
  add('PARENT','Parent','ready',[]);
  add('CHILD','Child','ready',[],null,'PARENT');
  add('MISSING','Orphan','ready',['GONE']);
  add('TIMEOUT','Old','claimed',[],'Past',null,now-4);
  add('REVIEW','Review','in_review',[]);
  db.prepare("INSERT INTO integration_leases VALUES('REVIEW','Reader','checking',?,1)").run(now+900);
  const event=(id,kind,agent,data)=>db.prepare('INSERT INTO events VALUES(NULL,?,?,?,?,?)').run(id,kind,agent,JSON.stringify(data),Math.floor(Date.now()/1000));
  event('ROOT','task_done','Writer',{});
  event('A','task_claimed','Robin',{});
  event('B','task_question','Jade',{question:'Which example should the fixture use?',status:'pending'});
  return {root,path,db,now,add,event,close(){db.close();rmSync(root,{recursive:true,force:true})}};
}
if(process.argv[1]&&import.meta.url===pathToFileURL(process.argv[1]).href){
  const f=fixture(),db=f.db;
  const server=start({projects:[{name:'Test ledger',root:f.root,fixture:true}]},{port:Number(process.argv[2]||63942),home:join(f.root,'private')});
  const input=createInterface({input:process.stdin});
  const actions={
    takeover(){db.exec("UPDATE tasks SET agent='Maple', fence_token=2 WHERE id='A'");f.event('A','task_claimed','Maple',{})},
    release(){db.exec("UPDATE tasks SET agent=NULL,state='ready',lease_expires_at=NULL WHERE id='A'");f.event('A','task_reopened','Maple',{})},
    finish(){db.exec("UPDATE tasks SET agent=NULL,state='done',lease_expires_at=NULL WHERE id='D'");f.event('D','task_done','River',{})},
    expire(){db.exec("UPDATE tasks SET lease_expires_at=unixepoch()+8 WHERE id='C'")},
    offline(){db.exec('PRAGMA user_version=99')},
    online(){db.exec('PRAGMA user_version=0')},
    empty(){db.exec('DELETE FROM integration_leases; DELETE FROM events; DELETE FROM tasks')},
    stop(){input.close();server.close();f.close()}
  };
  console.log('fixture ready');
  input.on('line',line=>{if(Object.hasOwn(actions,line.trim())){actions[line.trim()]();console.log(line.trim())}});
}
