// stub decision service: records what the gateway sends, returns a model
const http = require('http');
const seen = [];
http.createServer((req, res) => {
  let b=''; req.on('data', c=>b+=c); req.on('end', () => {
    if (req.url === '/_seen') { res.writeHead(200,{'content-type':'application/json'}); return res.end(JSON.stringify(seen.slice(-20))); }
    let j={}; try { j=JSON.parse(b||'{}'); } catch {}
    const r = j.request || {};
    seen.push({ path:j.path, session:req.headers['x-hr-session']||null, keys:Object.keys(r), bytes:b.length,
      msgs:Array.isArray(r.messages)?r.messages.length:null, hasSystem:'system' in r, hasInput:'input' in r, tools:Array.isArray(r.tools)?r.tools.length:0 });
    const pick = require('fs').readFileSync('pick.txt','utf8').trim();
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({ selected:{ model: pick }, why:'stub' }));
  });
}).listen(4702, '127.0.0.1', () => console.log('stub on 4702'));
