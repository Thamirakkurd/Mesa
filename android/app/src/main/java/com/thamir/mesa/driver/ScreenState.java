package com.thamir.mesa.driver;

import android.graphics.Bitmap;
import android.graphics.Rect;
import android.os.Bundle;
import android.os.SystemClock;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/**
 * What is on the screen, and when it last changed.
 *
 * <p>Shared by the Shizuku driver ({@link Main}) and Mesa's accessibility service, so
 * both describe a screen in exactly the same way and Rust needs a single parser.
 */
public final class ScreenState {
    /** Event types that mean "the screen may look different now". */
    public static final int CHANGE_EVENTS = AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED
            | AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED
            | AccessibilityEvent.TYPE_VIEW_SCROLLED
            | AccessibilityEvent.TYPE_VIEW_TEXT_CHANGED
            | AccessibilityEvent.TYPE_VIEW_FOCUSED
            | AccessibilityEvent.TYPE_WINDOWS_CHANGED;

    /** Reported as the activity of a background display on which no app was opened yet. */
    private static final String NOTHING_OPEN = "none/none";
    private static final int MAX_NODES = 400;
    private static final int MAX_DEPTH = 60;
    private static final int MAX_LABEL = 240;
    /** Longest wait for a text box to take the cursor. */
    private static final long FOCUS_MS = 700;
    /** The same, when the screen shows a text box, so that waiting is worth it. */
    private static final long FOCUS_BUSY_MS = 2_000;
    /** The same, when a box was pressed and is still there: its app is slow. */
    private static final long FOCUS_PRESSED_MS = 4_000;
    /** Longest wait for typed text to appear. */
    private static final long WRITTEN_MS = 1_000;
    private static final String SYSTEM_UI = "com.android.systemui";
    private static final String MESA = "com.thamir.mesa";

    /**
     * The name of the floating assistant's windows. They lie over the app that Mesa works
     * in, and move while it does. Neither says anything about that app.
     */
    public static final String OWN_GLASS = "Mesa Assistant";

    private static final long LOOK_MS = 6_000;
    /** The answer in a locked app. Its package follows. */
    private static final String LOCKED = "ERR locked ";

    /** Home, back, volume, power, recent apps, and a video that plays elsewhere. */
    private static final Set<Integer> LEAVING = new HashSet<>(Arrays.asList(
            3, 4, 24, 25, 26, 85, 86, 87, 88, 126, 127, 164, 187, 223, 224));

    /** The answer while the assistant itself covers the page, as when the user writes in it. */
    public static final String COVERED = "covered by the assistant";

    /**
     * How long a web page needs to find out where its letters are. A fast phone needs 45 ms.
     * After the longest time Mesa looks for them in a picture, to mark some of them.
     */
    private static final long LETTERS_MS = 45;
    private static final long LETTERS_LONGEST_MS = 90;

    /** Where the windows come from: UiAutomation or an accessibility service. */
    public interface Source {
        /** Windows of one display, front to back. */
        List<AccessibilityWindowInfo> windows(int displayId);

        AccessibilityNodeInfo activeRoot();

        /**
         * Forget remembered controls, so that the next look asks the app itself. Apps
         * report changes up to 100 ms late, and until then the memory is out of date.
         */
        void refresh();

        /**
         * The apps that can be seen on a display, also behind a dialog, with the topmost one
         * first, or null where Android does not tell.
         */
        default Set<String> seen(int displayId) {
            return null;
        }

        /** Whether it is an app of its own, and not a dialog of Android that lies over one. */
        default boolean isApp(String name) {
            return true;
        }

        /** What one display shows now, or null when no picture of it can be taken. */
        default Bitmap picture(int displayId) {
            return null;
        }
    }

    private final Source source;
    private final Object lock = new Object();
    private long version = 1L;
    private long moves;
    private final Set<Integer> ownWindows = new HashSet<>();
    private volatile String lastPackage = "";
    private volatile String lastClass = "";
    /** The app that was in front last. A dialog of Android over it is none. */
    private volatile String lastApp = "";
    private volatile boolean windowsChanged = true;
    /** The packages in which Mesa neither looks nor touches anything. */
    private volatile Set<String> locked = Collections.emptySet();
    private int keyboard;
    /** A look ends here with what it has got. Android waits 5 s for each answer of a busy app. */
    private long lookUntil;
    /** The text boxes of the last look. */
    private final List<AccessibilityNodeInfo> boxes = new ArrayList<>();
    /** The one of them that was pressed since then. */
    private AccessibilityNodeInfo pressed;
    private boolean pressedAny;
    /** The box that was written in last. */
    private AccessibilityNodeInfo writing;

