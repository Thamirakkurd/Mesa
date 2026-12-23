# A fake Messages API: scripted answers, so the real CLI can be driven without any account.
import json,sys,time,re
from http.server import BaseHTTPRequestHandler,ThreadingHTTPServer
LOG=open('/tmp/api.log','a')
class H(BaseHTTPRequestHandler):
    protocol_version='HTTP/1.1'
    def log_message(s,*a): pass
    def do_HEAD(s): s.send_response(200); s.send_header('content-length','0'); s.end_headers()
    def do_GET(s):
        b=b'{}'; s.send_response(200); s.send_header('content-length',str(len(b))); s.end_headers(); s.wfile.write(b)
    def do_POST(s):
        n=int(s.headers.get('content-length',0)); raw=s.rfile.read(n)
        try: q=json.loads(raw)
        except Exception: q={}
        if 'count_tokens' in s.path or 'messages' not in s.path:
            b=b'{"input_tokens":10}'; s.send_response(200); s.send_header('content-type','application/json'); s.send_header('content-length',str(len(b))); s.end_headers(); s.wfile.write(b); return
        msgs=q.get('messages',[]); tools=[t.get('name') for t in q.get('tools',[])]
        def flat(m):
            c=m['content']
            return c if isinstance(c,str) else ' '.join(x.get('text','') if x.get('type')=='text' else f"<{x.get('type')}:{json.dumps(x.get('content',x.get('input','')))[:200]}>" for x in c)
        users=[re.sub(r'<system-reminder>.*?</system-reminder>','',flat(m),flags=re.S).strip() for m in msgs if m['role']=='user']
        LOG.write(json.dumps(dict(t=time.time(),n=len(msgs),model=q.get('model'),tools=len(tools),last=users[-1][-400:] if users else ''))+'\n'); LOG.flush()
        allu='\n'.join(users); last=users[-1] if users else ''
        blocks=[]
        if not tools: blocks=[('text','title')]
        elif 'FAST' in users[0]:
            k=allu.count('<tool_result'); blocks=[('tool','Bash',dict(command='git status --porcelain | wc -l; ls src | wc -l; git log --oneline | head -3',description='look'))] if k<3 else [('text','All three are done.')]
        elif 'BGCMD' in last and 'tool_result' not in last: blocks=[('text','Starting it. '),('tool','Bash',dict(command='sleep 3; echo READY',description='server',run_in_background=True))]
        elif 'BGAGENT' in last and 'tool_result' not in last: blocks=[('tool','Agent',dict(description='Count files',prompt='SUBWORK count the files',subagent_type='general-purpose'))]
        elif 'SUBWORK' in users[0] and 'tool_result' not in last: blocks=[('text','sub starts '),('tool','Bash',dict(command='sleep 1; echo SUBDONE',description='sub'))]
        elif 'SUBWORK' in users[0]: blocks=[('text','There are 7 files.')]
        elif 'WORK' in allu and 'tool_result' in last and 'STEER' not in last and 'DONE3' not in last:
            k=allu.count('<tool_result'); 
            blocks=[('text',f'step {k} finished. '),('tool','Bash',dict(command=f'sleep 2; echo DONE{k+1}',description='work'))] if k<3 else [('text','All three are done.')]
        elif 'WORK' in last: blocks=[('text','I start. '),('tool','Bash',dict(command='sleep 2; echo DONE1',description='work'))]
        elif 'STEER' in last: blocks=[('text','I heard you while working: new direction taken.')]
        elif 'ASK' in last and 'tool_result' not in last: blocks=[('tool','AskUserQuestion',dict(questions=[dict(question='Which colour?',header='Colour',multiSelect=False,options=[dict(label='Red',description='r'),dict(label='Blue',description='b')])]))]
        elif 'tool_result' in last: blocks=[('text','Thanks: '+last[-160:])]
        else: blocks=[('text','Hello. '+last[-60:])]
        s.send_response(200); s.send_header('content-type','text/event-stream'); s.send_header('connection','close'); s.end_headers(); s.close_connection=True
        def ev(t,d): s.wfile.write(f'event: {t}\ndata: {json.dumps(dict(type=t,**d))}\n\n'.encode()); s.wfile.flush()
        ev('message_start',dict(message=dict(id=f'msg_{time.time_ns()}',type='message',role='assistant',model=q.get('model'),content=[],stop_reason=None,stop_sequence=None,usage=dict(input_tokens=12,cache_read_input_tokens=9000,cache_creation_input_tokens=300,output_tokens=1))))
        for i,b in enumerate(blocks):
            if b[0]=='text':
                ev('content_block_start',dict(index=i,content_block=dict(type='text',text='')))
                for w in re.findall(r'\S+\s*',b[1]): ev('content_block_delta',dict(index=i,delta=dict(type='text_delta',text=w))); time.sleep(.02)
            else:
                ev('content_block_start',dict(index=i,content_block=dict(type='tool_use',id=f'toolu_{time.time_ns()}',name=b[1],input={})))
                ev('content_block_delta',dict(index=i,delta=dict(type='input_json_delta',partial_json=json.dumps(b[2]))))
            ev('content_block_stop',dict(index=i))
        ev('message_delta',dict(delta=dict(stop_reason='tool_use' if any(b[0]=='tool' for b in blocks) else 'end_turn',stop_sequence=None),usage=dict(output_tokens=25)))
        ev('message_stop',{})
ThreadingHTTPServer(('127.0.0.1',8199),H).serve_forever()
