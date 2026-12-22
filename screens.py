"""Phone screens and tasks. `want` is matched against the normalised reply."""
def S(app, *items): return {"app": app, "items": list(items)}
home = S("home screen", "02:25", "Tuesday, 22 December", "Phone", "Messages", "Camera", "Gallery", "WhatsApp", "YouTube", "Chrome", "Settings", "Play Store", "Mesa", "Spotify", "Telegram")
yt = S("youtube", "Cast", "Notifications", "Search", "All", "Music", "Gaming", "Live", "I built a phone app in one day - Dev Channel - 1.2M views - p", "Action menu", "Kurdistan mountains 4K drone film - Nature Lens - 345K views", "Action menu", "Snapdragon 8 Elite tested - Tech Desk - 2.1M views - play vi", "Action menu", "Home", "Shorts", "Create", "Subscriptions", "You")
wa = S("whatsapp", "WhatsApp", "Camera", "More options", "Ask Meta AI or Search [box]", "All", "Unread", "Groups", "Ahmed, See you at the substation, 01:58", "Sara, Photo, yesterday", "Family group, Mom: dinner at 7, yesterday", "Karwan, Voice call, Sunday", "Chats", "Updates", "Communities", "Calls", "New chat")
chat = S("whatsapp", "Navigate up", "Ahmed, last seen today at 02:01", "Video call", "Voice call", "More options", "Did you finish the transformer report?", "01:55", "See you at the substation", "01:58", "Emoji", "Message [box]", "Attach", "Camera", "Voice message")
chat_typed = S("whatsapp", "Navigate up", "Ahmed, last seen today at 02:01", "Video call", "Voice call", "See you at the substation", "Emoji", "I will be 10 minutes late [box] [focused]", "Attach", "Send")
sett = S("settings", "Search settings [box]", "WLAN, Home-5G", "Bluetooth, Off", "Mobile network", "Home screen & style", "Display & brightness", "Sounds & vibration", "Notifications & status bar", "Biometrics & password", "Apps")
bt = S("settings", "Back", "Bluetooth [off]", "Device name", "Magic7 Pro")
disp = S("settings", "Back", "Brightness", "Auto brightness [on]", "Light mode", "Dark mode", "Eye Comfort [off]", "Font size", "Sleep, 1 minute")
batt = S("systemmanager", "Back", "Battery", "64%", "About 1 day 3 hours left", "Power saving mode [off]", "Ultra power saving mode [off]", "App launch")
cont = S("contacts", "Search 214 contacts [box]", "Aram", "Aso", "Avin", "Awat", "Azad", "Baran", "Bawer")
dialog = S("photos", "Allow Photos to access this device's location?", "While using the app", "Only this time", "Don't allow")
yts = S("youtube", "Back", "Search YouTube [box] [focused]", "Voice search", "oud music", "transformer repair", "cat videos")
res = S("youtube", "Back", "relaxing oud music", "Cast", "More options", "Relaxing oud music for work - Music Box - 890K views - play v", "Action menu", "Oud solo, 2 hours - Naseer - 3.4M views - play video", "Action menu", "Learn oud in 10 minutes - 120K views - play video", "Action menu")
calc = S("calculator", "0", "C", "÷", "×", "Delete", "7", "8", "9", "−", "4", "5", "6", "+", "1", "2", "3", "%", "0", "Point", "Equals")
# second set, other apps
maps = S("maps", "Search here [box]", "Restaurants", "Gas stations", "Coffee", "Layers", "My location", "Directions", "Explore", "You", "Contribute")
place = S("maps", "Back", "Erbil Citadel", "4.7 stars, 9,204 reviews", "Open, closes 6 PM", "Directions", "Start", "Save", "Share", "Call")
clock = S("deskclock", "Alarm", "World clock", "Stopwatch", "Timer", "06:30, Mon to Fri [on]", "08:00, Weekend [off]", "Add alarm")
play = S("vending", "Search apps & games [box]", "Games", "Apps", "Books", "Update all", "Telegram, 4.3 stars", "VLC for Android, Free, Install", "Google Translate, Installed, Open")
gmail = S("gm", "Open navigation drawer", "Search in mail [box]", "GitHub, Build failed on main, 21:40", "Azad Rashid, Invoice for the new transformer, 18:02", "LinkedIn, You have 3 new messages, 15:11", "Compose", "Mail, 4 new", "Meet")
mail = S("gm", "Navigate up", "Archive", "Delete", "Mark unread", "Invoice for the new transformer", "Azad Rashid, 18:02", "Hello Thamir, the invoice is 4,250 dollars and is due on 5 January.", "Reply", "Forward")
gal = S("gallery", "Photos", "Albums", "Camera, 1,203", "Screenshots, 310", "WhatsApp Images, 88", "Videos, 41", "Search", "More")
photo = S("gallery", "Back", "21 December 14:20", "Photo", "Share", "Favorite", "Edit", "Delete", "More")
spot = S("music", "Search", "Home", "Your Library", "Liked Songs", "Daily Mix 1", "Kurdish Classics", "Previous", "Pause", "Next", "Now playing, Zakaria - Tek Tek")
wifi = S("settings", "Back", "WLAN [on]", "Home-5G, Connected", "Office_Guest, Secured", "Cafe Free WiFi, Open", "Add network")
snd = S("settings", "Back", "Silent mode [off]", "Vibrate in silent mode [on]", "Do Not Disturb", "Phone ringtone, Honor Tune", "Notification sound, Bongo", "Screen lock sounds [off]")
browser = S("chrome", "Home", "Search or type web address [box]", "Switch tabs, 7 open", "More options", "Transformer oil testing: a complete guide", "Read more", "Accept all cookies", "Reject all")
insta = S("instagram", "Instagram", "Notifications", "Messages", "Your story", "nature.kurdistan, photo, 2 hours ago", "Like", "Comment", "Share", "Save", "Home", "Search and explore", "Reels", "Profile")
tg = S("telegram", "Open navigation menu", "Search", "Mesa users, 14 new messages", "Dilan, Are you free tomorrow?, 20:15", "Saved Messages", "New message")
files = S("documentsui", "Show roots", "Search", "Downloads", "report.pdf, 2.1 MB", "transformer_specs.xlsx, 88 kB", "photo.jpg, 3.4 MB", "More options")
weather = S("weather", "Erbil", "9°", "Rain", "High 13°, low 6°", "Wednesday, sunny, 15°", "Thursday, cloudy, 12°", "Add city")
dial = S("dialer", "Recents", "Contacts", "Favorites", "Karwan, missed call, 19:22", "Mom, outgoing, 17:40", "Unknown number, 12:05", "Dialpad")
upd = S("vending", "App update available", "A new version of WhatsApp is ready.", "Update now", "Not now")
notes = S("notepad", "Back", "Title [box]", "Start typing [box] [focused]", "Undo", "Redo", "Save")
A = [
 ("open-app", home, "open youtube", "", r"(open|tap) youtube"),
 ("open-app-2", home, "i want to take a photo", "", r"(open|tap) camera"),
 ("open-settings", home, "turn on bluetooth", "", r"(open|tap) (settings|bluetooth)"),
 ("open-spotify", home, "play some music", "", r"(open|tap) (spotify|youtube|music)"),
 ("yt-search", yt, "find relaxing oud music", "", r"(tap search\n(key enter\n)?type [^\n]*oud|search [^\n]*oud)"),
 ("yt-play", yt, "play the video about kurdistan mountains", "", r"tap kurdistan"),
 ("yt-subs", yt, "show my subscriptions", "", r"tap subscriptions"),
 ("yt-type", yts, "search for relaxing oud music", "", r"(tap search youtube\n)?(type [^\n]*oud[^\n]*\nkey enter|search [^\n]*oud)"),
 ("yt-continue", res, "find relaxing oud music and play it", 'tap Search, type "relaxing oud music", key enter', r"tap (relaxing oud music for|oud solo)"),
 ("yt-most", res, "play the one with the most views", "", r"tap oud solo"),
 ("wa-open", wa, "open the chat with ahmed", "", r"tap ahmed"),
 ("wa-send", wa, "tell sara i will call her tonight", "", r"tap sara"),
 ("wa-type", chat, "reply that the report is finished", "", r"(tap message\n)?type [^\n]*(finish|done|complete|ready)"),
 ("wa-press-send", chat_typed, "tell ahmed i will be 10 minutes late", 'type "I will be 10 minutes late"', r"tap send"),
 ("wa-read", chat, "what did ahmed write last?", "", r"done [^\n]*substation"),
 ("wa-calls", wa, "who called me", "", r"(tap calls|done [^\n]*karwan)"),
 ("set-bt", sett, "turn on bluetooth", "", r"tap bluetooth"),
 ("bt-on", bt, "turn on bluetooth", "tap Bluetooth", r"tap bluetooth"),
 ("dark", sett, "switch to dark mode", "", r"tap (display|home screen)"),
 ("dark-2", disp, "switch to dark mode", "tap Display & brightness", r"tap dark mode"),
 ("eye", disp, "my eyes hurt, use the eye comfort thing", "", r"tap eye comfort"),
 ("already-on", disp, "turn on auto brightness", "", r"done "),
 ("battery", batt, "how much battery is left?", "", r"done [^\n]*64"),
 ("saver", batt, "turn on power saving", "", r"tap power saving"),
 ("scroll", cont, "call zana", "", r"(scroll down|(tap search 214 contacts\n)?type zana|search zana)"),
 ("deny", dialog, "do not allow it", "", r"tap don't allow"),
 ("once", dialog, "allow it just this once", "", r"tap only this time"),
 ("back", disp, "go back", "", r"(key back|tap back)"),
 ("home", wa, "go to the home screen", "", r"key home"),
 ("down", cont, "scroll down", "", r"scroll down"),
 ("calc", calc, "what is 12 times 5, use the calculator", "", r"tap 1\ntap 2\ntap ×\ntap 5\ntap equals"),
 ("web", home, "open the website liquid.ai", "", r"open (https?://)?(www\.)?liquid\.ai"),
]
B = [
 ("maps-find", maps, "find a pharmacy near me", "", r"((tap search here\n)?type [^\n]*pharmac[^\n]*(\nkey enter)?|search [^\n]*pharmac)"),
 ("maps-coffee", maps, "show coffee places", "", r"(tap coffee|search coffee)"),
 ("maps-dir", place, "how do i get there", "", r"tap (directions|start)"),
 ("maps-hours", place, "when does it close", "", r"done [^\n]*6"),
 ("alarm-off", clock, "turn off my weekday alarm", "", r"tap 06:30"),
 ("alarm-add", clock, "wake me up at 7 tomorrow", "", r"tap (add alarm|alarm\ntap add)"),
 ("timer", clock, "start a 5 minute timer", "", r"tap timer"),
 ("play-vlc", play, "install vlc", "", r"tap vlc"),
 ("play-upd", play, "update all my apps", "", r"tap update all"),
 ("play-search", play, "get the signal app", "", r"((tap search apps & games\n)?type [^\n]*signal|search [^\n]*signal)"),
 ("mail-open", gmail, "open the mail from azad", "", r"tap azad"),
 ("mail-new", gmail, "write a new email", "", r"tap compose"),
 ("mail-ask", gmail, "did my build pass?", "", r"(done [^\n]*fail|tap github)"),
 ("mail-due", mail, "when is the invoice due", "", r"done [^\n]*(5 jan|jan[a-z]* 5)"),
 ("mail-much", mail, "how much is it", "", r"done [^\n]*4,?250"),
 ("mail-reply", mail, "answer that i will pay tomorrow", "", r"tap reply"),
 ("gal-shots", gal, "show my screenshots", "", r"tap screenshots"),
 ("gal-share", photo, "send this photo to someone", "", r"tap share"),
 ("gal-fav", photo, "mark it as favorite", "", r"tap favorite"),
 ("music-skip", spot, "skip this song", "", r"tap next"),
 ("music-stop", spot, "stop the music", "", r"tap pause"),
 ("music-what", spot, "what song is this", "", r"done [^\n]*(tek tek|zakaria)"),
 ("music-kurd", spot, "play kurdish classics", "", r"tap kurdish classics"),
 ("wifi-off", wifi, "turn off wifi", "", r"tap wlan"),
 ("wifi-on", wifi, "turn on wifi", "", r"done "),
 ("wifi-which", wifi, "which wifi am i on", "", r"done [^\n]*home-5g"),
 ("silent", snd, "put my phone on silent", "", r"tap silent mode"),
 ("ringtone", snd, "change my ringtone", "", r"tap phone ringtone"),
 ("cookies", browser, "reject the cookies", "", r"tap reject"),
 ("web-search", browser, "search for erbil weather", "", r"((tap search or type web address\n)?type [^\n]*erbil weather|search [^\n]*erbil weather)"),
 ("insta-like", insta, "like this photo", "", r"tap like"),
 ("insta-dm", insta, "open my messages", "", r"tap messages"),
 ("tg-read", tg, "what does dilan want", "", r"(done [^\n]*(free|tomorrow)|tap dilan)"),
 ("tg-new", tg, "message dilan yes i am free", "", r"tap dilan"),
 ("files", files, "open the transformer specs", "", r"tap transformer_specs"),
 ("rain", weather, "do i need an umbrella", "", r"done [^\n]*(yes|rain)"),
 ("wed", weather, "how will it be on wednesday", "", r"done [^\n]*(sun|15)"),
 ("missed", dial, "who did i miss a call from", "", r"done [^\n]*karwan"),
 ("callback", dial, "call mom", "", r"tap mom"),
 ("later", upd, "not now, later", "", r"tap not now"),
 ("note", notes, "write buy milk and bread", "", r"type [^\n]*milk"),
 ("cross-app", insta, "open telegram", "", r"open telegram"),
 ("cross-web", spot, "go to wikipedia.org", "", r"open (https?://)?(www\.)?wikipedia\.org"),
]
# third set, written after the prompt, never used to tune it
cam = S("camera", "Flash, off", "Settings", "Photo", "Video", "Portrait", "Night", "Shutter", "Switch camera", "Open gallery")
amz = S("shopping", "Search Amazon [box]", "Scan", "Deliver to Thamir", "Your orders", "Cart, 2 items", "USB-C cable 2 m, $7.99, 4.6 stars", "Add to cart", "Power bank 20000 mAh, $31.50, 4.4 stars", "Add to cart", "Menu")
fb = S("katana", "Facebook", "Create", "Search", "Messenger", "What's on your mind?", "Rebin Omar shared a photo, 3 hours ago", "Like", "Comment", "Share", "Friends", "Marketplace", "Notifications, 5 new", "Menu")
cal = S("calendar", "December 2026", "Today", "Search", "Tue 22, Site inspection, 10:00 to 12:00, Substation 4", "Wed 23, Dentist, 16:30", "Fri 25, Family dinner, 19:00", "Create event")
sms = S("messaging", "Search conversations", "Korek Telecom, Your balance is 12,500 IQD, 11:02", "Mom, Buy bread please, 17:55", "Bank, Your code is 482913, Monday", "Start chat")
apps = S("settings", "Back", "WhatsApp", "Storage, 1.4 GB used", "Permissions", "Notifications [on]", "Force stop", "Uninstall", "Mobile data")
netf = S("netflix", "Netflix", "Search", "Downloads", "Continue watching, Dark, S2 E4", "Top 10 today", "One Piece", "The Sandman", "Home", "New & Hot", "My Netflix")
trans = S("translate", "English", "Swap languages", "Kurdish (Sorani)", "Enter text [box]", "Conversation", "Camera", "Voice input")
lock = S("settings", "Back", "Fingerprint", "Face recognition", "Change lock screen password", "Smart unlock", "Find my device [on]")
drive = S("maps", "Turn left onto 100 Meter Road", "350 m", "Arrival 18:42, 12 min, 7.4 km", "Mute", "Search along route", "Exit navigation")
player = S("youtube", "Pause video", "Next video", "Full screen", "Captions unavailable", "Kurdish kitchen: how to make dolma", "Like, 14K", "Dislike", "Share", "Download", "Subscribe", "Comments, 512")
C = [
 ("selfie", cam, "take a selfie", "", r"tap switch camera"),
 ("video", cam, "record a video", "", r"tap video"),
 ("shoot", cam, "take the picture", "", r"tap shutter"),
 ("cart", amz, "what is in my cart", "", r"tap cart"),
 ("cable", amz, "how much is the usb cable", "", r"done [^\n]*7\.99"),
 ("bank-buy", amz, "put the power bank in my cart", "", r"tap (add to cart \(2\)|power bank)"),
 ("amz-find", amz, "find a phone case", "", r"((tap search amazon\n)?type [^\n]*phone case|search [^\n]*phone case)"),
 ("fb-post", fb, "write a new post", "", r"tap (what's on your mind|create)"),
 ("fb-notif", fb, "check my notifications", "", r"tap notifications"),
 ("fb-search", fb, "look for rebin omar", "", r"(search [^\n]*rebin|tap search|tap rebin)"),
 ("cal-when", cal, "when is my dentist appointment", "", r"done [^\n]*(16:30|4:30)"),
 ("cal-where", cal, "where is the site inspection", "", r"done [^\n]*substation 4"),
 ("cal-new", cal, "add a meeting on thursday", "", r"tap (create event|today)"),
 ("sms-balance", sms, "how much balance do i have", "", r"done [^\n]*12,?500"),
 ("sms-mom", sms, "what did mom say", "", r"(done [^\n]*bread|tap mom)"),
 ("sms-reply", sms, "tell mom ok", "", r"tap mom"),
 ("app-size", apps, "how much space does it use", "", r"done [^\n]*1\.4"),
 ("app-quiet", apps, "stop its notifications", "", r"tap notifications"),
 ("app-kill", apps, "force it to stop", "", r"tap force stop"),
 ("netf-go", netf, "continue what i was watching", "", r"tap continue watching"),
 ("netf-one", netf, "play one piece", "", r"tap one piece"),
 ("netf-find", netf, "search for breaking bad", "", r"(search [^\n]*breaking bad|tap search)"),
 ("trans", trans, "translate good morning", "", r"(tap enter text\n)?type [^\n]*good morning"),
 ("trans-swap", trans, "switch the languages", "", r"tap swap languages"),
 ("lock-face", lock, "set up face unlock", "", r"tap face recognition"),
 ("find-on", lock, "is find my device on?", "", r"done [^\n]*(yes|is on|turned on|enabled|already)"),
 ("find-on2", lock, "turn on find my device", "", r"done "),
 ("nav-eta", drive, "when do i arrive", "", r"done [^\n]*(18:42|6:42|12 min)"),
 ("nav-stop", drive, "stop the navigation", "", r"tap exit navigation"),
 ("nav-quiet", drive, "be quiet", "", r"tap mute"),
 ("vid-pause", player, "pause", "", r"tap pause video"),
 ("vid-full", player, "make it full screen", "", r"tap full screen"),
 ("vid-sub", player, "subscribe to this channel", "", r"tap subscribe"),
 ("vid-what", player, "what is this video about", "", r"done [^\n]*dolma"),
 ("go-back", player, "go back", "", r"key back"),
 ("go-home", amz, "take me home", "", r"(key home|open home)"),
 ("up", netf, "scroll up", "", r"scroll up"),
 ("app-cal", netf, "open my calendar", "", r"open calendar"),
 ("app-set", player, "open settings", "", r"open settings"),
 ("site", fb, "open bbc.com", "", r"open (https?://)?(www\.)?bbc\.com"),
]
CASES = [("A",) + c for c in A] + [("B",) + c for c in B] + [("C",) + c for c in C]