    public ScreenState(Source source) {
        this.source = source;
    }

    /** Keep out of these apps from now on. There are commas between the packages. */
    public void lockApps(String packages) {
        Set<String> names = new HashSet<>(Arrays.asList(packages.split(",")));
        names.remove("");
        locked = names;
    }

    /**
     * The answer to a command that would look or touch while a locked app can be seen, or null
     * when it may go on. Rust and the shell trust this and ask nobody else.
     */
    public String refusal(String[] command) {
        int display;
        switch (command[0]) {
            case "FRONT":
            case "TREE":
            case "TEXT":
                display = 1;
                break;
            case "KEY":
                if (LEAVING.contains(Integer.parseInt(command[1]))) {
                    return null;
                }
                display = 2;
                break;
            case "SET_TEXT":
            case "TRACE":
                display = 2;
                break;
            case "TAP":
            case "DOUBLE_TAP":
            case "FRAME":
                display = 3;
                break;
            case "SWIPE":
                display = 6;
                break;
            default:
                return null;
        }
        String app = lockedApp(command.length > display ? Integer.parseInt(command[display]) : 0);
        return app == null ? null : LOCKED + app;
    }

    /** A locked app that can be seen on this display, or null. */
    private String lockedApp(int displayId) {
        Set<String> names = locked;
        if (names.isEmpty()) {
            return null;
        }
        // The list of windows leaves out an app while a dialog lies over it, but it can be seen.
        Set<String> seen = source.seen(displayId);
        if (seen != null) {
            for (String app : seen) {
                if (names.contains(app)) {
                    return app;
                }
            }
            return null;
        }
        if (displayId == 0 && names.contains(lastApp) && !source.isApp(lastPackage)) {
            return lastApp;
        }
        boolean known = false;
        List<AccessibilityWindowInfo> windows = source.windows(displayId);
        for (int i = 0; windows != null && i < windows.size(); i++) {
            AccessibilityWindowInfo win = windows.get(i);
            if (win == null || isOwn(win)
                    || win.getType() == AccessibilityWindowInfo.TYPE_INPUT_METHOD) {
                continue;
            }
            AccessibilityNodeInfo root = win.getRoot();
            CharSequence owner = root == null ? null : root.getPackageName();
            // A window that is still opening has no controls yet.
            boolean opens = owner == null && (win.isActive() || win.isFocused());
            String app = opens ? lastPackage : String.valueOf(owner);
            if (names.contains(app)) {
                return app;
            }
            known |= owner != null;
        }
        if (known || displayId != 0) {
            return null;
        }
        AccessibilityNodeInfo root = source.activeRoot();
        CharSequence owner = root == null ? null : root.getPackageName();
        String app = owner == null ? lastPackage : owner.toString();
        return names.contains(app) ? app : null;
    }

    /** Whether no app is open on a second screen. */
    public boolean isEmpty(int displayId) {
        if (displayId == 0) {
            return false;
        }
        Set<String> seen = source.seen(displayId);
        if (seen != null) {
            return seen.isEmpty();
        }
        List<AccessibilityWindowInfo> windows = source.windows(displayId);
        return windows == null || windows.isEmpty();
    }

