import {execFileSync} from 'node:child_process';
import {mkdirSync,mkdtempSync,readFileSync,readdirSync,rmSync} from 'node:fs';
import {join} from 'node:path';

// Windows ignores POSIX modes, and folders here can inherit rights for other
// accounts, such as those of a sandbox, or have been given them directly. Only
// this account and SYSTEM may open the private folder and what is in it.
export function preparePrivate(home) {
  mkdirSync(home,{recursive:true,mode:0o700});
  const work=join(home,'tmp');
  mkdirSync(work,{recursive:true});
  if(process.platform==='win32')restrict(home,work);
  return work;
}
// The result is read back, because icacls also reports success when it leaves
// somebody else's entry in place.
export function confirmPrivate(home) {
  if(process.platform!=='win32')return;
  const open=others(home,join(home,'tmp'),account());
  if(open.size)throw Error(`Other accounts can open the private folder ${home}, and that could not be changed. Task braids does not run like this.\n`+
    [...open].map(([name,who])=>`${name}: ${who.join(', ')}`).join('\n'));
}
const tool=(name,args)=>execFileSync(join(process.env.SystemRoot||'C:\\Windows','System32',name),args,{encoding:'utf8',stdio:['ignore','pipe','ignore'],windowsHide:true});
const account=()=>/S-1-[\d-]+/.exec(tool('whoami.exe',['/user','/fo','csv','/nh']))[0];
function restrict(home,work) {
  const me=account(),before=others(home,work,me);
  if(!before.size)return;
  const only=()=>tool('icacls.exe',[home,'/inheritance:r','/grant:r',`*${me}:(OI)(CI)F`,'*S-1-5-18:(OI)(CI)F']);
  const left=()=>others(home,work,me).get('.')||[];
  only();
  // Somebody else could have read or exchanged these. The service writes new ones.
  for(const key of ['panel.key','web.key'])if(before.has('.')||before.has(key))rmSync(join(home,key),{force:true});
  // "/inheritance:r" removes only inherited entries and "/grant:r" replaces only
  // those of the accounts it names. Everybody else has to be removed by name.
  for(const who of left())try{tool('icacls.exe',[home,'/remove','*'+who])}catch{}
  // icacls cannot name an account that no longer exists, but it can start over.
  if(left().length){tool('icacls.exe',[home,'/reset']);only()}
  // What is left has entries of its own. Afterwards it has only the folder's.
  for(const name of others(home,work,me).keys())if(name!=='.')try{tool('icacls.exe',[join(home,name),'/reset'])}catch{} // confirmPrivate reports it
  confirmPrivate(home);
}
// Who else has an entry on the folder ('.') or on something directly in it.
// "/save" writes account numbers, so no name or language matters.
function others(home,work,me) {
  for(let attempt=1;;attempt++){
    let dir;
    try{
      dir=mkdtempSync(join(work,'braids-'));
      const found=new Map();
      for(const [i,path] of [home,join(home,'*')].entries()){
        const file=join(dir,String(i));
        tool('icacls.exe',[path,'/save',file]);
        const lines=readFileSync(file,'utf16le').replace(/^\uFEFF/,'').split(/\r?\n/);
        if(!lines[1])throw Error('icacls listed nothing for '+path);
        for(let n=0;n+1<lines.length;n+=2){
          const who=strangers(lines[n+1],me);
          if(who.length)found.set(i?lines[n]:'.',who);
        }
      }
      return found;
    }catch(error){
      // Another start can remove a file in between.
      if(attempt===3)throw Error(`Could not check who can open the private folder ${home}. Task braids does not run without that.\n${error.message}`);
    }finally{if(dir)rmSync(dir,{recursive:true,force:true})}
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
// Earlier versions copied a ledger here to read it, and a crash could leave the
// copy. This version writes none.
export function sweep(work) {
  let names=[];
  try{names=readdirSync(work)}catch{}
  for(const name of names)if(/^braids-\w{6}$/.test(name))try{rmSync(join(work,name),{recursive:true,force:true})}catch{} // still open: next time
}
