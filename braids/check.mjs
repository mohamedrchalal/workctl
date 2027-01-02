// Runs every test here, and fails if one was skipped or a file has none. So a
// green check means that they ran. Elsewhere than on Windows it says it did not.
import {run} from 'node:test';
import {spec} from 'node:test/reporters';
import {fileURLToPath} from 'node:url';

const files=['checks.test.mjs','service.test.mjs','plugin/waiting.test.mjs','plugin/worker.test.mjs'].map(f=>fileURLToPath(new URL(f,import.meta.url)));
if(process.platform!=='win32')console.log('Task braids runs only on Windows for now. Its tests were NOT run here.');
else if(parseInt(process.versions.node)<24){
  console.log('The tests of Task braids need Node 24 or newer. This is '+process.version+'.');
  process.exitCode=1;
}else{
  const ran=new Map(files.map(f=>[f,0]));
  let failed=0,skipped=0;
  const tests=run({files,execArgv:['--disable-warning=ExperimentalWarning']});
  // Node reports a file without any test as one passed test with the file's name.
  const count=e=>{if(e.name===e.file)return;if(e.skip!==undefined||e.todo!==undefined)skipped++;else if(ran.has(e.file))ran.set(e.file,ran.get(e.file)+1)};
  tests.on('test:pass',count).on('test:fail',()=>failed++).on('end',()=>{
    const total=[...ran.values()].reduce((a,b)=>a+b,0);
    console.log(`Node ${process.version} on ${process.platform}: ${total} tests passed, ${failed} failed, ${skipped} skipped`);
    if(failed||skipped||[...ran.values()].includes(0))process.exitCode=1;
  });
  tests.compose(spec).pipe(process.stdout);
}
