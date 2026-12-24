package com.thamir.mesa.driver;

import android.graphics.Bitmap;
import android.graphics.Rect;
import android.graphics.RectF;
import android.os.Build;
import android.os.Bundle;
import android.os.Parcelable;
import android.os.SystemClock;
import android.view.accessibility.AccessibilityNodeInfo;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashSet;
import java.util.List;
import java.util.Set;

/**
 * The words on the screen and exactly where they are.
 *
 * <p>{@link ScreenState#dump} lists what can be used and cuts long texts. This one is for
 * reading: whole paragraphs, the place of their letters, and the height of their lines.
 */
final class ScreenText {
    private static final int MAX_BLOCKS = 160;
    private static final int MAX_DEPTH = 80;
    /** A longer text is a book, and only its beginning can be on the screen. */
    private static final int MAX_LENGTH = 6_000;
    /** Letters to read ahead, so that a page is ready when the user scrolls on. */
    private static final int MAX_AHEAD = 2_400;
    private static final String PLACES =
            AccessibilityNodeInfo.EXTRA_DATA_TEXT_CHARACTER_LOCATION_KEY;
    /** What Chrome calls the kind of a node. Only web pages have it. */
    private static final String WEB_ROLE = "AccessibilityNodeInfo.chromeRole";
    /** Parts of a line. Android gets each as a node of its own, a paragraph with a link has three. */
    private static final Set<String> IN_LINE = new HashSet<>(Arrays.asList(
            "staticText", "link", "strong", "emphasis", "mark", "code", "abbr", "time",
            "superscript", "subscript", "lineBreak", "inlineTextBox"));
    private static final String LETTERS = "staticText";

    /** Between two questions about the same letters. */
    private static final long PAUSE_MS = 30;

    private final boolean letters;
    private final int keyboard;
    /** How long it may still wait for letters, all in all. */
    private long patience;
    /** The screen, to look for letters that a web page does not tell about, or null. */
    private final Bitmap picture;
    final JSONArray blocks = new JSONArray();
    final JSONArray ahead = new JSONArray();
    /** The texts of web pages that were not found in the picture: their numbers and places. */
    private final List<Integer> unseen = new ArrayList<>();
    private final List<Rect> unseenPlaces = new ArrayList<>();
    /** Buttons and text boxes. */
    private final List<Rect> controls = new ArrayList<>();
    private int aheadLength;
    final StringBuilder lab = new StringBuilder();

    /**
     * A web page did not say where its letters are. Older ones find that out when they are
     * first asked, and know it a moment later. Newer ones tell nobody but screen readers.
     */
    boolean early;

    /**
     * @param letters also tell the place of every letter, to select some of them
     * @param keyboard the upper edge of the open keyboard, or 0. It covers what is below.
     * @param patience how many milliseconds it may wait for a web page to find its letters
     * @param picture the screen as it is now, for those that it does not find, or null
     */
    ScreenText(boolean letters, int keyboard, long patience, Bitmap picture) {
        this.letters = letters;
        this.keyboard = keyboard;
        this.patience = patience;
        this.picture = picture;
    }

    /** Read everything under {@code node}. Tells whether there was any text. */
    boolean read(AccessibilityNodeInfo node, int depth) throws Exception {
        if (node == null || depth > MAX_DEPTH || blocks.length() >= MAX_BLOCKS) {
            return false;
        }
        String role = role(node);
        if (picture != null && (node.isClickable() || node.isEditable()) && node.isVisibleToUser()) {
            Rect place = new Rect();
            node.getBoundsInScreen(place);
            controls.add(place);
        }
        // What the user is writing is not something to read.
        if (node.isEditable() || node.isPassword() || "image".equals(role)) {
            return false;
        }
        if (!role.isEmpty() && holdsLine(node)) {
            StringBuilder text = new StringBuilder();
            List<RectF> places = new ArrayList<>();
            boolean known = join(node, text, places, 0);
            return add(node, text.toString(), known ? places : seen(node, text.toString()));
        }
        boolean any = false;
        for (int i = 0; i < node.getChildCount(); i++) {
            any |= read(node.getChild(i), depth + 1);
        }
        String text = text(node);
        // The words of a group are those of its parts.
        if (any || text.isEmpty()) {
            return any;
        }
        if (!role.isEmpty() && node.isVisibleToUser() && !tellsLetters(node)) {
            // The name of a picture on a button, for those who cannot see it. It stands nowhere.
            return true;
        }
        RectF[] places = places(node, text.length());
        return add(node, text, places != null ? Arrays.asList(places)
                : role.isEmpty() ? null : seen(node, text));
    }

