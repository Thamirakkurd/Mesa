f = film("open", 12); time.sleep(1.5); a = time.time()
sh("input keyevent 219"); time.sleep(0.35); keep("03_open_at_once"); time.sleep(2.2); keep("04_open"); print("BUTTONS", where())
f.wait(); adb("pull", "/sdcard/open.mp4", "open.mp4")
if not any("Translate" in x[0] for x in where()): sh("input keyevent 219"); time.sleep(2)
f = film("translate", 24); time.sleep(1)
press("Translate", 1.5); keep("05_languages"); press("Français", 0.7); keep("06_first"); time.sleep(3); keep("07_french")
if V == "role": print("CARD", where()); press("Yes", 3.5); keep("07b_after_yes")
sh("input swipe 540 1700 540 1000 350"); time.sleep(0.15); keep("08_moving"); time.sleep(1.6); keep("09_scrolled"); time.sleep(1); keep("09b_small")
sh("input swipe 540 1700 540 900 350"); time.sleep(1.8); keep("10_scrolled_more"); f.wait(); adb("pull", "/sdcard/translate.mp4", "translate.mp4")
sh("input swipe 540 700 540 2100 250"); time.sleep(1.8); keep("11_back_up")
print("BUTTONS", where()); press("Mesa Assistant.", 1.2); keep("12_pill_again"); press("Original", 1.0); keep("13_original"); press("French", 1.0); keep("14_french_again")
say("select text"); time.sleep(2.2); keep("15_select"); sh("input tap 500 1330"); time.sleep(1.2); keep("16_marked"); print("BUTTONS", where())
sh("input swipe 300 1180 700 1330 500"); time.sleep(1); keep("17_pulled")
sh("input tap 500 1330"); time.sleep(1.2); press("Ask", 2.0); keep("18_ask"); sh("input text 'When%sdoes%sit%sopen,%sand%scan%sI%sgo%sby%scar?'"); time.sleep(1); keep("19_typed"); press("Send", 1.0); keep("20_answering"); time.sleep(2.5); keep("21_answer"); print("BUTTONS", where())
say("and by car?"); time.sleep(3); keep("22_more")
sh("input tap 540 260"); time.sleep(1.5); keep("23_outside"); 
say("stop translating"); time.sleep(1); print("TOP", sh("dumpsys activity activities | grep -m1 topResumedActivity")); sh("input tap 540 260"); time.sleep(1); keep("24_after")
sh("input keyevent 219"); time.sleep(1.5); press("Summarise", 1.2); keep("25_summary_begins"); time.sleep(3); keep("26_summary")
sh("input tap 540 260"); time.sleep(1.2)
sh("am start -W -a android.settings.SETTINGS"); time.sleep(4); sh("cmd uimode night yes"); time.sleep(3); sh("input keyevent 219"); time.sleep(1.5); press("Translate", 3.5); keep("27_settings_dark"); sh("input swipe 540 1700 540 900 350"); time.sleep(2.4); keep("28_settings_scrolled")
press("Mesa Assistant.", 1.0); keep("29_pill"); 
x = where(); 
for b in x:
    if b[0] == "To French" or b[0].startswith("To "): sh(f"input tap {b[1]} {b[2]}"); time.sleep(1.2); break
keep("30_languages_again"); press("کوردی", 4); keep("31_kurdish")
say("show the original"); time.sleep(1); sh("cmd uimode night no"); sh("input keyevent 3"); time.sleep(2); keep("32_home")
# Not running at all: the power button has to start everything.
sh(f"am force-stop {P}"); time.sleep(4); print("ROLE AFTER STOP", sh("cmd role get-role-holders android.app.role.ASSISTANT"), "pid", sh(f"pidof {P}")); f = film("cold", 14); time.sleep(1.2); sh("input keyevent 219"); time.sleep(1); keep("33_cold_1s"); time.sleep(2); keep("34_cold_3s"); time.sleep(4); keep("35_cold_7s"); f.wait(); adb("pull", "/sdcard/cold.mp4", "cold.mp4")