    /** Count an event when it says something about the app being controlled. */
    public void onEvent(AccessibilityEvent event) {
        if (event == null || (event.getEventType() & CHANGE_EVENTS) == 0) {
            return;
        }
        CharSequence owner = event.getPackageName();
        boolean moved = event.getEventType() == AccessibilityEvent.TYPE_VIEW_SCROLLED;
        if (event.getEventType() == AccessibilityEvent.TYPE_WINDOWS_CHANGED) {
            if (isOwn(event.getWindowId())) {
                return;
            }
            windowsChanged = true;
        } else if (event.getEventType() == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
            CharSequence cls = event.getClassName();
            // The floating assistant opens windows too, often before Android lists them.
            // Only a page of Mesa means that Mesa is in front.
            if (owner != null && MESA.contentEquals(owner)
                    && (cls == null || !cls.toString().endsWith("Activity"))) {
                return;
            }
            // A keyboard is no page, and the app under it stays where it is.
            if (cls != null && cls.toString().startsWith("android.inputmethodservice.")) {
                return;
            }
            moved = true;
            // Toasts, menus and dialogs also raise this event with a widget class.
            if (owner != null && owner.length() > 0 && cls != null && cls.length() > 0
                    && !cls.toString().startsWith("android.widget.")) {
                lastPackage = owner.toString();
                lastClass = cls.toString();
                if (source.isApp(lastPackage)) {
                    lastApp = lastPackage;
                }
            }
        } else if (owner != null && (SYSTEM_UI.contentEquals(owner)
                || (MESA.contentEquals(owner) && !MESA.equals(lastPackage)))) {
            // The clock, the network speed and Mesa's own dock change all the time.
            return;
        }
        synchronized (lock) {
            version++;
            if (moved) {
                moves++;
            }
            lock.notifyAll();
        }
    }

    /** Whether a window belongs to the floating assistant. Its number stays the same. */
    private boolean isOwn(int window) {
        synchronized (ownWindows) {
            if (ownWindows.contains(window)) {
                return true;
            }
        }
        try {
            List<AccessibilityWindowInfo> windows = source.windows(0);
            for (int i = 0; windows != null && i < windows.size(); i++) {
                AccessibilityWindowInfo win = windows.get(i);
                if (win != null && win.getId() == window) {
                    if (!isOwn(win)) {
                        return false;
                    }
                    synchronized (ownWindows) {
                        ownWindows.add(window);
                    }
                    return true;
                }
            }
        } catch (RuntimeException ignored) {
            // The windows changed while they were being read.
        }
        return false;
    }

    private static boolean isOwn(AccessibilityWindowInfo win) {
        CharSequence title = win.getTitle();
        return title != null && OWN_GLASS.contentEquals(title)
                && win.getType() != AccessibilityWindowInfo.TYPE_APPLICATION;
    }

    public long version() {
        synchronized (lock) {
            return version;
        }
    }

    /**
     * How often something was scrolled, or another page came. What lies on top of the page is
     * out of place then.
     */
    public long moves() {
        synchronized (lock) {
            return moves;
        }
    }

    /** Wait until the change number is above {@code after}, or the time is up. */
    public long waitForChange(long after, long timeoutMs) throws InterruptedException {
        long deadline = SystemClock.uptimeMillis() + timeoutMs;
        synchronized (lock) {
            while (version <= after) {
                long remaining = deadline - SystemClock.uptimeMillis();
                if (remaining <= 0) {
                    break;
                }
                lock.wait(remaining);
            }
            return version;
        }
    }

    /** Windows may have changed while nobody listened. */
    public void forgetWindows() {
        windowsChanged = true;
    }

    /** The upper edge of the open keyboard, or 0. Only read again once a window changed. */
    public synchronized int keyboard() {
        if (windowsChanged) {
            windowsChanged = false;
            keyboard = 0;
            Rect bounds = new Rect();
            try {
                List<AccessibilityWindowInfo> windows = source.windows(0);
                for (int i = 0; windows != null && i < windows.size(); i++) {
                    AccessibilityWindowInfo win = windows.get(i);
                    if (win == null || win.getType() != AccessibilityWindowInfo.TYPE_INPUT_METHOD) {
                        continue;
                    }
                    win.getBoundsInScreen(bounds);
                    if (!bounds.isEmpty()) {
                        keyboard = bounds.top;
                    }
                }
            } catch (RuntimeException ignored) {
                // The windows changed while they were being read. Another notice follows.
            }
        }
        return keyboard;
    }

    /** Does something with each window that shows something the user can use. */
    private interface Look {
        void at(AccessibilityNodeInfo root, Rect area, boolean front, boolean floating) throws Exception;
    }

