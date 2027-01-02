import {createServer} from 'node:http';
import {appendFileSync,readFileSync,statSync,writeFileSync} from 'node:fs';
import {randomBytes} from 'node:crypto';
import {join} from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {readLedger,project,links,digest} from './ledger.mjs';
import {accepts,mac,proof,same,service} from './plugin/client.mjs';
import {fold} from './plugin/waiting.mjs';
import {confirmPrivate,inspect,preparePrivate,sweep} from './private-folder.mjs';

const base=fileURLToPath(new URL('.',import.meta.url));

// The panel accepts at most this much. A very large project loses its least
// useful text first, and the page says what is missing. Tasks, states, links
// and the mark itself always stay.
export function fit(content,limit=850000) {
  const left=[],size=()=>Buffer.byteLength(JSON.stringify({...content,left}));
  const tasks=f=>()=>{content.tasks=content.tasks.map(t=>({...t,...f(t)}))};
  const short=(s,n)=>s.length>n?s.slice(0,n-1)+'…':s;
  const question=f=>tasks(t=>t.question?{question:f(t.question)}:{});
  for(const [name,step] of [
    ['handoffs of done tasks',tasks(t=>t.state==='done'&&t.summary?{summary:null}:{})],
    ['event text',()=>{content.events=content.events.map(({text,...e})=>e)}],
    ['handoffs',tasks(t=>t.summary?{summary:null}:{})],
    ['events before the latest 500',()=>{content.events=content.events.slice(0,500)}],
    ['some overlap notes',tasks(t=>({conflicts:t.conflicts.slice(0,2).map(c=>short(c,90))}))],
    ['the end of long questions',question(q=>q.text.length>120?{...q,text:q.text.slice(0,120),cut:true}:q)],
    ['the end of long titles',tasks(t=>({title:short(t.title,60)}))],
    ['the text of questions',question(()=>({}))],
    ['events',()=>{content.events=[]}],
  ]) {
    if(size()<=limit)break;
    step();left.push(name);
  }
  if(size()>limit)throw Error('Limit');
  return {...content,left};
}

function acceptsWeb(key,boot,path,header) {
  const m=/^web\.(\d{13})\.([a-f0-9]{32})\.([a-f0-9]{64})$/.exec(header||'');
  if(!m||Math.abs(Date.now()-m[1])>30000||!same(m[3],mac(key,'web',boot,path,m[1],m[2])))return null;
  return m[2];
}
// Delete web.key and restart to disconnect every browser.
function viewKey(home) {
  const file=join(home,'web.key');
  try{const old=readFileSync(file,'utf8');if(/^[a-f0-9]{64}$/.test(old))return Buffer.from(old,'hex')}catch{}
  const fresh=randomBytes(32);
  writeFileSync(file,fresh.toString('hex'),{mode:0o600});
  return fresh;
}