    /** Where the letters are in the picture, or null if they are not found there. */
    private List<RectF> seen(AccessibilityNodeInfo node, String text) {
        Rect area = new Rect();
        node.getBoundsInScreen(area);
        if (picture == null || !node.isVisibleToUser()
                || !area.intersect(0, 0, picture.getWidth(), picture.getHeight())) {
            return null;
        }
        int[] pixels = new int[area.width() * area.height()];
        picture.getPixels(pixels, 0, area.width(), area.left, area.top, area.width(), area.height());
        int[] found = InkLetters.find(pixels, area.width(), area.height(), text);
        if (found == null) {
            return null;
        }
        List<RectF> places = new ArrayList<>();
        for (int i = 0; i < found.length; i += 4) {
            places.add(found[i + 2] <= found[i] ? null : new RectF(area.left + found[i],
                    area.top + found[i + 1], area.left + found[i + 2], area.top + found[i + 3]));
        }
        return places;
    }

    /**
     * Leave out what lies behind a bar of its page. A web page calls it visible, but it is not
     * in the picture, and buttons reach into it.
     */
    void dropCovered() {
        for (int i = unseen.size() - 1; i >= 0; i--) {
            Rect text = unseenPlaces.get(i);
            for (Rect control : controls) {
                if (Rect.intersects(control, text) && !text.contains(control) && !control.contains(text)) {
                    blocks.remove(unseen.get(i));
                    break;
                }
            }
        }
    }

    private static boolean tellsLetters(AccessibilityNodeInfo node) {
        return node.getAvailableExtraData().contains(PLACES);
    }

    private static String role(AccessibilityNodeInfo node) {
        CharSequence role = node.getExtras().getCharSequence(WEB_ROLE);
        return role == null ? "" : role.toString();
    }

    private static String text(AccessibilityNodeInfo node) {
        CharSequence text = node.getText();
        // Flutter apps have no text, only descriptions, one for each piece of text. A
        // description of something square is that of a picture.
        if (text == null && node.getChildCount() == 0 && !node.isClickable()
                && "android.view.View".contentEquals(String.valueOf(node.getClassName()))) {
            Rect place = new Rect();
            node.getBoundsInScreen(place);
            text = place.width() * 2 > place.height() * 3 ? node.getContentDescription() : null;
        }
        if (text == null) {
            return "";
        }
        String all = text.toString();
        return all.length() <= MAX_LENGTH ? all : all.substring(0, MAX_LENGTH);
    }

    /** Whether the parts of this web node stand beside each other in lines of text. */
    private static boolean holdsLine(AccessibilityNodeInfo node) {
        int count = node.getChildCount();
        boolean letters = false;
        for (int i = 0; i < count; i++) {
            AccessibilityNodeInfo child = node.getChild(i);
            String role = child == null ? "" : role(child);
            if (!IN_LINE.contains(role)) {
                return false;
            }
            letters |= LETTERS.equals(role);
        }
        return letters && count > 1;
    }

    /** Put the parts of a line together. False: the place of a letter is not known. */
    private boolean join(
            AccessibilityNodeInfo node, StringBuilder text, List<RectF> places, int depth) {
        boolean known = true;
        for (int i = 0; i < node.getChildCount() && depth < 6; i++) {
            AccessibilityNodeInfo part = node.getChild(i);
            if (part == null) {
                continue;
            }
            if (part.getChildCount() > 0) {
                known &= join(part, text, places, depth + 1);
                continue;
            }
            String words = "lineBreak".equals(role(part)) ? "\n" : text(part);
            RectF[] found = places(part, words.length());
            for (int at = 0; at < words.length(); at++) {
                places.add(found == null ? null : found[at]);
            }
            known &= found != null || words.trim().isEmpty();
            text.append(words);
        }
        return known;
    }

    /** Where each letter is on the screen, null for one that cannot be seen. */
    private RectF[] places(AccessibilityNodeInfo node, int length) {
        if (length == 0 || !node.isVisibleToUser() || !tellsLetters(node)) {
            return null;
        }
        RectF[] places = askForPlaces(node, length);
        boolean isWeb = !role(node).isEmpty();
        while (places == null && isWeb && patience > 0) {
            patience -= PAUSE_MS;
            SystemClock.sleep(PAUSE_MS);
            places = askForPlaces(node, length);
        }
        early |= places == null && isWeb;
        return places;
    }

    private static RectF[] askForPlaces(AccessibilityNodeInfo node, int length) {
        Bundle args = new Bundle();
        args.putInt(AccessibilityNodeInfo.EXTRA_DATA_TEXT_CHARACTER_LOCATION_ARG_START_INDEX, 0);
        args.putInt(AccessibilityNodeInfo.EXTRA_DATA_TEXT_CHARACTER_LOCATION_ARG_LENGTH, length);
        if (!node.refreshWithExtraData(PLACES, args)) {
            return null;
        }
        Parcelable[] found = node.getExtras().getParcelableArray(PLACES);
        if (found == null || found.length != length) {
            return null;
        }
        RectF[] places = new RectF[length];
        RectF first = null;
        boolean different = length == 1;
        for (int i = 0; i < length; i++) {
            RectF place = found[i] instanceof RectF ? (RectF) found[i] : null;
            if (place == null || place.height() <= 0) {
                continue;
            }
            places[i] = place;
            different |= first != null && !place.equals(first);
            first = first == null ? place : first;
        }
        // The same place for every letter is that of the whole text, and tells nothing.
        return first != null && different ? places : null;
    }

