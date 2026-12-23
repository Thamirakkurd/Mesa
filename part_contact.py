
import threading
os.makedirs("out", exist_ok=True); going = True
def watch():
    i = 0
    while going:
        raw = adb("exec-out", "screencap", "-p", raw=True); at = sh("date +%H-%M-%S.%N").strip()[:12]
        try: im = Image.open(io.BytesIO(raw)).convert("RGB"); im.resize((360, int(im.height*360/im.width))).save(f"out/{i:03d}_{at}.jpg", quality=60)
        except Exception as e: print("no picture", e)
        i += 1
threading.Thread(target=watch, daemon=True).start()
ask("create a contact named Sara with the phone number 07501234567", lambda: "0750" in phones().replace(" ", ""), keep=False, show_page=True)
going = False; time.sleep(2); print("CONTACTS", phones())