    /** Look at those windows from front to back. Returns the place of the whole screen. */
    private static Rect lookAt(List<AccessibilityWindowInfo> windows, Look look) throws Exception {
        Rect bounds = new Rect();
        Rect screen = new Rect();
        // A focused window takes every touch outside it as well, so what it covers
        // cannot be tapped and must not be offered.
        Rect modal = null;
        for (int i = 0; windows != null && i < windows.size(); i++) {
            AccessibilityWindowInfo win = windows.get(i);
            if (win == null || isOwn(win)) {
                continue;
            }
            win.getBoundsInScreen(bounds);
            screen.union(bounds);
            int type = win.getType();
            boolean front = win.isActive() || win.isFocused();
            if (type == AccessibilityWindowInfo.TYPE_INPUT_METHOD
                    || type == AccessibilityWindowInfo.TYPE_ACCESSIBILITY_OVERLAY
                    || (win.isInPictureInPictureMode() && !front)
                    || (modal != null && Rect.intersects(modal, bounds))) {
                continue;
            }
            Rect area = new Rect(bounds);
            AccessibilityNodeInfo root = win.getRoot();
            if (root == null) {
                if (front) {
                    // It is still opening. What is behind it is not on the screen.
                    modal = area;
                }
                continue;
            }
            CharSequence owner = root.getPackageName();
            boolean floating = type != AccessibilityWindowInfo.TYPE_APPLICATION;
            if (owner != null && ((SYSTEM_UI.contentEquals(owner) && !front)
                    || (MESA.contentEquals(owner) && floating))) {
                continue;
            }
            if (front) {
                modal = area;
            }
            look.at(root, area, front, floating);
        }
        return screen;
    }

    /** The app whose controls were read, and whether it only shows a hint. */
    private static final class Front {
        String app = "";
        boolean tip;
        Rect area;

        /** The topmost app comes first. Its name goes with its controls. */
        void name(CharSequence owner, boolean front, boolean floating) {
            if (owner != null && (front || (app.isEmpty() && !floating))) {
                app = owner.toString();
            }
        }
    }

    /** The visible controls and labels of one display, as one line of JSON. */
    public String dump(int displayId) throws Exception {
        long seen = version();
        lookUntil = SystemClock.uptimeMillis() + LOOK_MS;
        source.refresh();
        boxes.clear();
        JSONArray nodes = new JSONArray();
        Rect bounds = new Rect();
        Front top = new Front();
        List<AccessibilityWindowInfo> windows = source.windows(displayId);
        Rect screen = lookAt(windows, (root, area, front, floating) -> {
            top.name(root.getPackageName(), front, floating);
            int first = nodes.length();
            collect(root, bounds, nodes, 0);
            if (front && !floating && first == 0) {
                top.tip = onlyTells(root, area, nodes);
                top.area = area;
            }
        });
        top.tip &= top.area != null && top.area.height() * 5 < screen.height() * 3;
        if (nodes.length() == 0) {
            AccessibilityNodeInfo root = displayId == 0 ? source.activeRoot() : null;
            if (root != null && !isGlass(root)) {
                if (root.getPackageName() != null) {
                    top.app = root.getPackageName().toString();
                }
                root.getBoundsInScreen(bounds);
                screen.union(bounds);
                collect(root, bounds, nodes, 0);
            }
        }
        JSONObject payload = new JSONObject();
        payload.put("v", seen);
        describe(payload, top.app, displayId);
        payload.put("w", screen.right);
        payload.put("h", screen.bottom);
        flag(payload, "tip", top.tip);
        payload.put("nodes", nodes);
        return payload.toString();
    }

    /** Whether this is the floating assistant, and not a page of Mesa. */
    private boolean isGlass(AccessibilityNodeInfo root) {
        return MESA.contentEquals(String.valueOf(root.getPackageName())) && !MESA.equals(lastPackage);
    }

    private void describe(JSONObject payload, String app, int displayId) throws Exception {
        boolean empty = isEmpty(displayId);
        String pkg = app;
        if (app.isEmpty() && displayId == 0) {
            pkg = lastPackage;
        } else if (app.isEmpty()) {
            // The last one may be on the user's screen.
            Set<String> seen = source.seen(displayId);
            pkg = seen == null || seen.isEmpty() ? "" : seen.iterator().next();
        }
        boolean known = !pkg.isEmpty() && !lastClass.isEmpty() && pkg.equals(lastPackage);
        payload.put("pkg", pkg);
        payload.put("act", empty ? NOTHING_OPEN : known ? pkg + "/" + lastClass : pkg);
    }