    private boolean add(AccessibilityNodeInfo node, String text, List<RectF> places) throws Exception {
        if (letters && node.isVisibleToUser()) lab.append("[").append(role(node)).append(places == null ? " NO " : " ok ").append(node.getChildCount()).append(" ").append(text, 0, Math.min(18, text.length())).append("]");
        if (!hasLetters(text)) {
            return false;
        }
        if (!node.isVisibleToUser()) {
            // Only what comes after the page that is shown.
            if (blocks.length() > 0 && aheadLength < MAX_AHEAD) {
                aheadLength += text.length();
                ahead.put(text);
            }
            return true;
        }
        Rect view = new Rect();
        node.getBoundsInScreen(view);
        if (view.isEmpty() || (keyboard > 0 && view.bottom > keyboard)) {
            return false;
        }
        Rect words = new Rect(view);
        float line = 0f;
        int lines = 0;
        boolean cut = false;
        boolean begun = false;
        if (places != null) {
            // A web page also tells about letters beyond the edge of the screen.
            for (int i = 0; i < places.size(); i++) {
                RectF place = places.get(i);
                if (place != null && (place.centerY() < view.top || place.centerY() > view.bottom)) {
                    places.set(i, null);
                }
            }
            RectF all = new RectF();
            RectF last = null;
            for (RectF place : places) {
                if (place == null) {
                    continue;
                }
                all.union(place);
                if (last == null || place.top > last.centerY() || place.bottom < last.centerY()) {
                    lines++;
                    line = Math.max(line, place.height());
                }
                last = place;
            }
            if (last == null) {
                // Only the space around it is on the screen.
                return true;
            }
            int start = 0;
            int end = text.length() - 1;
            while (end > 0 && Character.isWhitespace(text.charAt(end))) {
                end--;
            }
            while (start < end && Character.isWhitespace(text.charAt(start))) {
                start++;
            }
            cut = places.get(end) == null;
            begun = places.get(start) == null;
            Rect found = new Rect();
            all.roundOut(found);
            if (found.intersect(view)) {
                words = found;
            }
        }
        if (letters && places == null && "button".equals(role(node))) {
            // Its words may be cut or stand beside a picture. A guess would only be wrong.
            return true;
        }
        // Chrome spreads the letters of a button over all of it.
        boolean button = "button".equals(role(node)) && words.width() + 4 >= view.width();
        if (button) {
            lines = 0;
        }
        JSONObject block = new JSONObject();
        block.put("t", text);
        block.put("b", sides(words));
        block.put("v", sides(view));
        if (lines > 0) {
            block.put("h", Math.round(line));
            block.put("n", lines);
        } else {
            block.put("s", Math.round(textSize(node)));
        }
        if (button) {
            block.put("btn", true);
        }
        if (cut) {
            block.put("cut", true);
        }
        if (begun) {
            block.put("begun", true);
        }
        if (letters && places != null) {
            JSONArray flat = new JSONArray();
            for (RectF place : places) {
                flat.put(place == null ? 0 : Math.round(place.left));
                flat.put(place == null ? 0 : Math.round(place.top));
                flat.put(place == null ? 0 : Math.round(place.right));
                flat.put(place == null ? 0 : Math.round(place.bottom));
            }
            block.put("c", flat);
        }
        if (picture != null && places == null && !role(node).isEmpty()) {
            unseen.add(blocks.length());
            unseenPlaces.add(view);
        }
        blocks.put(block);
        return true;
    }

    private static JSONArray sides(Rect place) {
        return new JSONArray().put(place.left).put(place.top).put(place.right).put(place.bottom);
    }

    private static boolean hasLetters(String text) {
        for (int i = 0; i < text.length(); i++) {
            if (Character.isLetter(text.charAt(i))) {
                return true;
            }
        }
        return false;
    }

    /** The size of the letters in pixels, or 0 when the app does not tell. */
    private static float textSize(AccessibilityNodeInfo node) {
        String key = AccessibilityNodeInfo.EXTRA_DATA_RENDERING_INFO_KEY;
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R || !node.getAvailableExtraData().contains(key)
                || !node.refreshWithExtraData(key, new Bundle())) {
            return 0f;
        }
        AccessibilityNodeInfo.ExtraRenderingInfo info = node.getExtraRenderingInfo();
        return info == null ? 0f : Math.max(0f, info.getTextSizeInPx());
    }
}
