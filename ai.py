# a pretend AI service (OpenAI style) that streams believable answers
import json,time,sys,re
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
ANS={
'login':"The token expires too early. The test waits **60 seconds**, but the token only lives for 30.\n\nI raised the limit in `auth.rs` and ran the test again:\n\n```rust\n// Tokens live longer than the slowest test.\nconst TOKEN_TTL: Duration = Duration::from_secs(120);\n\npub fn issue(user: &User) -> Token {\n    Token::new(user.id, Utc::now() + TOKEN_TTL)\n}\n```\n\n### What changed\n\n- `TOKEN_TTL` is now 120 seconds\n- The test passes in 12 seconds\n- Nothing else uses this limit\n\n| Test | Before | After |\n|---|---|---|\n| login_ok | failed | passed |\n| login_expired | passed | passed |\n\n> Shorter tokens are safer. If you want 60 seconds, change the test instead.",
'':"Here is a short plan:\n\n1. Copy the folder to a second place\n2. Keep the last seven copies\n3. Write one line to a log after each run\n\nShall I write the script? See [the notes](https://example.com) for the details."}
def work(d):
    """One step of a small piece of work, for models with tools."""
    ms=d['messages']; start=max(i for i,m in enumerate(ms) if m['role']=='user' and 'Fix the login test' in str(m['content']))
    after=ms[start+1:]; tools=[m for m in after if m['role']=='tool']; words=[(i,m) for i,m in enumerate(after) if m['role']=='user']
    base=['Find why the test fails','Raise the limit in auth.rs','Run the login test','Commit']
    extra=[]
    for _,m in words:
        t=str(m['content']); extra.append('Make the error text shorter' if 'error text' in t else t[:40])
    first_said=words and after and after[-1]['role']=='user'
    n=len(tools)
    def plan(done,now):
        steps=base[:3]+extra+base[3:]
        if any('Commit' in str(m['content']) and 'before' in str(m['content']) for _,m in words): steps=[x for x in steps if 'Do “' not in x]; steps.remove('Commit'); steps.insert(3,'Commit')
        return ('update_steps',{'steps':[{'step':x,'status':'completed' if i<done else 'in_progress' if i==now else 'pending'} for i,x in enumerate(steps)]})
    if first_said:
        return 'Yes. I put it on the list, right after this test.',[plan(2,2)]
    seq=[('I look for the cause first.',[plan(0,0)]),('',[('run_command',{'command':'sleep 2; echo "login_ok: expired"'})]),('The token expires too early. The test waits **60 seconds**, but the token only lives for 30.',[plan(1,1)]),('',[('run_command',{'command':'sleep 1; echo changed auth.rs'})]),('I raised the limit in `auth.rs`. Now I run the test again.',[plan(2,2)]),('',[('run_command',{'command':'sleep 7; echo "4 tests passed"'})])]
    extra_rounds=sum(1 for m in after if m['role']=='assistant' and 'on the list' in str(m['content']))
    k=n-extra_rounds
    if k<len(seq): return seq[k]
    k-=len(seq)
    total=4+len(extra)
    if k<total-3 and k<3: return ('' if k else 'The test passes.'),[plan(3+k,3+k),('run_command',{'command':'sleep 3; echo ok'})]
    return 'All done. The test passes, and the error text is shorter.',[]

def recolour(d):
    """The change that Draft UI is tested with."""
    ms=d['messages']; start=max(i for i,m in enumerate(ms) if m['role']=='user' and 'orange' in str(m['content']))
    if any(m['role']=='tool' for m in ms[start+1:]): return 'The chosen tab is orange now, and the card says “Your assistant”.',[]
    return '',[('edit_file',{'path':'crates/mesa-ui/styles/30-shell.css','old_string':'.tab.on {','new_string':'.tab.on {\n  background: #e8742b !important;'}),('edit_file',{'path':'crates/mesa-ui/src/ui/menu/menu_home.rs','old_string':'strong { "Mesa Assistant" }','new_string':'strong { "Your assistant" }'})]

class H(BaseHTTPRequestHandler):
    def log_message(s,*a):pass
    def do_GET(s):
        b=json.dumps({"data":[{"id":"mesa-small"},{"id":"mesa-large"}]}).encode();s.send_response(200);s.send_header('Content-Type','application/json');s.send_header('Content-Length',str(len(b)));s.end_headers();s.wfile.write(b)
    def do_POST(s):
        d=json.loads(s.rfile.read(int(s.headers['Content-Length'])));last=[m for m in d['messages'] if m['role']=='user'][-1]['content'];last=last if isinstance(last,str) else json.dumps(last)
        L={'one':'ok','two':'ok'}; json.dump(d,open('/tmp/last_ask.json','w'))
        a=L['two'] if 'Change the live block' in last else L['one'] if 'button' in last.lower() else ANS['login'] if 'login' in last.lower() else ANS['']
        if 'fail' in last.lower() and 'break' in last.lower(): s.send_response(500);s.end_headers();s.wfile.write(b'{"error":{"message":"The model is overloaded. Try again later."}}');return
        s.send_response(200);s.send_header('Content-Type','text/event-stream');s.end_headers()
        turn=recolour if 'orange' in last else work
        if d.get('tools') and ('orange' in last or any(m['role']=='user' and 'Fix the login test' in str(m['content']) for m in d['messages'])):
            text,calls=turn(d)
            def ev(x):s.wfile.write(('data: '+json.dumps(x)+'\n\n').encode());s.wfile.flush()
            for w in re.findall(r'\S+\s*|\s+',text): ev({"choices":[{"delta":{"content":w},"index":0}]});time.sleep(.03)
            for i,(n,a) in enumerate(calls): ev({"choices":[{"delta":{"tool_calls":[{"index":i,"id":f"c{time.time_ns()}{i}","type":"function","function":{"name":n,"arguments":json.dumps(a,ensure_ascii=False)}}]},"index":0}]})
            ev({"choices":[{"delta":{},"index":0,"finish_reason":"tool_calls" if calls else "stop"}],"usage":{"prompt_tokens":812,"completion_tokens":214,"total_tokens":1026}});s.wfile.write(b'data: [DONE]\n\n');return
        def ev(x):s.wfile.write(('data: '+json.dumps(x)+'\n\n').encode());s.wfile.flush()
        ev({"choices":[{"delta":{"reasoning_content":"The test waits longer than the token lives. I should look at the limit first."},"index":0}]});time.sleep(.15)
        slow=.012 if 'slow' not in last.lower() else .06
        for w in re.findall(r'\S+\s*|\s+',a): ev({"choices":[{"delta":{"content":w},"index":0}]});time.sleep(slow)
        ev({"choices":[{"delta":{},"index":0,"finish_reason":"stop"}],"usage":{"prompt_tokens":812,"completion_tokens":214,"total_tokens":1026}});s.wfile.write(b'data: [DONE]\n\n')
ThreadingHTTPServer(('127.0.0.1',9100),H).serve_forever()
