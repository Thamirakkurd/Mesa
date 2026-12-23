import subprocess,socket,json,base64,time,threading
def adb(*a,t=40): return subprocess.run(["adb",*a],capture_output=True,text=True,timeout=t).stdout
def sh(c,t=40): return adb("shell",c,t=t)
sh("settings put global window_animation_scale 1"); sh("pm clear com.google.android.contacts"); time.sleep(3)
class Driver:
    def __init__(s,v,port):
        adb("push",f"{v}.zip","/data/local/tmp/"); adb("reverse",f"tcp:{port}",f"tcp:{port}")
        srv=socket.socket(); srv.bind(("127.0.0.1",port)); srv.listen(8); srv.settimeout(15)
        s.p=subprocess.Popen(["adb","shell",f"MESA_DRIVER_TOKEN=token CLASSPATH=/data/local/tmp/{v}.zip app_process /system/bin com.thamir.mesa.driver.Main {port}"])
        s.c={}
        while len(s.c)<4:
            k,_=srv.accept(); f=k.makefile("rwb"); role=f.readline().decode().split()[-1]; s.c[role]=f
        s.log=[]; threading.Thread(target=s.listen,daemon=True).start()
    def listen(s):
        try:
            for l in s.c["events"]:
                l=l.decode().strip()
                if l.startswith("K"): s.log.append((time.time(),l))
        except Exception: pass
    def ask(s,l):
        t=time.time(); f=s.c["cmd"]; f.write((l+"\n").encode()); f.flush(); a=f.readline().decode().strip(); return a,(time.time()-t)*1000
    def boxes(s):
        j=json.loads(s.ask("TREE 0")[0][5:]); return [(n.get("t",""),n["b"],n.get("fc",False),n.get("hi",False)) for n in j["nodes"] if n.get("c","").endswith("EditText")], j
    def tap(s,b): return s.ask(f"TAP {(b[0]+b[2])//2} {(b[1]+b[3])//2} 0")
    def type(s,t): return s.ask("SET_TEXT "+base64.b64encode(t.encode()).decode()+" 0")
    def end(s):
        try: s.ask("QUIT")
        except Exception: pass
        time.sleep(1); s.p.kill()
def boxes_named(d):
    b,j=d.boxes(); return b
def contact(d,name,number,load,gap):
    sh("am force-stop com.google.android.contacts")
    sh("am start -W -a android.intent.action.INSERT -t vnd.android.cursor.dir/contact")
    for _ in range(40):
        b=boxes_named(d)
        if len(b)>=4: break
        time.sleep(.5)
    busy=[subprocess.Popen(["adb","shell","timeout 25 sh -c 'while :; do :; done'"]) for _ in range(load)]
    k=time.time(); out=[]
    # As Mesa does it: look, press, write, look, press, write.
    for want,text in (("First name",name),("+1",number)):
        b=boxes_named(d); hit=[x for x in b if x[0]==want] or [x for x in b if want in x[0]]
        if not hit:
            sh("input swipe 540 1200 540 700 300"); time.sleep(1); b=boxes_named(d); hit=[x for x in b if want in x[0]]
        if not hit: out.append(f"no box {want}: {[x[0] for x in b]}"); continue
        d.tap(hit[0][1]); time.sleep(gap); a,ms=d.type(text); out.append((a,round(ms)))
        if a!="OK":
            time.sleep(1); b=boxes_named(d); hit=[x for x in b if want in x[0]]
            if not hit: sh("input swipe 540 1100 540 700 300"); time.sleep(1); b=boxes_named(d); hit=[x for x in b if want in x[0]]
            if hit: d.tap(hit[0][1]); a,ms=d.type(text); out.append(("again",a,round(ms)))
    show=lambda: [x[0] for x in boxes_named(d) if x[0] not in("Last name","Company")]
    time.sleep(.3); out.append(("right after",show())); time.sleep(3); out.append(("later",show()))
    out.append([(round(t-k,2),l) for t,l in d.log if t>k]); print("  ",out)
    for p in busy: p.kill()
    sh("input keyevent 4"); sh("input keyevent 4"); time.sleep(1); sh("am force-stop com.google.android.contacts")
time.sleep(25); sh("input keyevent 82"); print(sh("id; getprop sys.user.0.ce_available; echo"))
for v,port in (("new",9200),("fix",9100)):
    for tries in range(4):
        try: d=Driver(v,port+tries); break
        except Exception as e: print("  no start",repr(e)); time.sleep(8); print("=====",v)
    for load,gap in ((0,0),(0,.4),(4,.4)):
        print(" load",load,"wait",gap)
        for name,num in (("Sara","07501234567"),("ڕێبوار","٠٧٥٠١٢٣٤٥٦٧")):
            try: contact(d,name,num,load,gap)
            except Exception as e: print("  broke",repr(e))
    for k in range(3):
      try:
        sh("am force-stop com.google.android.contacts"); sh("am start -W -n com.google.android.contacts/com.android.contacts.activities.PeopleActivity"); time.sleep(2.5*k); b,j=d.boxes()
        for _ in range(20):
            s=[n for n in j["nodes"] if "earch" in n.get("t","")+n.get("d","")]
            if s: break
            time.sleep(.5); b,j=d.boxes()
        d.tap(s[0]["b"]); a=d.type("sar"); time.sleep(3); print("   contacts search",a,d.boxes()[0])
        sh("am force-stop com.android.settings"); sh("am start -W -a android.settings.SETTINGS"); time.sleep(3); b,j=d.boxes()
        s=[n for n in j["nodes"] if "earch" in n.get("t","")+n.get("d","")]
        if s: d.tap(s[0]["b"]); a=d.type("battery"); time.sleep(3); print("   settings search",a,d.boxes()[0])
        else: print("   settings",[n.get("t") for n in j["nodes"]][:12])
        sh("input keyevent 3"); time.sleep(1)
      except Exception as e: print("   broke",repr(e))
    d.end(); time.sleep(2)