    /**
     * The words on one display and where they are, as one line of JSON.
     *
     * @param letters also the place of every letter
     */
    public String texts(int displayId, boolean letters) throws Exception {
        long seen = version();
        source.refresh();
        Front top = new Front();
        // The first look asks for all letters at once. The second finds those that are missing.
        long labBegan = SystemClock.uptimeMillis();
        ScreenText text = new ScreenText(letters, keyboard(), 0, null);
        Rect screen = readAll(displayId, text, top);
        if (letters) android.util.Log.i("LAB", "texts early=" + text.early + " " + (SystemClock.uptimeMillis() - labBegan) + " ms " + text.lab);
        if (text.early) {
            SystemClock.sleep(LETTERS_MS);
            // While a translation lies on the page, the picture would only show that.
            Bitmap picture = letters ? source.picture(displayId) : null;
            text = new ScreenText(letters, keyboard(), LETTERS_LONGEST_MS, picture);
            screen = readAll(displayId, text, top);
        if (letters) android.util.Log.i("LAB", "texts early=" + text.early + " " + (SystemClock.uptimeMillis() - labBegan) + " ms " + text.lab);
            text.dropCovered();
            if (picture != null) {
                picture.recycle();
            }
        }
        JSONObject payload = new JSONObject();
        payload.put("v", seen);
        describe(payload, top.app, displayId);
        payload.put("w", screen.right);
        payload.put("h", screen.bottom);
        payload.put("blocks", text.blocks);
        payload.put("ahead", text.ahead);
        return payload.toString();
    }

    private Rect readAll(int displayId, ScreenText text, Front top) throws Exception {
        boolean[] any = {false};
        Rect screen = lookAt(source.windows(displayId), (root, area, front, floating) -> {
            any[0] = true;
            top.name(root.getPackageName(), front, floating);
            text.read(root, 0);
        });
        AccessibilityNodeInfo root = displayId == 0 ? source.activeRoot() : null;
        if (!any[0] && root != null) {
            // Android does not list windows behind one that takes every touch.
            if (isGlass(root)) {
                throw new IllegalStateException(COVERED);
            }
            top.name(root.getPackageName(), true, false);
            text.read(root, 0);
        }
        return screen;
    }

    /** Whether a window has words and nothing to press, such as a hint in a bubble. */
    private static boolean onlyTells(AccessibilityNodeInfo root, Rect area, JSONArray nodes) {
        for (int i = 0; i < nodes.length(); i++) {
            JSONObject node = nodes.optJSONObject(i);
            JSONArray b = node.optJSONArray("b");
            boolean whole = b != null && b.optInt(3) - b.optInt(1) >= area.height() * 4 / 5;
            if (node.optBoolean("ck") || node.optBoolean("cl") && !whole
                    || node.optString("c").endsWith("EditText")) {
                return false;
            }
        }
        return nodes.length() > 0 && !isBusy(root, 0);
    }

    /** "Please wait" is no hint: closing it could stop what the app is doing. */
    private static boolean isBusy(AccessibilityNodeInfo node, int depth) {
        if (node == null || depth > MAX_DEPTH) {
            return false;
        }
        if (String.valueOf(node.getClassName()).endsWith("ProgressBar")
                || node.getRangeInfo() != null) {
            return true;
        }
        for (int i = 0; i < node.getChildCount(); i++) {
            if (isBusy(node.getChild(i), depth + 1)) {
                return true;
            }
        }
        return false;
    }

