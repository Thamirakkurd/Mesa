package com.thamir.mesa.driver;

import android.app.UiAutomation;
import android.graphics.Bitmap;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.hardware.display.VirtualDisplay;
import android.media.Image;
import android.media.ImageReader;
import android.os.SystemClock;
import android.view.KeyEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;
import java.io.FileOutputStream;
import java.nio.ByteBuffer;
import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/** Goes through all pages of an app by itself, on a screen of its own, and takes a picture of each. */
final class Walk {
    private static final int WIDE = 1080, HIGH = 2100;
    private record Page(Set<String> parts, List<String> way, String name) { }
    private record Target(String label, AccessibilityNodeInfo node) { }

    private final UiAutomation ui; private final String component, app, out; private final long end;
    private final ImageReader reader = ImageReader.newInstance(WIDE, HIGH, PixelFormat.RGBA_8888, 3);
    private final VirtualDisplay screen; private final int id; private final LiveScreens hands = new LiveScreens();
    private final List<Page> pages = new ArrayList<>(); private Bitmap last; private int taps, starts;

    Walk(UiAutomation ui, String component, String out, int seconds) throws Exception {
        this.ui = ui; this.component = component; this.app = component.split("/")[0]; this.out = out;
        this.end = SystemClock.uptimeMillis() + seconds * 1000L;
        screen = Lab.createDisplay(WIDE, HIGH, 420, reader.getSurface()); id = screen.getDisplay().getDisplayId();
    }

    void run() throws Exception {
        long began = SystemClock.uptimeMillis();
        start(); Set<String> first = ready();
        Page page = add(first, new ArrayList<>(), "Start");
        explore(page);
        System.out.println("WALK " + pages.size() + " pages, " + taps + " taps, " + starts + " starts, " + (SystemClock.uptimeMillis() - began) / 1000 + " s");
        for (int i = 0; i < pages.size(); i++) System.out.println("PAGE " + i + " " + pages.get(i).way);
    }

    /** What is there once the app has something to show. */
    private Set<String> ready() {
        Set<String> now = parts();
        for (int i = 0; i < 30 && now.size() < 3; i++) { SystemClock.sleep(400); now = parts(); }
        settle(); return parts();
    }

    private static boolean leadsBack(String label) { return label.matches("(?i)back|navigate up|close|cancel|collapse|dismiss"); }

    private boolean over() { return SystemClock.uptimeMillis() > end || pages.size() >= 40; }

    private void explore(Page page) throws Exception {
        Set<String> tried = new HashSet<>();
        while (!over() && page.way.size() < 5 && tried.size() < 16) {
            Target next = null;
            for (Target one : targets()) if (!(leadsBack(one.label) && !page.way.isEmpty()) && tried.add(one.label)) { next = one; break; }
            if (next == null) return;
            taps++; System.out.println("tap " + next.label + " of " + targets().size() + " on " + page.way);
            if (!next.node.performAction(AccessibilityNodeInfo.ACTION_CLICK)) continue;
            settle(); SystemClock.sleep(250); settle();
            Set<String> now = parts(); if (now.isEmpty()) now = ready();
            boolean away = !app.equals(shown());
            if (!away && same(now, page.parts)) continue;
            Page known = away ? null : find(now);
            if (!away && known == null) {
                List<String> way = new ArrayList<>(page.way); way.add(next.label);
                explore(add(now, way, next.label));
            }
            if (!goBack(page)) { System.out.println("no way back to " + page.way + ", shown " + shown() + " " + parts().size()); return; }
        }
    }

    private boolean goBack(Page page) throws Exception {
        for (int i = 0; i < 2 && !over(); i++) {
            if (app.equals(shown()) && same(parts(), page.parts)) return true;
            key(KeyEvent.KEYCODE_BACK); settle();
        }
        if (app.equals(shown()) && same(parts(), page.parts)) return true;
        if (over()) return false;
        start(); ready();
        for (String label : page.way) {
            Target it = null; for (Target one : targets()) if (one.label.equals(label)) { it = one; break; }
            if (it == null) return same(parts(), page.parts);
            it.node.performAction(AccessibilityNodeInfo.ACTION_CLICK); settle();
        }
        return same(parts(), page.parts);
    }

    private Page add(Set<String> parts, List<String> way, String name) throws Exception {
        Page page = new Page(parts, way, name); pages.add(page); save(pages.size() - 1); return page;
    }

    private Page find(Set<String> now) { for (Page page : pages) if (same(now, page.parts)) return page; return null; }

    private static boolean same(Set<String> one, Set<String> other) {
        if (one.isEmpty() || other.isEmpty()) return one.isEmpty() && other.isEmpty();
        int both = 0; for (String part : one) if (other.contains(part)) both++;
        return both * 10 >= (one.size() + other.size() - both) * 6;
    }

