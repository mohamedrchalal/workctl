// Reads tables from the bytes of a SQLite file and its -wal file, in memory.
// Node 25.0 has no way to give SQLite bytes, and a copy on disk could be left
// behind by a crash. This follows https://sqlite.org/fileformat2.html and only
// knows what a workctl ledger needs: UTF-8 text and ordinary rowid tables.
// Anything unexpected throws, and the project then shows as offline.
const bad=why=>{throw Error('Unreadable ledger: '+why)};

// Newest committed content of each page in the -wal file. SQLite's own rule: a
// frame counts only if its salts and its running checksum fit, and only up to
// the last frame that ends a transaction.
function committed(wal,size) {
  const pages=new Map();
  if(wal.length<32)return {pages};
  const magic=wal.readUInt32BE(0),big=magic===0x377f0683;
  if(!big&&magic!==0x377f0682)return {pages};
  const word=big?i=>wal.readUInt32BE(i):i=>wal.readUInt32LE(i);
  let a=0,b=0,count;
  const sum=(from,to)=>{for(let i=from;i<to;i+=8){a=(a+word(i)+b)>>>0;b=(b+word(i+4)+a)>>>0}};
  const fits=at=>wal.readUInt32BE(at)===a&&wal.readUInt32BE(at+4)===b;
  sum(0,24);
  if(!fits(24)||wal.readUInt32BE(4)!==3007000||wal.readUInt32BE(8)!==size)return {pages};
  let open=new Map();
  for(let at=32;at+24+size<=wal.length;at+=24+size) {
    if(!wal.subarray(at+8,at+16).equals(wal.subarray(16,24)))break;
    sum(at,at+8);sum(at+24,at+24+size);
    const page=wal.readUInt32BE(at),end=wal.readUInt32BE(at+4);
    if(!page||!fits(at+16))break;
    open.set(page,wal.subarray(at+24,at+24+size));
    if(end){for(const [n,data] of open)pages.set(n,data);open=new Map();count=end}
  }
  return {pages,count};
}

export function openBytes(db,wal) {
  if(db.length<512||db.toString('latin1',0,16)!=='SQLite format 3\0')bad('not a database');
  const size=db.readUInt16BE(16)===1?65536:db.readUInt16BE(16);
  if(size<512||size&(size-1))bad('page size');
  const {pages,count=Math.floor(db.length/size)}=committed(wal,size);
  const page=n=>{
    if(n<1||n>count)bad('page number');
    const data=pages.get(n)??db.subarray((n-1)*size,n*size);
    if(data.length!==size)bad('short page');
    return data;
  };
  const head=page(1),usable=size-head[20];
  if(head[18]>2||head[19]>2||usable<480||head.readUInt32BE(56)!==1)bad('format');
  function varint(b,at) {
    let value=0n;
    for(let i=0;i<9;i++) {
      const c=b[at+i];
      if(c===undefined)bad('number');
      if(i===8)return [BigInt.asIntN(64,value<<8n|BigInt(c)),at+9];
      value=value<<7n|BigInt(c&127);
      if(c<128)return [value,at+i+1];
    }
  }
  const small=(b,at)=>{const [n,next]=varint(b,at);if(n<0n||n>0x7fffffffn)bad('length');return [Number(n),next]};
  function payload(b,at,length) {
    const most=usable-35;
    if(length<=most){if(at+length>usable)bad('cell');return b.subarray(at,at+length)}
    const least=Math.floor((usable-12)*32/255)-23,fit=least+(length-least)%(usable-4),here=fit<=most?fit:least;
    if(at+here+4>usable||length>count*size)bad('cell');
    const parts=[b.subarray(at,at+here)];
    let left=length-here,next=b.readUInt32BE(at+here);
    while(left>0){const p=page(next),n=Math.min(left,usable-4);parts.push(p.subarray(4,4+n));left-=n;next=p.readUInt32BE(0)}
    return Buffer.concat(parts);
  }
  function values(b) {
    let [end,at]=small(b,0);
    if(end>b.length)bad('row');
    const row=[];
    for(let body=end;at<end;) {
      let type;[type,at]=small(b,at);
      const n=type<5?type:type===5?6:type<8?8:type<12?0:Math.floor(type/2)-6;
      if(type===10||type===11||body+n>b.length)bad('row');
      row.push(type===0?null:type<5?b.readIntBE(body,n):type===5?b.readIntBE(body,6):type===6?b.readBigInt64BE(body):type===7?b.readDoubleBE(body):
        type===8?0:type===9?1:type%2?b.toString('utf8',body,body+n):Buffer.from(b.subarray(body,body+n)));
      body+=n;
    }
    return row;
  }
  // Every row of the table whose tree starts at this page: [rowid, values].
  function* rows(root,seen=new Set()) {
    if(seen.has(root))bad('page loop');
    seen.add(root);
    const b=page(root),at=root===1?100:0,kind=b[at],cells=b.readUInt16BE(at+3),list=at+(kind===5?12:8);
    if(kind!==5&&kind!==13)bad('page kind');
    if(list+cells*2>usable)bad('page');
    for(let i=0;i<cells;i++) {
      const cell=b.readUInt16BE(list+i*2);
      if(cell+4>usable)bad('cell');
      if(kind===5){yield* rows(b.readUInt32BE(cell),seen);continue}
      const [length,next]=small(b,cell),[id,start]=varint(b,next);
      yield [id,values(payload(b,start,length))];
    }
    if(kind===5)yield* rows(b.readUInt32BE(at+8),seen);
  }
  const tables=new Map();
  for(const [,[type,name,,root,sql]] of rows(1))if(type==='table'&&root)tables.set(name,{root:Number(root),sql});
  return {version:head.readInt32BE(60),tables,rows};
}
