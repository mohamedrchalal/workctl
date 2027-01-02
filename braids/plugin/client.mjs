import {get} from 'node:http';
import {readFileSync} from 'node:fs';
import {createHmac,randomBytes,timingSafeEqual} from 'node:crypto';
import {homedir} from 'node:os';
import {join} from 'node:path';

// "~" stands for the home folder of whoever runs this.
const at=home=>/^~[\\/]/.test(home)?join(homedir(),home.slice(2)):home;
const settings=JSON.parse(readFileSync(new URL('service.json',import.meta.url),'utf8'));
export const service={...settings,home:at(settings.home)};
// Orca runs its own copy of the plugin, which does not know where the service's
// files are. So the service leaves its command in the private folder.
export function commandFor(to) {
  if(to.command)return to.command;
  try{return readFileSync(join(to.home,'command.txt'),'utf8')}catch{return 'braids.cmd'}
}
// why: 'stopped' when nobody listens, 'trouble' when somebody answers wrongly.
const down=why=>Object.assign(Error('Service unavailable'),{why});
export const same=(a,b)=>typeof a==='string'&&a.length===b.length&&timingSafeEqual(Buffer.from(a),Buffer.from(b));
export const mac=(key,...parts)=>createHmac('sha256',key).update(parts.join('\n')).digest('hex');

export function readKey(home) {
  const key=readFileSync(join(home,'panel.key'),'utf8');
  if(!/^[a-f0-9]{64}$/.test(key))throw Error('No key');
  return key;
}
// The key itself never travels. A request carries a dated signature, and the
// answer must be signed too, so another program on this port learns nothing
// and cannot feed the panel.
export function sign(key,path,time=Date.now(),nonce=randomBytes(16).toString('hex')) {
  return {nonce,header:[time,nonce,mac(key,'request',path,time,nonce)].join('.')};
}
export function accepts(key,path,header) {
  const m=/^(\d{13})\.([a-f0-9]{32})\.([a-f0-9]{64})$/.exec(header||'');
  if(!m||Math.abs(Date.now()-m[1])>30000||!same(m[3],mac(key,'request',path,m[1],m[2])))return null;
  return m[2];
}
export const proof=(key,nonce,body)=>mac(key,'reply',nonce,body);

export function call(path,{headers={},signal,to=service,timeout=4500}={}) {
  return new Promise((resolve,reject)=>{
    let key;
    try{key=readKey(to.home)}catch{throw down('stopped')}
    const {nonce,header}=sign(key,path);
    const req=get({hostname:'127.0.0.1',port:to.port,path,headers:{...headers,'X-Braids':header},signal,timeout,agent:false},res=>{
      const chunks=[];
      let size=0;
      res.on('data',b=>{
        if((size+=b.length)>900000){req.destroy(down('trouble'));return}
        chunks.push(b);
      });
      res.on('error',reject);
      res.on('end',()=>{
        try{
          const body=Buffer.concat(chunks).toString('utf8');
          if(res.statusCode!==200||!same(res.headers['x-braids-proof'],proof(key,nonce,body)))throw Error();
          resolve(JSON.parse(body));
        }catch{reject(down('trouble'))}
      });
    });
    req.on('timeout',()=>req.destroy(Error('Timeout')));
    req.on('error',e=>reject(signal?.aborted?e:down(e.code==='ECONNREFUSED'?'stopped':'trouble')));
  });
}