    private void start() throws Exception {
        starts++;
        Process made = new ProcessBuilder("am", "start", "-S", "-W", "--display", String.valueOf(id), "-n", component).redirectErrorStream(true).start();
        String said = new String(made.getInputStream().readAllBytes()); made.waitFor();
        if (starts > 1) {
            SystemClock.sleep(1500);
            android.util.SparseArray<List<AccessibilityWindowInfo>> all = ui.getWindowsOnAllDisplays(); StringBuilder text = new StringBuilder();
            for (int i = 0; i < all.size(); i++) { text.append(all.keyAt(i)).append(":"); for (AccessibilityWindowInfo w : all.valueAt(i)) text.append(w.getType()).append(w.getRoot() == null ? "-" : "+").append(w.getTitle()).append(","); }
            System.out.println("start again: " + said.replace("\n", " ") + " | windows " + text);
            Process look = new ProcessBuilder("sh", "-c", "dumpsys display | grep -E 'mesa-live' | grep -oE 'state [A-Z]+|committedState [A-Z]+' | tail -3; dumpsys activity activities | grep -E 'Display #|ResumedActivity' | head").redirectErrorStream(true).start();
            System.out.println("  " + new String(look.getInputStream().readAllBytes()).replace("\n", " ; "));
        }
    }

    private void settle() { try { ui.waitForIdle(300, 2500); } catch (Exception ignored) { } }

    private AccessibilityNodeInfo root() {
        ui.clearCache();
        List<AccessibilityWindowInfo> windows = ui.getWindowsOnAllDisplays().get(id);
        if (windows == null) return null;
        for (AccessibilityWindowInfo window : windows) if (window.getType() == AccessibilityWindowInfo.TYPE_APPLICATION && window.getRoot() != null) return window.getRoot();
        return null;
    }

    private String shown() { AccessibilityNodeInfo root = root(); return root == null ? "" : String.valueOf(root.getPackageName()); }

    private Set<String> parts() { Set<String> all = new HashSet<>(); AccessibilityNodeInfo root = root(); if (root != null) collect(root, all, 0); return all; }

    private static void collect(AccessibilityNodeInfo node, Set<String> all, int deep) {
        if (!node.isVisibleToUser() || deep > 60) return;
        String text = label(node);
        if (!text.isEmpty() || node.getViewIdResourceName() != null) all.add(node.getViewIdResourceName() + "|" + text);
        for (int i = 0; i < node.getChildCount(); i++) { AccessibilityNodeInfo child = node.getChild(i); if (child != null) collect(child, all, deep + 1); }
    }

    private static String label(AccessibilityNodeInfo node) {
        CharSequence text = node.getText() != null ? node.getText() : node.getContentDescription();
        return text == null ? "" : text.toString().split("\n")[0].trim();
    }

    private List<Target> targets() { List<Target> all = new ArrayList<>(); AccessibilityNodeInfo root = root(); if (root != null) targets(root, all, 0); return all; }

    private static void targets(AccessibilityNodeInfo node, List<Target> all, int deep) {
        if (!node.isVisibleToUser() || deep > 60) return;
        if (node.isClickable() && node.isEnabled() && !node.isEditable()) {
            String name = words(node, 0); Rect place = new Rect(); node.getBoundsInScreen(place);
            all.add(new Target(name.isEmpty() ? "#" + node.getViewIdResourceName() + place.centerX() / 40 + "," + place.centerY() / 40 : name, node));
        }
        for (int i = 0; i < node.getChildCount(); i++) { AccessibilityNodeInfo child = node.getChild(i); if (child != null) targets(child, all, deep + 1); }
    }

    private static String words(AccessibilityNodeInfo node, int deep) {
        String own = label(node); if (!own.isEmpty() || deep > 5) return own;
        for (int i = 0; i < node.getChildCount(); i++) { AccessibilityNodeInfo child = node.getChild(i); if (child != null) { String text = words(child, deep + 1); if (!text.isEmpty()) return text; } }
        return "";
    }

    private void key(int code) throws Exception {
        long now = SystemClock.uptimeMillis();
        hands.touch(new KeyEvent(now, now, KeyEvent.ACTION_DOWN, code, 0), id); hands.touch(new KeyEvent(now, now, KeyEvent.ACTION_UP, code, 0), id);
    }

    private void save(int number) throws Exception {
        Image image = reader.acquireLatestImage();
        if (image != null) {
            Image.Plane plane = image.getPlanes()[0]; ByteBuffer buffer = plane.getBuffer(); int wide = plane.getRowStride() / plane.getPixelStride();
            Bitmap raw = Bitmap.createBitmap(wide, HIGH, Bitmap.Config.ARGB_8888); raw.copyPixelsFromBuffer(buffer); image.close();
            last = Bitmap.createScaledBitmap(Bitmap.createBitmap(raw, 0, 0, WIDE, HIGH), WIDE / 2, HIGH / 2, true);
        }
        if (last == null) return;
        try (FileOutputStream file = new FileOutputStream(out + "/p" + number + ".jpg")) { last.compress(Bitmap.CompressFormat.JPEG, 82, file); }
    }
}
