import {execFileSync} from 'node:child_process';
import {mkdirSync,readdirSync,rmSync} from 'node:fs';
import {join} from 'node:path';

// Windows ignores POSIX modes, and folders here can inherit rights for other
// accounts, such as those of a sandbox. Only this account and
// SYSTEM may open the private folder.
export function preparePrivate(home) {
  mkdirSync(home,{recursive:true,mode:0o700});
  if(process.platform==='win32')restrict(home);
  const work=join(home,'tmp');
  mkdirSync(work,{recursive:true});
  return work;
}
function restrict(path) {
  const system=join(process.env.SystemRoot||'C:\\Windows','System32');
  const sid=/S-1-[\d-]+/.exec(execFileSync(join(system,'whoami.exe'),['/user','/fo','csv','/nh'],{encoding:'utf8',windowsHide:true}))[0];
  execFileSync(join(system,'icacls.exe'),[path,'/inheritance:r','/grant:r',`*${sid}:(OI)(CI)F`,'*S-1-5-18:(OI)(CI)F'],{stdio:'ignore',windowsHide:true});
}
// Earlier versions copied a ledger here to read it, and a crash could leave the
// copy. This version writes none.
export function sweep(work) {
  let names=[];
  try{names=readdirSync(work)}catch{}
  for(const name of names)if(/^braids-\w{6}$/.test(name))try{rmSync(join(work,name),{recursive:true,force:true})}catch{} // still open: next time
}
