import {execFileSync} from 'node:child_process';
import {lstatSync,mkdirSync,mkdtempSync,readFileSync,readdirSync,realpathSync,rmdirSync,rmSync,unlinkSync} from 'node:fs';
import {basename,dirname,join,resolve} from 'node:path';

// Windows ignores POSIX modes, and folders here can inherit rights for other
// accounts, such as those of a sandbox, or have been given them directly. Only
// this account and SYSTEM may open the private folder and what is in it, at any
// depth.
export function preparePrivate(home) {
  inspect(home);
  mkdirSync(join(home,'tmp'),{recursive:true,mode:0o700});
  if(process.platform==='win32')restrict(home);
}
// The result is read back, because icacls also reports success when it leaves
// somebody else's entry in place.
export function confirmPrivate(home) {
  if(process.platform!=='win32')return;
  const open=others(home,account());
  if(open.size)throw Error(`Other accounts can open the private folder ${home}, and that could not be changed. Task braids does not run like this.\n`+
    [...open].map(([name,who])=>`${name}: ${who.join(', ')}`).join('\n'));
}
// Everything in the private folder, as paths from there, without following a
// link. What is done here must not reach anything elsewhere, so a link, a file
// with a second name or the wrong kind of entry is refused.
const files=['sources.json','panel.key','web.key','service.pid','service.log','command.txt'];
export function inspect(home) {
  const found=[];
  const refuse=(path,is,todo)=>{throw Object.assign(Error(`Task braids does not use its private folder as it is: ${path} ${is}. ${todo} Then start again.`),{refused:true})};
  const list=folder=>{try{return readdirSync(folder)}catch(error){if(error.code==='ENOENT')return [];throw error}};
  const look=(path,name,parent)=>{
    let s;
    try{
      s=lstatSync(path);
      // lstat does not know every kind of link, for example one to a volume by its
      // number. So the real place must be this name in the real folder above. Only
      // the private folder itself may be given by its short name, as in TASKBR~1.
      const own=basename(path),same=(a,b)=>a.toLowerCase()===b.toLowerCase(),real=s.isSymbolicLink()?'':realpathSync.native(path);
      if(!real||!same(dirname(real),parent)||!same(basename(real),own)&&(name||!own.includes('~')))s=null;
    }catch(error){
      // Not there, or just removed. If its name is still there, it leads nowhere.
      if(error.code==='ENOENT'&&!list(dirname(path)).includes(basename(path)))return;
      s=null;
      if(error.code!=='ENOENT')refuse(path,`cannot be looked at (${error.code})`,'Give your account access to it, or move it away.');
    }
    if(!s)refuse(path,'is a link to another place','Put a real file or folder there, or remove the link.');
    const folder=s.isDirectory();
    if(files.includes(name.toLowerCase())&&!s.isFile())refuse(path,'is not a file','Move it away.');
    if((!name||name.toLowerCase()==='tmp')&&!folder)refuse(path,'is not a folder','Move it away.');
    if(!folder&&s.nlink>1)refuse(path,'is a file with more than one name (a hard link)','Put a separate copy there.');
    if(name)found.push(name);
    if(!folder)return;
    let names=[];
    try{names=list(path)}catch(error){refuse(path,`cannot be looked at (${error.code})`,'Give your account access to it, or move it away.')}
    const real=names.length?realpathSync.native(path):'';
    for(const child of names)look(join(path,child),name?join(name,child):child,real);
  };
  let above;
  try{above=realpathSync.native(dirname(resolve(home)))}catch(error){if(error.code==='ENOENT')return found;throw error}
  look(home,'',above);
  return found;
}
const tool=(name,args)=>execFileSync(join(process.env.SystemRoot||'C:\\Windows','System32',name),args,{encoding:'utf8',stdio:['ignore','pipe','ignore'],windowsHide:true});
const account=()=>/S-1-[\d-]+/.exec(tool('whoami.exe',['/user','/fo','csv','/nh']))[0];
function restrict(home) {
  const me=account(),before=others(home,me);
  if(!before.size)return;
  const only=()=>tool('icacls.exe',[home,'/inheritance:r','/grant:r',`*${me}:(OI)(CI)F`,'*S-1-5-18:(OI)(CI)F']);
  const left=()=>others(home,me).get('.')||[];
  only();
  // Somebody else could have read or exchanged these. The service writes new ones.
  for(const key of ['panel.key','web.key'])if(before.has('.')||before.has(key))rmSync(join(home,key),{force:true});
  // "/inheritance:r" removes only inherited entries and "/grant:r" replaces only
  // those of the accounts it names. Everybody else has to be removed by name.
  for(const who of left())try{tool('icacls.exe',[home,'/remove','*'+who])}catch{}
  // icacls cannot name an account that no longer exists, but it can start over.
  if(left().length){tool('icacls.exe',[home,'/reset']);only()}
  // What is left has entries of its own. Afterwards everything has the folder's.
  if(others(home,me).size)try{tool('icacls.exe',[join(home,'*'),'/reset','/T','/C'])}catch{} // confirmPrivate reports it
  confirmPrivate(home);
}
// Who else has an entry on the folder ('.') or on anything in it. "/save" writes
// account numbers, so no name or language matters. "/T" follows links, so this
// looks for them first, every time.
function others(home,me) {
  for(let attempt=1;;attempt++){
    let dir;
    try{
      const names=inspect(home);
      dir=mkdtempSync(join(home,'tmp','braids-'));
      const file=join(dir,'rights');
      tool('icacls.exe',[home,'/save',file,'/T']);
      const lines=readFileSync(file,'utf16le').replace(/^\uFEFF/,'').split(/\r?\n/),seen=new Set(),found=new Map();
      for(let n=0;n+1<lines.length;n+=2){
        const name=lines[n].slice(lines[0].length+1)||'.',who=strangers(lines[n+1],me);
        seen.add(name);
        if(who.length)found.set(name,who);
      }
      const missed=['.',...names].find(name=>!seen.has(name));
      if(missed)throw Error('icacls left out '+missed);
      return found;
    }catch(error){
      if(error.refused)throw error;
      // Another start can remove a file in between.
      if(attempt===5)throw Error(`Could not check who can open the private folder ${home}. Task braids does not run without that.\n${error.message}`);
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)),0,0,40);
    }finally{if(dir)discard(dir)}
  }
}
// The accounts in an access list, other than this one and SYSTEM. Windows writes
// some of them as two letters: LA is the built-in administrator, WD is everyone.
export function strangers(sddl,me) {
  const entries=[...sddl.matchAll(/\(([^()]*)/g)].map(m=>m[1].split(';')).filter(e=>e.length>5);
  if(!entries.length)return ['WD']; // no list at all lets everyone in
  const mine=new Set([me,'SY','S-1-5-18',...(/^S-1-5-21-.*-500$/.test(me)?['LA']:[])]);
  return [...new Set(entries.map(e=>e[5]))].filter(who=>!mine.has(who));
}
// Removes a folder in tmp that Task braids made, if nothing else is in it: the
// list from above, or the copy of a ledger that a crash of an earlier version
// left. Nothing is removed recursively, so nothing behind a link can be reached.
function discard(dir) {
  try{
    const names=readdirSync(dir);
    if(!names.every(name=>/^(rights|snapshot\.db(-wal|-shm|-journal)?)$/.test(name)&&lstatSync(join(dir,name)).isFile()))return;
    for(const name of names)unlinkSync(join(dir,name));
    rmdirSync(dir);
  }catch{} // still open: next time
}
export function sweep(home) {
  let names;
  try{names=inspect(home)}catch{return} // start says what is wrong
  for(const name of names)if(dirname(name)==='tmp'&&/^braids-\w{6}$/.test(basename(name)))discard(join(home,name));
}
