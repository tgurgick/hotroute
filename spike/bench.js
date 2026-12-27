const http = require('http');
const agent = new http.Agent({ keepAlive: true, maxSockets: 64 });
function call(port, body) { return new Promise((resolve, reject) => {
  const t0 = process.hrtime.bigint();
  const req = http.request({ host:'127.0.0.1', port, path:'/v1/chat/completions', method:'POST', agent,
    headers:{'content-type':'application/json','content-length':Buffer.byteLength(body),'x-claude-code-session-id':'bench-1'} }, res => {
    res.on('data',()=>{}); res.on('end',()=> res.statusCode===200 ? resolve(Number(process.hrtime.bigint()-t0)/1e6) : reject(new Error('status '+res.statusCode))); });
  req.on('error', reject); req.end(body); }); }
const pct = (a,p)=>a[Math.min(a.length-1,Math.floor(a.length*p))];
function mkBody(model, kb) { const messages=[]; const chunk='x'.repeat(1000);
  for (let i=0;i<kb;i++) messages.push({role:i%2?'assistant':'user',content:chunk});
  messages.push({role:'user',content:'hi'}); return JSON.stringify({model,messages}); }
async function run(label, port, model, kb, n, conc) {
  const body = mkBody(model, kb);
  for (let i=0;i<100;i++) await call(port, body);
  const lat=[]; let i=0;
  await Promise.all(Array.from({length:conc}, async()=>{ while(i++<n) lat.push(await call(port, body)); }));
  lat.sort((a,b)=>a-b);
  const r={label, kb, conc, p50:+pct(lat,.5).toFixed(2), p95:+pct(lat,.95).toFixed(2), p99:+pct(lat,.99).toFixed(2)};
  console.log(JSON.stringify(r)); return r; }
(async()=>{ for (const [kb,n] of [[0,2000],[300,600]]) { await run('gateway, fixed model', 4700, 'mock-chat', kb, n, 1); await run('gateway, stub decision', 4700, 'auto', kb, n, 1); await run('gateway, Switchyard decision', 4700, 'sy', kb, n, 1); await run('gateway, Switchyard decision', 4700, 'sy', kb, n, 16); } })().catch(e=>{console.error(e);process.exit(1)});
