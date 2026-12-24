package com.thamir.mesa.driver;

import android.app.UiAutomation;
import android.graphics.Rect;
import android.os.SystemClock;
import android.view.accessibility.AccessibilityNodeInfo;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;
import java.util.Set;
import java.util.concurrent.TimeoutException;
import java.util.regex.Pattern;

/**
 * Goes through all pages of an app by itself: it taps everything that can be tapped, notes each
 * page that is new, and goes back.
 */
final class Walk {
    private static final int MOST_PAGES = 40;
    /** So deep it goes, and so many things it tries on one page. */
    private static final int DEEPEST = 5;
    private static final int MOST_TAPS = 16;
    private static final int MOST_WORDS = 60;
    /** Longest wait for an app that has started, while it shows nothing, or next to nothing. */
    private static final long NOTHING_MS = 30_000;
    private static final long LITTLE_MS = 8_000;
    /** Taps on these lead back to where it came from. */
    private static final Pattern BACK = Pattern.compile(
            "(?i)back|navigate up|close|cancel|collapse|dismiss");
    /** What cannot be undone, or costs something, is left alone. */
    private static final Pattern HARM = Pattern.compile(
            "(?i).*\\b(delete|remove|clear|erase|reset|sign out|log ?out|uninstall|buy|pay|purchase|"
                    + "order|subscribe|donate|call)\\b.*");

    private static final class Page {
        final Set<String> parts;
        /** What has to be tapped to get there from the start. */
        final List<String> way;

        Page(Set<String> parts, List<String> way) {
            this.parts = parts;
            this.way = way;
        }
    }

    private static final class Target {
        final String label;
        final AccessibilityNodeInfo node;

        Target(String label, AccessibilityNodeInfo node) {
            this.label = label;
            this.node = node;
        }
    }

    private final LiveScreen screen;
    private final UiAutomation ui;
    private final String app;
    private final long end;
    private final List<Page> pages = new ArrayList<>();
    private volatile boolean stopped;

    Walk(LiveScreen screen, UiAutomation ui, String app, int seconds) {
        this.screen = screen;
        this.ui = ui;
        this.app = app;
        this.end = SystemClock.uptimeMillis() + seconds * 1000L;
    }

    void stop() {
        stopped = true;
    }

    private boolean isOver() {
        return stopped || SystemClock.uptimeMillis() > end || pages.size() >= MOST_PAGES;
    }

    void run() {
        if (isOver() || screen.launch() != null) {
            return;
        }
        Set<String> first = ready();
        if (stopped || screen.root() == null) {
            return;
        }
        // A game has nothing that can be read. Its first page is one to look at all the same.
        explore(add(first, new ArrayList<>(), "Start"));
        if (!stopped) {
            screen.launch();
        }
    }

    /** Go to a page again, the way that the walk has found. */
    void open(int number) {
        if (number < 0 || number >= pages.size()) {
            return;
        }
        Page page = pages.get(number);
        if (screen.launch() == null) {
            ready();
            follow(page.way);
        }
    }

    private void explore(Page page) {
        Set<String> tried = new HashSet<>();
        while (!isOver() && page.way.size() < DEEPEST && tried.size() < MOST_TAPS) {
            Target next = null;
            for (Target one : targets()) {
                boolean isBack = !page.way.isEmpty() && BACK.matcher(one.label).matches();
                if (!isBack && !HARM.matcher(one.label).matches() && tried.add(one.label)) {
                    next = one;
                    break;
                }
            }
            if (next == null) {
                return;
            }
            if (!next.node.performAction(AccessibilityNodeInfo.ACTION_CLICK)) {
                continue;
            }
            settle();
            SystemClock.sleep(250);
            settle();
            Set<String> now = parts();
            if (now.isEmpty()) {
                now = ready();
            }
            boolean isElsewhere = !app.equals(shown());
            if (!isElsewhere && isSame(now, page.parts)) {
                continue;
            }
            if (!isElsewhere && !isKnown(now)) {
                List<String> way = new ArrayList<>(page.way);
                way.add(next.label);
                explore(add(now, way, next.label));
            }
            if (!goBack(page)) {
                return;
            }
        }
    }

    private boolean goBack(Page page) {
        for (int i = 0; i < 2 && !isOver(); i++) {
            if (isAt(page)) {
                return true;
            }
            screen.pressBack();
            settle();
        }
        if (isAt(page)) {
            return true;
        }
        if (isOver() || screen.launch() != null) {
            return false;
        }
        ready();
        follow(page.way);
        return isSame(parts(), page.parts);
    }

    private boolean isAt(Page page) {
        return app.equals(shown()) && isSame(parts(), page.parts);
    }

