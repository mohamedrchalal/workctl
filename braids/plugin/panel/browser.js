// Only for the page in a browser. Inside Orca the plugin's worker does this.
// The service answers a browser only if it holds the view's key. The key comes
// once, through a link that "braids open" prints, and is kept in a form that
// can sign but that no script can read back out.
const browserView=(()=>{
  const bytes=h=>Uint8Array.from(h.match(/../g)||[],x=>parseInt(x,16)),hex=b=>[...new Uint8Array(b)].map(x=>x.toString(16).padStart(2,'0')).join('')
  const text=s=>new TextEncoder().encode(s),fail=(why,command)=>Object.assign(Error(why),{down:{why,command}})
  const done=r=>new Promise((ok,no)=>{r.onsuccess=()=>ok(r.result);r.onerror=()=>no(r.error)})
  async function store(mode,use){
    const open=indexedDB.open('braids',1)
    open.onupgradeneeded=()=>open.result.createObjectStore('keys')
    const db=await done(open)
    try{return await done(use(db.transaction('keys',mode).objectStore('keys')))}finally{db.close()}
  }
  let key=null,boot='',command=''
  const get=(path,headers,signal)=>fetch(path,{headers,signal,cache:'no-store'}).catch(()=>{throw fail('stopped',command)})
  async function hello(signal){
    const r=await get('/hello',{},signal)
    if(!r.ok)throw fail('trouble',command)
    ;({boot,command}=await r.json())
  }
  async function pair(code,signal){
    const r=await get('/pair',{'X-Braids-Code':code},signal)
    if(!r.ok)throw fail('expired',command)
    key=await crypto.subtle.importKey('raw',bytes((await r.json()).key),{name:'HMAC',hash:'SHA-256'},false,['sign','verify'])
    await store('readwrite',s=>s.put(key,'view'))
  }
  return async function request(path,revision,signal){
    if(!boot)await hello(signal)
    const code=/^#open=([a-f0-9]{32})$/.exec(location.hash)?.[1]
    if(code){history.replaceState(null,'',location.pathname);await pair(code,signal)}
    key??=await store('readonly',s=>s.get('view'))||null
    if(!key)throw fail('locked',command)
    for(let again=false;;again=true){
      const time=Date.now(),nonce=hex(crypto.getRandomValues(new Uint8Array(16)))
      const mac=hex(await crypto.subtle.sign('HMAC',key,text(['web',boot,path,time,nonce].join('\n'))))
      const r=await get(path,{'X-Braids':['web',time,nonce,mac].join('.'),'If-None-Match':revision},signal)
      if(r.status===403&&!again){await hello(signal);continue} // the service was restarted
      if(r.status===403)throw fail('locked',command)
      const body=await r.text()
      if(!r.ok||!await crypto.subtle.verify('HMAC',key,bytes(r.headers.get('X-Braids-Proof')||''),text(['reply',nonce,body].join('\n'))))throw fail('trouble',command)
      return JSON.parse(body)
    }
  }
})()