const version=JSON.parse(readFileSync(join(base,'plugin','orca-plugin.json'),'utf8')).version;
// As it must be typed in PowerShell.
const here=join(base,'braids.cmd'),ownCommand=/^[\w:\\.-]+$/.test(here)?here:"& '"+here.replaceAll("'","''")+"'";
export function start({projects,hide=[]},{port,home,command=ownCommand}=service) {
  // A name that could never match would hide nothing without a word.
  if(!Array.isArray(hide)||hide.some(name=>typeof name!=='string'||!fold(name)))throw Error('"hide" in sources.json must be a list of names, each with a letter or digit.');
  preparePrivate(home);
  const started=Date.now();
  const host='127.0.0.1:'+port;
  const key=randomBytes(32).toString('hex');
  // For browsers: a key that stays the same over restarts, a value that does not,
  // and one code at a time that fetches the key once.
  let webKey=null,code=null;
  const boot=randomBytes(16).toString('hex');
  const names=projects.map(p=>p.name);
  const sources=projects.map(({root,fixture})=>({root,fixture,checked:0,seen:0}));
  // Each signature works once. One that was not used is too old after 30 seconds.
  const used=new Map();
  function once(nonce) {
    const now=Date.now();
    for(const [n,until] of used){if(until>now)break;used.delete(n)}
    if(!nonce||used.has(nonce))return null;
    used.set(nonce,now+60000);
    return nonce;
  }
  const assets=new Map([['/','index.html'],['/style.css','style.css'],['/app.js','app.js'],['/layout.js','layout.js'],['/browser.js','browser.js']]);
  // Size and time of the two ledger files. A look costs about 0.01 ms, a read
  // of a changed ledger 5 to 25 ms.
  function stamp(s) {
    return ['','-wal'].map(end=>{
      try{const f=statSync(join(s.root,'.git','workctl.db'+end));return f.size+':'+f.mtimeMs}catch{return '-'}
    }).join(' ');
  }
  // How many tasks ask something, for the project switcher. A project that is
  // not on screen is read only when its files changed, and once a minute in
  // case Windows did not report a change. null: not known.
  function asking(s) {
    if(s.stamp!==stamp(s)||Date.now()-s.checked>60000)snapshot(s);
    return s.reply.online?s.reply.tasks.filter(t=>t.question).length:null;
  }
  function snapshot(s) {
    const ms=Date.now();
    if(s.reply && ms-s.checked<2200)return s.reply;
    s.checked=ms;s.stamp=stamp(s);
    try{
      const next=readLedger(join(s.root,'.git','workctl.db'),s.raw);
      const now=Math.floor(ms/1000);
      if(next!==s.raw||s.expiry<=now||!s.reply?.online){
        const data=project(next,now);
        s.expiry=Math.min(Infinity,...data.tasks.map(t=>t.expires).filter(t=>t>now));
        const content=fit(data);
        s.reply={online:true,revision:digest(JSON.stringify(content)+s.expiry),...content};
        s.raw=next;
      }
      s.seen=ms;
    }catch{
      s.stamp=null; // try again on the next poll
      s.reply={online:false,revision:'offline',count:0,tasks:[],events:[]};
    }
    return s.reply;
  }
  const server=createServer((req,res)=>{
    res.setHeader('Cache-Control','no-store');
    res.setHeader('Referrer-Policy','no-referrer');
    res.setHeader('X-Content-Type-Options','nosniff');
    res.setHeader('X-Frame-Options','DENY');
    res.setHeader('Cross-Origin-Resource-Policy','same-origin');
    res.setHeader('Content-Security-Policy',"default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'");
    const deny=code=>{res.writeHead(code);res.end()};
    if(req.headers.host!==host || req.method!=='GET'||req.headers['transfer-encoding']||req.headers['content-length'])return deny(403);
    if(req.headers.origin && req.headers.origin!=='http://'+host)return deny(403);
    const site=req.headers['sec-fetch-site'];
    if(site && !['same-origin','none'].includes(site) && req.url!=='/')return deny(403);
    if(assets.has(req.url)){
      const file=assets.get(req.url);
      res.setHeader('Content-Type',({html:'text/html',css:'text/css',js:'text/javascript'})[file.split('.')[1]]+'; charset=utf-8');
      try{return res.end(readFileSync(join(base,'plugin','panel',file)))}catch{return deny(503)}
    }
    // Two callers, and both must sign: the plugin and the braids command with
    // the panel's key, a browser with the view's key. A browser gets snapshots only.
    const nonce=once(accepts(key,req.url,req.headers['x-braids']));
    if(site==='same-origin'&&req.url==='/hello'){
      res.setHeader('Content-Type','application/json');
      return res.end(JSON.stringify({boot,command}));
    }
    if(site==='same-origin'&&req.url==='/pair'){
      const right=code&&Date.now()<code.until&&same(req.headers['x-braids-code'],code.text);
      if(!right)return deny(403);
      code=null;
      res.setHeader('Content-Type','application/json');
      return res.end(JSON.stringify({key:webKey.toString('hex')}));
    }
    const web=site==='same-origin'?once(acceptsWeb(webKey,boot,req.url,req.headers['x-braids'])):null;
    const send=data=>{
      const body=JSON.stringify(data);
      res.setHeader('Content-Type','application/json');
      res.setHeader('X-Braids-Proof',nonce?proof(key,nonce,body):proof(webKey,web,body));
      res.end(body);
    };
    if(nonce&&req.url==='/status')return send({pid:process.pid,version,folder:base,started,
      projects:sources.map((s,i)=>{const d=snapshot(s);return {name:names[i],online:d.online,tasks:d.tasks.length,done:d.tasks.filter(t=>t.state==='done').length}})});
    if(nonce&&req.url==='/open'){
      code={text:randomBytes(16).toString('hex'),until:Date.now()+300000};
      return send({code:code.text});
    }
    // For the plugin's worker, never for a page: folders and recorded session IDs.
    if(nonce&&req.url==='/projects')return send({boot,hide,projects:sources.map(s=>{
      const online=snapshot(s).online;
      return {root:s.root,links:online?links(s.raw,Math.floor(Date.now()/1000)):[]};
    })});
    if(nonce&&req.url==='/stop'){
      send({stopping:true});
      server.close();
      setTimeout(()=>server.closeAllConnections(),500);
      return;
    }
    const match=/^\/snapshot\/([0-9])$/.exec(req.url);
    if(!match||!sources[match[1]])return deny(404);
    if(!web&&!nonce)return deny(403);
    const s=sources[match[1]];
    const data=snapshot(s);
    const meta={names,index:+match[1],checked:s.seen,...(nonce?{boot}:{}),fixture:!!s.fixture,asking:sources.map(asking)};
    const changed=req.headers['if-none-match']!==data.revision;
    return send(changed?{...data,...meta}:{...meta,unchanged:true});
  });
  server.maxConnections=32;
  server.requestTimeout=5000;
  server.headersTimeout=5000;
  server.keepAliveTimeout=5000;
  // Only the program that owns the port touches the key and old copies.
  return server.listen(port,'127.0.0.1',()=>{
    sweep(home);
    webKey=viewKey(home);
    writeFileSync(join(home,'panel.key'),key,{mode:0o600});
    writeFileSync(join(home,'service.pid'),String(process.pid));
    writeFileSync(join(home,'command.txt'),command);
    confirmPrivate(home); // before the first request is answered
  });
}
if(process.argv[1]&&import.meta.url===pathToFileURL(process.argv[1]).href){
  // It has no window, so a failure goes to the log that "braids start" shows.
  const fail=error=>{
    const text=error.code==='EADDRINUSE'?'Port '+service.port+' is already in use.':error.stack||String(error);
    try{inspect(service.home);appendFileSync(join(service.home,'service.log'),new Date().toISOString()+' '+text+'\n')}catch{}
    console.error(text);
    process.exit(3);
  };
  process.on('uncaughtException',fail);
  start(JSON.parse(readFileSync(join(service.home,'sources.json'),'utf8'))).on('error',fail);
}
