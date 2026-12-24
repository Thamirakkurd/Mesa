exec(open("game2.py").read())
sh(f"am force-stop {G}"); sh(f"am start -W -n {A}"); time.sleep(6)
exec('sh("input keyevent 219"); time.sleep(9); keep("02_open")' + open("select.py").read().split('sh("input keyevent 219"); time.sleep(9); keep("02_open")')[1])
