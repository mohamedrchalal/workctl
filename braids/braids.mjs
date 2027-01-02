import {execFileSync} from 'node:child_process';
import {existsSync,readFileSync,rmSync} from 'node:fs';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import {call,service} from './plugin/client.mjs';
import {preparePrivate,sweep} from './private-folder.mjs';

// Exit codes: 0 running or done, 1 not running or failed, 3 the port belongs to another program.
const {home,port}=service,url=`http://127.0.0.1:${port}/`;
const folder=fileURLToPath(new URL('.',import.meta.url));
const pause=ms=>new Promise(done=>setTimeout(done,ms));
const system=join(process.env.SystemRoot||'C:\\Windows','System32');
const run=(exe,args)=>execFileSync(join(system,exe),args,{encoding:'utf8',windowsHide:true});
// Who holds the port, without connecting: a stray connection can upset a
// program that is not ours. 0 means nobody.
function holder() {
  const row=run('netstat.exe',['-ano','-p','TCP']).split('\n').map(l=>l.trim().split(/\s+/))
    .find(c=>c[2]==='0.0.0.0:0'&&[`127.0.0.1:${port}`,`0.0.0.0:${port}`].includes(c[1]));
  return row?Number(row.at(-1)):0;
}
function recorded() {
  try{return Number(readFileSync(join(home,'service.pid'),'utf8'))}catch{return -1}
}
const taken=async()=>holder()!==0;
const ours=async()=>holder()===recorded()?call('/status',{timeout:8000}).catch(()=>null):null;
function owner() {
  try{
    const pid=holder(),image=/^"([^"]+)"/.exec(run('tasklist.exe',['/fi','PID eq '+pid,'/fo','csv','/nh']))?.[1];
    return ` (${image?image+', ':''}process ${pid})`;
  }catch{return ''}
}
const foreign=()=>{
  if(holder()===recorded()){
    console.log(`Task braids holds port ${port} (process ${recorded()}) but does not answer. End that process in Task Manager, then start again.`);
    return 1;
  }
  console.log(`Port ${port} is used by another program${owner()}. Nothing was started, stopped or changed.`);
  return 3;
};
function show(s,first) {
  console.log(`${first} Task braids ${s.version}, process ${s.pid}, since ${new Date(s.started).toLocaleString()}`);
  console.log(`Open ${url} (first time in a browser: braids open)`);
  for(const p of s.projects)console.log(`  ${p.name}: ${!p.online?'ledger not readable now':p.tasks?`${p.done} of ${p.tasks} done`:'no tasks'}`);
  if(s.folder!==folder)console.log(`Note: it runs from ${s.folder}\n      This command is in ${folder}\n      To switch, stop it and start it again.`);
}
const alive=pid=>{try{process.kill(pid,0);return true}catch{return false}};
// Closing an Orca terminal ends everything started inside it, detached or not.
// So Windows itself starts the service, hidden, once. It also gets the
// account's plain settings instead of an agent's or a claim's.
function launch() {
  const script="$ErrorActionPreference='Stop';$s=New-CimInstance -ClassName Win32_ProcessStartup -ClientOnly -Property @{ShowWindow=[uint16]0};"+
    "$r=Invoke-CimMethod -ClassName Win32_Process -MethodName Create -Arguments @{CommandLine=$env:BRAIDS_LINE;CurrentDirectory=$env:BRAIDS_HOME;ProcessStartupInformation=$s};"+
    "if($r.ReturnValue -ne 0){throw ('Windows refused, code '+$r.ReturnValue)};$r.ProcessId";
  const out=execFileSync(join(system,'WindowsPowerShell','v1.0','powershell.exe'),['-NoProfile','-NonInteractive','-Command',script],{encoding:'utf8',windowsHide:true,
    env:{...process.env,BRAIDS_HOME:home,BRAIDS_LINE:'"'+process.execPath+'" --disable-warning=ExperimentalWarning "'+join(folder,'server.mjs')+'"'}});
  return Number(out.trim());
}
const commands={
  async status() {
    const s=await ours();
    if(s){show(s,'Running.');return 0}
    if(await taken())return foreign();
    sweep(join(home,'tmp'));
    console.log('Not running.');
    return 1;
  },
  async start() {
    const now=await ours();
    if(now){show(now,'Already running, nothing changed.');return 0}
    if(await taken())return foreign();
    try{preparePrivate(home)}catch(error){console.log('It did not start.\n'+error.message);return 1}
    if(!existsSync(join(home,'sources.json'))){console.log(`Missing ${join(home,'sources.json')}, the list of projects to read.\nCopy ${join(folder,'sources.example.json')} there and put your projects in it.`);return 1}
    rmSync(join(home,'service.log'),{force:true});
    const pid=launch();
    for(let i=0;i<60;i++){
      await pause(250);
      const s=await ours();
      // Two starts at once: the other one may have won.
      if(s){show(s,s.pid===pid?'Started.':'Already running, nothing changed.');return 0}
      if(!alive(pid))break;
    }
    const s=await ours();
    if(s){show(s,'Already running, nothing changed.');return 0}
    if(await taken())return foreign();
    let why='No reason was logged.';
    try{why=readFileSync(join(home,'service.log'),'utf8').trim()}catch{}
    console.log('It did not start.\n'+why);
    return 1;
  },
  // A link that connects one browser, once. After that the plain address works there.
  async open() {
    const s=await ours();
    if(!s){
      if(await taken())return foreign();
      console.log('Not running. Start it first.');
      return 1;
    }
    const {code}=await call('/open');
    console.log(`Open this link in the browser where you want the view. It works once, within five minutes:\n${url}#open=${code}\nAfter that, ${url} is enough in that browser.`);
    return 0;
  },
  async stop() {
    const s=await ours();
    if(!s){
      if(await taken())return foreign();
      sweep(join(home,'tmp'));
      console.log('Not running, nothing to stop.');
      return 0;
    }
    await call('/stop').catch(()=>null);
    // The port is free a moment before the process has ended. Wait for both.
    for(let i=0;i<40;i++){
      if(!alive(s.pid)&&!await taken()){sweep(join(home,'tmp'));console.log('Stopped.');return 0}
      await pause(150);
    }
    console.log('It was asked to stop but has not ended. Try again.');
    return 1;
  }
};
const verb=process.argv[2];
if(process.argv.length!==3||!Object.hasOwn(commands,verb)){
  console.log('Use: braids start | stop | status | open');
  process.exitCode=1;
}else if(process.platform!=='win32'){
  console.log('Task braids runs only on Windows for now.');
  process.exitCode=1;
}else if(parseInt(process.versions.node)<24){
  console.log(`Task braids needs Node 24 or newer. This is ${process.version}.`);
  process.exitCode=1;
}else process.exitCode=await commands[verb]();
