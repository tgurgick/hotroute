// mock provider: OpenAI chat + Anthropic messages, JSON and SSE, near-zero latency
const http = require('http');
const sse = (res, events) => { res.writeHead(200, {'content-type':'text/event-stream'}); for (const e of events) res.write(e); res.end(); };
http.createServer((req, res) => {
  let b=''; req.on('data', c=>b+=c); req.on('end', () => {
    let j={}; try { j=JSON.parse(b||'{}'); } catch {}
    const model = j.model || 'unknown';
    console.log(req.method, req.url, 'model='+model, 'stream='+!!j.stream, 'bytes='+b.length, 'msgs='+(j.messages||[]).length, 'tools='+(j.tools||[]).length);
    if (req.url.startsWith('/v1/chat/completions') && process.env.TOOLMODE) {
      const msgs = j.messages||[]; const toolMsg = msgs.filter(x=>x.role==='tool').pop();
      const names = (j.tools||[]).map(t=>(t.function||t).name);
      const tool = (j.tools||[]).map(t=>t.function||t).find(t=>/^(bash|shell|exec_command|local_shell|shell_command)$/i.test(t.name));
      const chunk = (delta, fin, usage) => `data: ${JSON.stringify({id:'c2',object:'chat.completion.chunk',created:1,model,choices:[{index:0,delta,finish_reason:fin||null}],...(usage?{usage}:{})})}\n\n`;
      if (!toolMsg && tool) {
        const props = (tool.parameters||{}).properties||{}; let args;
        if (props.command && props.command.type==='array') args={command:['echo','spike-ok']};
        else if (props.command) args={command:'echo spike-ok'};
        else if (props.cmd) args={cmd:'echo spike-ok'};
        else args={command:'echo spike-ok'};
        const a = JSON.stringify(args); const h = Math.floor(a.length/2);
        console.log('TOOLMODE: calling', tool.name, a, 'props=', Object.keys(props).join(','));
        return sse(res, [
          chunk({role:'assistant',content:null,tool_calls:[{index:0,id:'call_spike1',type:'function',function:{name:tool.name,arguments:''}}]}),
          chunk({tool_calls:[{index:0,function:{arguments:a.slice(0,h)}}]}),
          chunk({tool_calls:[{index:0,function:{arguments:a.slice(h)}}]}),
          chunk({}, 'tool_calls', {prompt_tokens:5,completion_tokens:3,total_tokens:8}), 'data: [DONE]\n\n']);
      }
      const got = toolMsg ? JSON.stringify(toolMsg.content).slice(0,160) : 'NO SHELL TOOL among: '+names.join(',');
      console.log('TOOLMODE: tool result seen:', got);
      return sse(res, [chunk({role:'assistant',content:'round trip ok; tool said: '+got}), chunk({}, 'stop', {prompt_tokens:5,completion_tokens:3,total_tokens:8}), 'data: [DONE]\n\n']);
    }
    if (req.url.startsWith('/v1/chat/completions')) {
      if (j.stream) return sse(res, [
        `data: ${JSON.stringify({id:'c1',object:'chat.completion.chunk',created:1,model,choices:[{index:0,delta:{role:'assistant',content:'hello '},finish_reason:null}]})}\n\n`,
        `data: ${JSON.stringify({id:'c1',object:'chat.completion.chunk',created:1,model,choices:[{index:0,delta:{content:'from '+model},finish_reason:null}]})}\n\n`,
        `data: ${JSON.stringify({id:'c1',object:'chat.completion.chunk',created:1,model,choices:[{index:0,delta:{},finish_reason:'stop'}],usage:{prompt_tokens:5,completion_tokens:3,total_tokens:8}})}\n\n`,
        'data: [DONE]\n\n']);
      res.writeHead(200, {'content-type':'application/json'});
      return res.end(JSON.stringify({id:'c1',object:'chat.completion',created:1,model,choices:[{index:0,message:{role:'assistant',content:'hello from '+model},finish_reason:'stop'}],usage:{prompt_tokens:5,completion_tokens:3,total_tokens:8}}));
    }
    if (req.url.startsWith('/v1/messages')) {
      if (j.stream) { const ev=(t,d)=>`event: ${t}\ndata: ${JSON.stringify({type:t,...d})}\n\n`; return sse(res, [
        ev('message_start',{message:{id:'m1',type:'message',role:'assistant',model,content:[],stop_reason:null,usage:{input_tokens:5,output_tokens:0}}}),
        ev('content_block_start',{index:0,content_block:{type:'text',text:''}}),
        ev('content_block_delta',{index:0,delta:{type:'text_delta',text:'hello from '+model}}),
        ev('content_block_stop',{index:0}),
        ev('message_delta',{delta:{stop_reason:'end_turn'},usage:{output_tokens:3}}),
        ev('message_stop',{})]); }
      res.writeHead(200, {'content-type':'application/json'});
      return res.end(JSON.stringify({id:'m1',type:'message',role:'assistant',model,content:[{type:'text',text:'hello from '+model}],stop_reason:'end_turn',usage:{input_tokens:5,output_tokens:3}}));
    }
    res.writeHead(404); res.end('{}');
  });
}).listen(4701, '127.0.0.1', () => console.log('mock on 4701'));
