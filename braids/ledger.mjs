import {DatabaseSync} from 'node:sqlite';
import {existsSync, readFileSync, lstatSync} from 'node:fs';
import {createHash} from 'node:crypto';
import {openBytes} from './sqlite-file.mjs';

export const digest = data => createHash('sha256').update(data).digest('hex');
export function clean(value, limit=340) {
  return String(value ?? '').replace(/[\x00-\x1f\x7f\u202a-\u202e\u2066-\u2069]+/g,' ')
    .replace(/\b[a-z][a-z0-9+.-]*:\/\/\S+|\b(?:file|ssh):\S+|(?:\b[a-z]:[\\/]|\\\\|~[\\/]|%\w+%[\\/]|\$(?:env:)?\w+[\\/]|(?:\/mnt)?(?:\/[a-z])?\/(?:home|Users|root|tmp|var)\/)[^,;|]*/gi,'[private location]')
    .replace(/(?:\b(?:api[-_ ]?key|secret|password|passphrase|token|authorization|cookie|bearer|claim[-_ ]?token|review[-_ ]?token)\b["']?\s*[:= ]\s*|--(?:claim|review)\s+)\S+[^,;]*/gi,'[private]')
    .replace(/\b(?:sk-|gh[pousr]_|xox[baprs]-|AKIA|eyJ)[a-zA-Z0-9._-]{8,}|\b[a-zA-Z0-9_-]{36,}\b|[\w.+-]+@[\w.-]+\.\w+/g,'[private]')
    .trim().slice(0,limit);
}
// workctl's guide: "If you have a question for the user, begin the summary with
// `Question: `." The same match as workctl's own dashboard, and some text must
// follow. `finish` replaces the summary, so it is always the newest hand-off.
// It stays there after a reopen, so the task must also still be in review.
const asked=t=>t.state==='in_review'?/^\s*Question:\s*(\S[\s\S]*)/i.exec(t.summary??'')?.[1]:undefined;
function question(t) {
  const raw=asked(t),text=clean(raw,400);
  if(!text)return;
  const full=clean(raw,Infinity);
  return {text,agent:agentName(t.handoff?.agent??t.agent),time:t.handoff?.created_at??null,
    ...(full.length>text.length?{cut:true}:{}),...(full.includes('[private')&&!raw.includes('[private')?{hidden:true}:{})};
}
// An agent can add its session to its name when it claims: "claude-1@<session ID>".
// That recorded ID is the only thing that ties an Orca agent to a task.
const SESSION=/^(.+)@([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12})$/i;
const agentName=v=>clean(SESSION.exec(v??'')?.[1]??v,96);
// Whose task it is now, by workctl's own record: the reviewer, or the agent with
// the claim, while that has not run out. A task that ends in a question stays with
// the agent that asked, until somebody reviews, reopens or claims it.
function holder(t,now) {
  if(t.review)return t.review.expires_at>now?t.review.agent:null;
  if(t.state==='claimed')return t.expiry>now?t.agent:null;
  return asked(t)&&t.handoff?.agent===t.agent?t.agent:null;
}
export function links(raw,now) {
  const found=new Map();
  for(const t of raw.tasks) {
    const id=SESSION.exec(holder(t,now)??'')?.[2].toLowerCase();
    if(id)found.set(id,[...found.get(id)??[],t.id]);
  }
  return [...found];
}
// Same characters as workctl's own rule for task IDs. An ID is shown whole, so
// it must be plain, but a long one is not a secret.
const plainId=id=>typeof id==='string'&&/^[A-Za-z0-9][\w.-]{0,127}$/.test(id);
function file(path) {
  const s=lstatSync(path);
  if(!s.isFile() || s.size>64*1024*1024) throw Error('Unsafe source');
  return readFileSync(path);
}
function capture(path) {
  if(existsSync(path+'-journal')) throw Error('Unfinished transaction');
  const db=file(path), wal=existsSync(path+'-wal') ? file(path+'-wal') : Buffer.alloc(0);
  if(!db.length || existsSync(path+'-journal')) throw Error('Incomplete source');
  return {db,wal,hash:digest(db)+digest(wal)};
}

// SQLite can create shared-memory files even on a read-only WAL connection, and
// a copy on disk can outlive a crash. So SQLite never opens the live ledger and
// nothing is written: a stable pair of files is read into memory, and the rows
// of the three tables go into a database that exists only in memory.
function inMemory(files) {
  const file=openBytes(files.db,files.wal);
  if(![0,1].includes(file.version)) throw Error('Unknown format');
  const db=new DatabaseSync(':memory:',{allowExtension:false,enableForeignKeyConstraints:false});
  try {
    db.exec('PRAGMA trusted_schema=OFF; PRAGMA ignore_check_constraints=ON; PRAGMA temp_store=MEMORY; BEGIN');
    for(const name of ['tasks','events','integration_leases']) {
      const table=file.tables.get(name);
      if(!table)continue;
      if(!/^CREATE TABLE\b/i.test(table.sql)) throw Error('Unknown format');
      db.prepare(table.sql).run(); // prepare takes one statement only
      const columns=db.prepare(`PRAGMA table_xinfo(${name})`).all();
      if(columns.some(c=>c.hidden)) throw Error('Unknown format');
      const keys=columns.filter(c=>c.pk),alias=keys.length===1&&/^INTEGER$/i.test(keys[0].type)?keys[0].cid:-1;
      // A row can be older than a column. SQLite then uses the column's default.
      const insert=[];
      for(const [id,row] of file.rows(table.root)) {
        if(row.length>columns.length) throw Error('Unknown format');
        if(alias>=0&&row[alias]===null)row[alias]=id;
        (insert[row.length]??=db.prepare(`INSERT INTO ${name}(${columns.slice(0,row.length).map(c=>'"'+c.name.replaceAll('"','""')+'"')}) VALUES(${row.map(()=>'?')})`)).run(...row);
      }
    }
    db.exec('COMMIT; PRAGMA query_only=ON');
    return {db,version:file.version};
  } catch(e) {db.close();throw e}
}
export function readLedger(path,previous) {
  const first=capture(path);
  if(previous?.hash===first.hash) return previous;
  const snap=capture(path);
  if(first.hash!==snap.hash) throw Error('Source changed');
  const {db,version}=inMemory(snap);
  try {
    const rows=s=>db.prepare(s).all();
    const tables=new Set(rows("SELECT name FROM sqlite_schema WHERE type='table'").map(x=>x.name));
    if(!tables.has('tasks')||!tables.has('events')) throw Error('Missing ledger');
    const hasParent=rows('pragma table_info(tasks)').some(x=>x.name==='parent_id');
    const tasks=rows('SELECT id,title,state,segment,agent,lease_expires_at AS expiry,depends_on,allow_hotspot,scope_paths,fence_token,summary,updated_at AS updated'+(hasParent?',parent_id':'')+' FROM tasks ORDER BY updated_at DESC,id');
    const reviews=tables.has('integration_leases')?rows("SELECT task_id,agent,expires_at,task_fence,phase FROM integration_leases WHERE phase NOT IN ('released','published')"):[];
    const count=rows('SELECT count(*) n FROM events')[0].n;
    const events=rows('SELECT id,task_id,event_type,agent,created_at,payload FROM events ORDER BY id DESC LIMIT 2500').map(e=>{
      if(!Number.isSafeInteger(e.id)||!Number.isSafeInteger(e.created_at))throw Error('Invalid event');
      let data={};
      try { data=JSON.parse(e.payload) || {} } catch {}
      const type=clean(e.event_type,64);
      const text=type==='task_finished'?data.summary:type==='task_reopened'?data.reason:
        /^(question|task_question|request|permission_request|direct_message|task_blocked)$/.test(type)?data.question||data.message||data.reason:'';
      return {id:e.id,task:plainId(e.task_id)?e.task_id:clean(e.task_id,128),type,agent:agentName(e.agent),time:e.created_at,
        ...(text?{text:clean(text,240)}:{}),...(data.status==='pending'?{pending:true}:{})};
    });
    for(const t of tasks) {
      t.deps=JSON.parse(t.depends_on);
      t.paths=JSON.parse(t.scope_paths);
      if(![t.deps,t.paths].every(list=>Array.isArray(list)&&list.every(x=>typeof x==='string'))) throw Error('Invalid ledger');
      if(!plainId(t.id) || !t.deps.every(plainId)) throw Error('Unsafe identifier');
      if(t.state==='claimed' && !Number.isSafeInteger(t.expiry)) throw Error('Unknown lease');
    }
    const handoff=db.prepare("SELECT agent,created_at FROM events WHERE task_id=? AND event_type='task_finished' ORDER BY id DESC LIMIT 1");
    for(const t of tasks)if(asked(t))t.handoff=handoff.get(t.id);
    for(const review of reviews) {
      if(!Number.isSafeInteger(review.expires_at)||!['claimed','checking','verified'].includes(review.phase)) throw Error('Unknown review');
      const t=tasks.find(t=>t.id===review.task_id);
      if(t && t.fence_token===review.task_fence && t.state==='in_review') t.review=review;
    }
    return {hash:snap.hash,version,hasParent,tasks,count,events};
  } finally {
    db.close();
  }
}

// Conservative ledger-only overlap signals. Checkout recovery and branch
// safety belong to workctl. Never infer that any task is claimable.
function overlaps(left,right) {
  const split=s=>s.replaceAll('\\','/').toLowerCase().split('/');
  function compare(a,b) {
    const seen=new Set();
    function match(i,j) {
      const k=i+','+j;
      if(seen.has(k))return false;
      seen.add(k);
      if(i===a.length&&j===b.length)return true;
      if(a[i]==='**')return match(i+1,j)||(j<b.length&&match(i,j+1));
      if(b[j]==='**')return match(i,j+1)||(i<a.length&&match(i+1,j));
      if(i===a.length||j===b.length)return false;
      if(a[i]!==b[j] && !/[*?[]/.test(a[i]+b[j])) return false;
      return match(i+1,j+1);
    }
    return match(0,0);
  }
  return left.some(a=>right.some(b=>compare(split(a),split(b))));
}
export function project(raw,now) {
  const active=raw.tasks.filter(t=>(t.state==='claimed'&&t.expiry>now)||t.review?.expires_at>now);
  const tasks=raw.tasks.map(t=>{
    const review=t.review;
    const expires=review?.expires_at??(t.state==='claimed'?t.expiry:null);
    const conflicts=[];
    if(t.state==='ready'||t.state==='blocked'||(t.state==='claimed'&&expires<=now)) {
      for(const h of active) if(h.id!==t.id) {
        if(h.allow_hotspot&&t.allow_hotspot) conflicts.push('Hotspot held by '+h.id);
        if(overlaps(t.paths,h.paths)) conflicts.push('Possible scope overlap with '+h.id);
      }
    }
    return {id:t.id,title:clean(t.title),segment:clean(t.segment,90)||'Unsegmented',
      state:clean(t.state,32),agent:agentName(review?.agent??t.agent),review:review?.phase,expires,
      deps:[...new Set(t.deps)],parent:plainId(t.parent_id)?t.parent_id:'',updated:t.updated,
      summary:clean(t.summary,400),question:question(t),conflicts};
  });
  // The question already holds this text.
  for(const t of tasks)if(t.question)t.summary='';
  return {tasks,events:raw.events,count:raw.count,version:raw.version,hasParent:raw.hasParent};
}