    private void follow(List<String> way) {
        for (String label : way) {
            for (Target one : targets()) {
                if (one.label.equals(label)) {
                    one.node.performAction(AccessibilityNodeInfo.ACTION_CLICK);
                    settle();
                    break;
                }
            }
        }
    }

    private Page add(Set<String> parts, List<String> way, String name) {
        Page page = new Page(parts, way);
        pages.add(page);
        // Mesa takes the picture before this returns.
        screen.tell("page", name.startsWith("#") ? "Page " + pages.size() : name, pages.size() - 1);
        return page;
    }

    private boolean isKnown(Set<String> now) {
        for (Page page : pages) {
            if (isSame(now, page.parts)) {
                return true;
            }
        }
        return false;
    }

    /** Two looks at one page differ a little: a clock goes on, a list has grown. */
    private static boolean isSame(Set<String> one, Set<String> other) {
        if (one.isEmpty() || other.isEmpty()) {
            return one.isEmpty() && other.isEmpty();
        }
        int both = 0;
        for (String part : one) {
            if (other.contains(part)) {
                both++;
            }
        }
        return both * 10 >= (one.size() + other.size() - both) * 6;
    }

    /** What is there once the app has something to show. On a slow phone that takes its time. */
    private Set<String> ready() {
        long from = SystemClock.uptimeMillis();
        for (int found = parts().size(); found < 3 && !stopped; found = parts().size()) {
            if (SystemClock.uptimeMillis() - from > (found == 0 ? NOTHING_MS : LITTLE_MS)) {
                break;
            }
            SystemClock.sleep(400);
        }
        settle();
        return parts();
    }

    private void settle() {
        try {
            ui.waitForIdle(300, 2_500);
        } catch (TimeoutException ignored) {
            // Something moves all the time, such as a video.
        }
    }

    private String shown() {
        AccessibilityNodeInfo root = screen.root();
        return root == null ? "" : String.valueOf(root.getPackageName());
    }

    private Set<String> parts() {
        Set<String> all = new HashSet<>();
        collectParts(screen.root(), all, 0);
        return all;
    }

    private static void collectParts(AccessibilityNodeInfo node, Set<String> all, int depth) {
        if (isHidden(node, depth)) {
            return;
        }
        String text = label(node);
        if (!text.isEmpty() || node.getViewIdResourceName() != null) {
            all.add(node.getViewIdResourceName() + "|" + text);
        }
        for (int i = 0; i < node.getChildCount(); i++) {
            collectParts(node.getChild(i), all, depth + 1);
        }
    }

    private List<Target> targets() {
        List<Target> all = new ArrayList<>();
        collectTargets(screen.root(), all, 0);
        return all;
    }

    private static void collectTargets(AccessibilityNodeInfo node, List<Target> all, int depth) {
        if (isHidden(node, depth)) {
            return;
        }
        if (node.isClickable() && node.isEnabled() && !node.isEditable()) {
            String name = name(node, 0);
            if (name.isEmpty()) {
                // A picture without words: its place tells which one it is.
                Rect place = new Rect();
                node.getBoundsInScreen(place);
                name = "#" + node.getViewIdResourceName() + place.centerX() / 40 + "," + place.centerY() / 40;
            }
            all.add(new Target(name, node));
        }
        for (int i = 0; i < node.getChildCount(); i++) {
            collectTargets(node.getChild(i), all, depth + 1);
        }
    }

    private static boolean isHidden(AccessibilityNodeInfo node, int depth) {
        return node == null || !node.isVisibleToUser() || depth > 60;
    }

    private static String label(AccessibilityNodeInfo node) {
        CharSequence text = node.getText() != null ? node.getText() : node.getContentDescription();
        return text == null ? "" : text.toString().split("\n")[0].trim();
    }

    /** The first words in something that can be tapped. */
    private static String name(AccessibilityNodeInfo node, int depth) {
        String own = label(node);
        for (int i = 0; own.isEmpty() && depth < 6 && i < node.getChildCount(); i++) {
            AccessibilityNodeInfo child = node.getChild(i);
            own = child == null ? "" : name(child, depth + 1);
        }
        return own;
    }

    /** All words on a page, one line each. */
    static String words(AccessibilityNodeInfo root) {
        List<String> all = new ArrayList<>();
        collectWords(root, all, 0);
        return String.join("\n", all);
    }

    private static void collectWords(AccessibilityNodeInfo node, List<String> all, int depth) {
        if (isHidden(node, depth) || all.size() >= MOST_WORDS) {
            return;
        }
        String text = label(node);
        if (!text.isEmpty() && !all.contains(text)) {
            all.add(text);
        }
        for (int i = 0; i < node.getChildCount(); i++) {
            collectWords(node.getChild(i), all, depth + 1);
        }
    }
}