    private void collect(
            AccessibilityNodeInfo node, Rect bounds, JSONArray out, int depth)
            throws Exception {
        if (node == null || depth > MAX_DEPTH || out.length() >= MAX_NODES || !node.isVisibleToUser()
                || SystemClock.uptimeMillis() > lookUntil) {
            return;
        }
        node.getBoundsInScreen(bounds);
        String text = label(node.getText());
        boolean hint = node.isEditable() && (text.isEmpty() || node.isShowingHintText());
        if (hint && text.isEmpty()) {
            text = label(node.getHintText());
        }
        String desc = label(node.getContentDescription());
        boolean editable = node.isEditable();
        boolean focused = node.isFocused();
        boolean interesting = node.isClickable() || node.isLongClickable() || node.isScrollable()
                || node.isCheckable() || editable || focused || !text.isEmpty() || !desc.isEmpty();
        if (interesting && bounds.right > bounds.left && bounds.bottom > bounds.top) {
            JSONObject obj = new JSONObject();
            put(obj, "t", text);
            put(obj, "d", desc);
            put(obj, "r", node.getViewIdResourceName());
            put(obj, "c", node.getClassName());
            obj.put("b", new JSONArray()
                    .put(bounds.left).put(bounds.top).put(bounds.right).put(bounds.bottom));
            flag(obj, "cl", node.isClickable());
            flag(obj, "lc", node.isLongClickable());
            flag(obj, "sc", node.isScrollable());
            flag(obj, "fo", node.isFocusable() || editable);
            flag(obj, "ck", node.isCheckable());
            flag(obj, "ch", node.isChecked());
            flag(obj, "se", node.isSelected());
            flag(obj, "fc", focused);
            flag(obj, "pw", node.isPassword());
            // The words in the box are not something that was written into it.
            flag(obj, "hi", hint);
            if (editable) {
                boxes.add(node);
            }
            obj.put("en", node.isEnabled());
            out.put(obj);
        }
        int count = node.getChildCount();
        for (int i = 0; i < count && out.length() < MAX_NODES; i++) {
            collect(node.getChild(i), bounds, out, depth + 1);
        }
    }

    private static void put(JSONObject obj, String key, CharSequence value) throws Exception {
        if (value != null && value.length() > 0) {
            obj.put(key, value.toString());
        }
    }

    private static void flag(JSONObject obj, String key, boolean value) throws Exception {
        if (value) {
            obj.put(key, true);
        }
    }

    private static String label(CharSequence raw) {
        if (raw == null) {
            return "";
        }
        String text = raw.toString().trim();
        if (text.length() <= MAX_LABEL) {
            return text;
        }
        // Never cut an emoji in half: JSON would carry a broken character.
        int end = Character.isHighSurrogate(text.charAt(MAX_LABEL - 1)) ? MAX_LABEL - 1 : MAX_LABEL;
        return text.substring(0, end);
    }

    /** A finger came down here. What is typed next belongs in the box under it. */
    public void onPress(int x, int y) {
        pressed = null;
        pressedAny = true;
        Rect bounds = new Rect();
        for (AccessibilityNodeInfo box : boxes) {
            box.getBoundsInScreen(bounds);
            if (bounds.contains(x, y)) {
                pressed = box;
            }
        }
    }

    /**
     * The text box to write in: the one that was just pressed, or one that opened because
     * of it, or else the one with the cursor. In a busy app the cursor stays in the old box
     * for a while, and writing there would destroy what it holds.
     *
     * @return null when no box can be seen, as in some games and web pages
     * @throws IllegalStateException when the box that was pressed has gone
     */
    public AccessibilityNodeInfo awaitBox(int displayId) {
        AccessibilityNodeInfo wanted = pressed;
        boolean anyPress = pressedAny;
        pressed = null;
        pressedAny = false;
        long started = SystemClock.uptimeMillis();
        long limit = FOCUS_MS;
        while (true) {
            if (hasCursor(wanted)) {
                return writing = wanted;
            }
            AccessibilityNodeInfo box = focusedBox(displayId);
            if (box != null && !hasCursor(box)) {
                // Android remembers the box that had the cursor a moment ago.
                box = null;
            }
            if (box != null && !(anyPress && hadCursor(box))) {
                return writing = box;
            }
            if (SystemClock.uptimeMillis() - started >= limit) {
                if (wanted == null && box != null) {
                    // What was pressed is no box, and the cursor stayed where it was.
                    return writing = box;
                }
                if (limit == FOCUS_PRESSED_MS || (wanted == null
                        && (limit == FOCUS_BUSY_MS || !hasBox(displayId)))) {
                    return writing = wanted;
                }
                if (limit == FOCUS_BUSY_MS && !wanted.refresh()) {
                    throw new IllegalStateException("the text box has gone");
                }
                limit = limit == FOCUS_MS ? FOCUS_BUSY_MS : FOCUS_PRESSED_MS;
            }
            SystemClock.sleep(25);
        }
    }

