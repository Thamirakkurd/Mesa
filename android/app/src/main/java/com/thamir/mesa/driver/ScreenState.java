package com.thamir.mesa.driver;

import android.graphics.Rect;
import android.os.Bundle;
import android.os.SystemClock;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;

import org.json.JSONArray;
import org.json.JSONObject;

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
    private static final String SYSTEM_UI = "com.android.systemui";
    private static final String MESA = "com.thamir.mesa";

    /**
     * The name of the floating assistant's windows. They lie over the app that Mesa works
     * in, and move while it does. Neither says anything about that app.
     */
    public static final String OWN_GLASS = "Mesa Assistant";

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
    }

    private final Source source;
    private final Object lock = new Object();
    private long version = 1L;
    private final Set<Integer> ownWindows = new HashSet<>();
    private volatile String lastPackage = "";
    private volatile String lastClass = "";

    public ScreenState(Source source) {
        this.source = source;
    }

    /** Count an event when it says something about the app being controlled. */
    public void onEvent(AccessibilityEvent event) {
        if (event == null || (event.getEventType() & CHANGE_EVENTS) == 0) {
            return;
        }
        CharSequence owner = event.getPackageName();
        if (event.getEventType() == AccessibilityEvent.TYPE_WINDOWS_CHANGED) {
            if (isOwn(event.getWindowId())) {
                return;
            }
        } else if (event.getEventType() == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
            CharSequence cls = event.getClassName();
            if (owner != null && MESA.contentEquals(owner) && isOwn(event.getWindowId())) {
                return;
            }
            // Toasts, menus and dialogs also raise this event with a widget class.
            if (owner != null && owner.length() > 0 && cls != null && cls.length() > 0
                    && !cls.toString().startsWith("android.widget.")) {
                lastPackage = owner.toString();
                lastClass = cls.toString();
            }
        } else if (owner != null && (SYSTEM_UI.contentEquals(owner)
                || (MESA.contentEquals(owner) && !MESA.equals(lastPackage)))) {
            // The clock, the network speed and Mesa's own dock change all the time.
            return;
        }
        synchronized (lock) {
            version++;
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

    /** The visible controls and labels of one display, as one line of JSON. */
    public String dump(int displayId) throws Exception {
        long seen = version();
        source.refresh();
        JSONArray nodes = new JSONArray();
        Rect bounds = new Rect();
        Rect screen = new Rect();
        String pkg = "";
        int keyboard = 0;
        // A focused window takes every touch outside it as well, so what it covers
        // cannot be tapped and must not be offered.
        Rect modal = null;
        boolean tip = false;
        Rect small = null;
        List<AccessibilityWindowInfo> windows = source.windows(displayId);
        if (windows != null) {
            for (AccessibilityWindowInfo win : windows) {
                if (win == null || isOwn(win)) {
                    continue;
                }
                win.getBoundsInScreen(bounds);
                screen.union(bounds);
                int type = win.getType();
                if (type == AccessibilityWindowInfo.TYPE_INPUT_METHOD && !bounds.isEmpty()) {
                    keyboard = bounds.top;
                }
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
                // The topmost app comes first. Its name goes with its controls.
                if (owner != null && (front || (pkg.isEmpty() && !floating))) {
                    pkg = owner.toString();
                }
                int first = nodes.length();
                collect(root, bounds, nodes, 0);
                if (front && !floating && first == 0) {
                    tip = onlyTells(root, area, nodes);
                    small = area;
                }
            }
            tip &= small != null && small.height() * 5 < screen.height() * 3;
        }
        if (nodes.length() == 0) {
            AccessibilityNodeInfo root = displayId == 0 ? source.activeRoot() : null;
            if (root != null) {
                if (root.getPackageName() != null) {
                    pkg = root.getPackageName().toString();
                }
                root.getBoundsInScreen(bounds);
                screen.union(bounds);
                collect(root, bounds, nodes, 0);
            }
        }
        boolean empty = displayId != 0 && (windows == null || windows.isEmpty());
        if (pkg.isEmpty() && !empty) {
            pkg = lastPackage;
        }
        boolean known = !pkg.isEmpty() && !lastClass.isEmpty() && pkg.equals(lastPackage);
        JSONObject payload = new JSONObject();
        payload.put("v", seen);
        payload.put("pkg", pkg);
        payload.put("act", empty ? NOTHING_OPEN : known ? pkg + "/" + lastClass : pkg);
        payload.put("w", screen.right);
        payload.put("h", screen.bottom);
        flag(payload, "tip", tip);
        if (keyboard > 0) {
            payload.put("ime", keyboard);
        }
        payload.put("nodes", nodes);
        return payload.toString();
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

    private static void collect(
            AccessibilityNodeInfo node, Rect bounds, JSONArray out, int depth)
            throws Exception {
        if (node == null || depth > MAX_DEPTH || out.length() >= MAX_NODES || !node.isVisibleToUser()) {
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

    /**
     * Put text in the box that has the cursor. A box that was just tapped needs a
     * moment to take focus, so this waits up to {@code timeoutMs} for one.
     *
     * @return false when no text box took the text
     */
    public boolean setText(String text, int displayId, long timeoutMs) {
        long deadline = SystemClock.uptimeMillis() + timeoutMs;
        AccessibilityNodeInfo box = focusedBox(displayId);
        while (box == null && SystemClock.uptimeMillis() < deadline) {
            SystemClock.sleep(25);
            box = focusedBox(displayId);
        }
        if (box == null) {
            return false;
        }
        Bundle args = new Bundle();
        args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text);
        return box.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args);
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