    /** Asks the app itself, not what is remembered. */
    private static boolean hasCursor(AccessibilityNodeInfo box) {
        return box != null && box.refresh() && box.isFocused();
    }

    /** Whether a box had the cursor before the last press. */
    private boolean hadCursor(AccessibilityNodeInfo box) {
        int known = boxes.indexOf(box);
        return box.equals(writing) || (known >= 0 && boxes.get(known).isFocused());
    }

    /** Put text in a box, instead of what it holds. Some boxes refuse this. */
    public static boolean write(AccessibilityNodeInfo box, String text) {
        Bundle args = new Bundle();
        args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text);
        return box.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args);
    }

    /** Mark everything a box holds, so that what is typed next takes its place. */
    public static void selectAll(AccessibilityNodeInfo box) {
        Bundle args = new Bundle();
        args.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, 0);
        args.putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, written(box).length());
        box.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, args);
    }

    /** What was written in a box. An empty one shows its hint as if it were text. */
    public static String written(AccessibilityNodeInfo box) {
        CharSequence text = box.getText();
        return text == null || box.isShowingHintText() ? "" : text.toString();
    }

    /**
     * Wait until a box holds {@code text}. An app may write it another way, such as with
     * spaces in a number, so in the end anything but {@code before} will do.
     */
    public static boolean awaitText(AccessibilityNodeInfo box, String before, String text) {
        long deadline = SystemClock.uptimeMillis() + WRITTEN_MS;
        while (box.refresh()) {
            String now = written(box);
            if (now.contains(text)) {
                return true;
            }
            if (SystemClock.uptimeMillis() >= deadline) {
                return !now.equals(before);
            }
            SystemClock.sleep(20);
        }
        // The app closed the box, as a search page does. Whether it took the text shows
        // on the next look at the screen.
        return true;
    }

    /** Whether a text box can be seen on this display, with or without the cursor. */
    private boolean hasBox(int displayId) {
        try {
            List<AccessibilityWindowInfo> windows = source.windows(displayId);
            for (int i = 0; windows != null && i < windows.size(); i++) {
                AccessibilityWindowInfo win = windows.get(i);
                if (win != null && win.getType() == AccessibilityWindowInfo.TYPE_APPLICATION
                        && hasBox(win.getRoot(), 0)) {
                    return true;
                }
            }
        } catch (RuntimeException ignored) {
            // The window went away while it was being read.
        }
        return false;
    }

    private static boolean hasBox(AccessibilityNodeInfo node, int depth) {
        if (node == null || depth > MAX_DEPTH || !node.isVisibleToUser()) {
            return false;
        }
        if (node.isEditable()) {
            return true;
        }
        for (int i = 0; i < node.getChildCount(); i++) {
            if (hasBox(node.getChild(i), depth + 1)) {
                return true;
            }
        }
        return false;
    }

    /** The text box with the cursor on this display, if there is one. */
    public AccessibilityNodeInfo focusedBox(int displayId) {
        try {
            List<AccessibilityWindowInfo> windows = source.windows(displayId);
            if (windows != null) {
                for (AccessibilityWindowInfo win : windows) {
                    if (win == null || isOwn(win)
                            || win.getType() == AccessibilityWindowInfo.TYPE_INPUT_METHOD) {
                        continue;
                    }
                    AccessibilityNodeInfo box = focusedBox(win.getRoot());
                    if (box != null && !(MESA.contentEquals(String.valueOf(box.getPackageName()))
                            && win.getType() != AccessibilityWindowInfo.TYPE_APPLICATION)) {
                        return box;
                    }
                }
            }
            return displayId == 0 ? focusedBox(source.activeRoot()) : null;
        } catch (RuntimeException ignored) {
            // The window went away while it was being read.
            return null;
        }
    }

    private static AccessibilityNodeInfo focusedBox(AccessibilityNodeInfo root) {
        if (root == null) {
            return null;
        }
        AccessibilityNodeInfo focused = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
        return focused != null && focused.isEditable() ? focused : null;
    }
}
