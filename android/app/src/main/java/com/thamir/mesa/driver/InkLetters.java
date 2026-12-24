package com.thamir.mesa.driver;

import java.text.Bidi;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

/**
 * Finds the letters of a text in a picture of it.
 *
 * <p>Newer web pages tell only screen readers where their letters are, and everybody else gets
 * the place of a whole paragraph. But what is written there is known. So it is enough to see
 * where the lines and the gaps between the words are, and to share the words out over them.
 *
 * <p>Nothing of Android is used here, so that it can be tried out on any computer.
 */
final class InkLetters {
    /** How wide letters are, in thousandths of the size of the font. */
    private static final int[] WIDTHS = {180, 240, 300, 360, 420, 480, 600, 660, 720, 780, 900};
    private static final String[] OF_WIDTH = {
        "',", "!.:;[]ijl|", "\"-I`t", "()fr{}", "*/\\^", "<?_kvxyz", "#&BKRSTXYZo", "ACDGOPQUV~",
        "%HN", "w", "@MWm"};
    private static final int USUAL = 550;
    /**
     * The same for letters of the Arabic script: with another one joined to them, and at the
     * end of a word or before a gap. The first line never joins the next letter.
     */
    private static final String[] ARABIC = {
        "اأإآ", "ردزذژڕ", "وۆۇؤەةى", "بپتثنیێيئ", "لڵ", "سش", "صضطظ", "فقڤ", "کگك", "مه\u06BE", "جچحخعغ",
        "ء،؛"};
    private static final int[] JOINED = {280, 420, 490, 300, 290, 660, 780, 480, 520, 540, 620, 380};
    private static final int[] ALONE = {280, 420, 490, 800, 640, 1100, 1100, 850, 840, 580, 640, 380};
    private static final int SPACE = 250;

    /** How tall ink is, as a part of the size of the font: an "x", a "b", and the foot of a "p". */
    private static final double SMALL_INK = 0.54;
    private static final double TALL_INK = 0.74;
    private static final double FOOT_INK = 0.21;
    private static final String FEET = "gjpqyQ()[]{}|";
    /** A line may be this much wider or narrower than expected: the font is not known. */
    private static final double SLACK = 0.4;
    private static final double SLACK_PART = 0.03;
    /** A line that is so far off, in slacks, is another one. */
    private static final double FAR = 3.2;
    /** Most that a line may cost on average before the whole is not believed. */
    private static final double MOST_COST = 1.6;
    /**
     * How badly each word may fit on average when only a part of the text is seen, and how
     * much worse all other parts must be. Of a whole text not that much is asked.
     */
    private static final double FITS = 0.6;
    private static final double CLEAR = 0.12;
    private static final double NEVER = 1e9;
    private static final int MOST_WORDS = 1_200;

    /** A line of the picture. */
    private static final class Line {
        int top;
        int bottom;
        /** Where ink begins and ends, one pair for each piece. */
        int[] pieces;
        /** How many words there seem to be, and how wide the gaps between them are at least. */
        int words;
        double border;
        /** All of these gaps together. */
        int space;

        int left() {
            return pieces[0];
        }

        int right() {
            return pieces[pieces.length - 1];
        }
    }

    private final int width;
    private final int height;
    private final boolean[] ink;
    private final String text;
    /** Where each word begins and ends in the text, and whether it must begin a line. */
    private final List<int[]> words = new ArrayList<>();
    private boolean[] begins;
    /** The width of all words before this one. */
    private double[] before;

    private InkLetters(int[] pixels, int width, int height, String text) {
        this.width = width;
        this.height = height;
        this.text = text;
        this.ink = inkOf(pixels, width * height);
    }

    /**
     * The left, top, right and bottom side of each letter, one after the other. A letter
     * without a place, such as a space at the end of a line, has four zeros.
     *
     * @param pixels the picture of the text and nothing else, row by row
     * @return null if the text does not seem to stand there like this
     */
    static int[] find(int[] pixels, int width, int height, String text) {
        if (width < 4 || height < 4 || pixels.length < width * height) {
            return null;
        }
        InkLetters letters = new InkLetters(pixels, width, height, text);
        return letters.ink == null ? null : letters.places();
    }

    private int[] places() {
        List<Line> lines = lines();
        splitWords();
        if (lines.isEmpty() || words.isEmpty() || words.size() > MOST_WORDS) {
            return null;
        }
        double size = tall(lines) / inkOfText();
        countWords(lines, borderOfAll(lines));
        int[] first = share(lines, size, false);
        if (first == null) {
            // Only a part of the text may be on the screen.
            countWords(lines, borderOfSome(lines, size));
            first = share(lines, size, true);
        }
        return first == null ? null : put(lines, first, size);
    }

    // ---- what is ink ----

    /** Everything that stands out from the colour that most of the picture has. */
    private static boolean[] inkOf(int[] pixels, int count) {
        int[] often = new int[4096];
        int most = 0;
        for (int i = 0; i < count; i++) {
            int colour = coarse(pixels[i]);
            if (++often[colour] > often[most]) {
                most = colour;
            }
        }
        long red = 0;
        long green = 0;
        long blue = 0;
        for (int i = 0; i < count; i++) {
            if (coarse(pixels[i]) == most) {
                red += pixels[i] >> 16 & 255;
                green += pixels[i] >> 8 & 255;
                blue += pixels[i] & 255;
            }
        }
        int paper = often[most];
        int r = (int) (red / paper);
        int g = (int) (green / paper);
        int b = (int) (blue / paper);
        int[] strong = new int[256];
        int[] off = new int[count];
        for (int i = 0; i < count; i++) {
            int pixel = pixels[i];
            off[i] = Math.max(Math.abs((pixel >> 16 & 255) - r),
                    Math.max(Math.abs((pixel >> 8 & 255) - g), Math.abs((pixel & 255) - b)));
            strong[off[i]]++;
        }
        // The darkest points are surely ink. What is half as dark is still part of a letter.
        int darkest = 255;
        for (int seen = strong[255]; darkest > 0 && seen <= count / 1000; ) {
            seen += strong[--darkest];
        }
        if (darkest < 40) {
            return null;
        }
        boolean[] ink = new boolean[count];
        int least = Math.max(24, darkest * 2 / 5);
        for (int i = 0; i < count; i++) {
            ink[i] = off[i] >= least;
        }
        return ink;
    }

    private static int coarse(int pixel) {
        return pixel >> 12 & 0xF00 | pixel >> 8 & 0xF0 | pixel >> 4 & 0xF;
    }

    // ---- lines and words of the picture ----

    private List<Line> lines() {
        List<Line> found = bands();
        if (found.isEmpty()) {
            return found;
        }
        wipeRules(found);
        found = joined(bands());
        double most = tall(found) * 0.7;
        List<Line> lines = new ArrayList<>();
        for (Line line : found) {
            if ((line.top == 0 || line.bottom == height) && line.bottom - line.top < most) {
                // Only a part of it is seen.
                continue;
            }
            line.pieces = pieces(line);
            if (line.pieces.length > 0) {
                lines.add(line);
            }
        }
        return lines;
    }

    /** Rows with ink that touch each other. */
    private List<Line> bands() {
        List<Line> found = new ArrayList<>();
        Line now = null;
        for (int y = 0; y < height; y++) {
            boolean any = false;
            for (int i = y * width; i < (y + 1) * width && !any; i++) {
                any = ink[i];
            }
            if (any && now == null) {
                now = new Line();
                now.top = y;
                found.add(now);
            }
            if (any) {
                now.bottom = y + 1;
            } else {
                now = null;
            }
        }
        return found;
    }

    /** How tall lines are. Rows of dots and rules are not counted. */
    private static double tall(List<Line> lines) {
        if (lines.isEmpty()) {
            return 0;
        }
        int[] heights = new int[lines.size()];
        for (int i = 0; i < heights.length; i++) {
            heights[i] = lines.get(i).bottom - lines.get(i).top;
        }
        Arrays.sort(heights);
        return heights[heights.length * 3 / 4];
    }

    /**
     * Remove the line under a link: it would join all of its words. Mostly it makes room for
     * the feet of the letters, so it is in pieces: thin and long ones that touch nothing.
     */
    private void wipeRules(List<Line> bands) {
        double tall = tall(bands);
        int longest = (int) Math.max(24, tall * 1.7);
        for (int y = 0; y < height; y++) {
            for (int x = 0; x < width; x++) {
                int start = x;
                while (x < width && ink[y * width + x]) {
                    x++;
                }
                if (x - start > longest) {
                    Arrays.fill(ink, y * width + start, y * width + x, false);
                }
            }
        }
        int thin = (int) Math.max(3, tall * 0.13);
        int[] queue = new int[ink.length];
        boolean[] seen = new boolean[ink.length];
        for (Line band : bands) {
            // Lower than a dash.
            int low = band.top + (band.bottom - band.top) * 13 / 20;
            for (int i = low * width; i < band.bottom * width; i++) {
                if (ink[i] && !seen[i]) {
                    wipeIfRule(i, thin, tall * 0.4, queue, seen);
                }
            }
        }
    }

    /** Follow the ink from here. If all of it is thin and long, it is no letter. */
    private void wipeIfRule(int from, int thin, double wide, int[] queue, boolean[] seen) {
        int count = 0;
        int left = width;
        int right = 0;
        int top = height;
        int bottom = 0;
        queue[count++] = from;
        seen[from] = true;
        for (int at = 0; at < count; at++) {
            int x = queue[at] % width;
            int y = queue[at] / width;
            left = Math.min(left, x);
            right = Math.max(right, x);
            top = Math.min(top, y);
            bottom = Math.max(bottom, y);
            for (int side = 0; side < 4; side++) {
                int nextX = x + (side == 0 ? 1 : side == 1 ? -1 : 0);
                int nextY = y + (side == 2 ? 1 : side == 3 ? -1 : 0);
                int next = nextY * width + nextX;
                if (nextX >= 0 && nextX < width && nextY >= 0 && nextY < height && ink[next] && !seen[next]) {
                    seen[next] = true;
                    queue[count++] = next;
                }
            }
        }
        if (bottom - top < thin && right - left > wide) {
            for (int i = 0; i < count; i++) {
                ink[queue[i]] = false;
            }
        }
    }

    /** Dots and accents may stand apart from their letters, but they are no lines. */
    private static List<Line> joined(List<Line> bands) {
        if (bands.isEmpty()) {
            return bands;
        }
        double tall = tall(bands);
        List<Line> lines = new ArrayList<>(bands);
        for (int i = 0; i < lines.size(); ) {
            Line small = lines.get(i);
            if (small.bottom - small.top >= tall * 0.45 || lines.size() == 1) {
                i++;
                continue;
            }
            int above = i > 0 ? small.top - lines.get(i - 1).bottom : Integer.MAX_VALUE;
            int below = i + 1 < lines.size() ? lines.get(i + 1).top - small.bottom : Integer.MAX_VALUE;
            Line near = lines.get(above <= below ? i - 1 : i + 1);
            if (Math.min(above, below) > tall * 0.4) {
                i++;
                continue;
            }
            near.top = Math.min(near.top, small.top);
            near.bottom = Math.max(near.bottom, small.bottom);
            lines.remove(i);
            i = Math.max(0, i - 1);
        }
        return lines;
    }

    private int[] pieces(Line line) {
        boolean[] any = new boolean[width + 1];
        for (int y = line.top; y < line.bottom; y++) {
            for (int x = 0; x < width; x++) {
                any[x] |= ink[y * width + x];
            }
        }
        int[] found = new int[width + 2];
        int count = 0;
        for (int x = 0; x <= width; x++) {
            if (any[x] != (count % 2 == 1)) {
                found[count++] = x;
            }
        }
        return Arrays.copyOf(found, count);
    }

    /** All gaps, the narrowest first. */
    private static List<Integer> gaps(List<Line> lines) {
        List<Integer> gaps = new ArrayList<>();
        for (Line line : lines) {
            for (int i = 1; i + 1 < line.pieces.length; i += 2) {
                gaps.add(line.pieces[i + 1] - line.pieces[i]);
            }
        }
        gaps.sort(null);
        return gaps;
    }

    /** The narrowest gap between words, when all words of the text are there. */
    private double borderOfAll(List<Line> lines) {
        List<Integer> gaps = gaps(lines);
        int others = gaps.size() - (words.size() - lines.size());
        if (others <= 0 || gaps.isEmpty()) {
            return 0.5;
        }
        int widest = gaps.get(Math.min(others, gaps.size()) - 1);
        return others >= gaps.size() ? widest + 1 : (widest + gaps.get(others)) / 2.0;
    }

    /** The same when only some of them are: these gaps are clearly wider than the others. */
    private static double borderOfSome(List<Line> lines, double size) {
        List<Integer> gaps = gaps(lines);
        double border = size * 0.17;
        double best = 1.0;
        for (int i = 0; i + 1 < gaps.size(); i++) {
            double small = Math.max(gaps.get(i), size * 0.04);
            double next = gaps.get(i + 1);
            double middle = (small + next) / 2;
            if (middle > size * 0.1 && middle < size * 0.42 && next / small > best) {
                best = next / small;
                border = middle;
            }
        }
        return border;
    }

    private static void countWords(List<Line> lines, double border) {
        for (Line line : lines) {
            line.border = border;
            line.words = 1;
            line.space = 0;
            for (int i = 1; i + 1 < line.pieces.length; i += 2) {
                int gap = line.pieces[i + 1] - line.pieces[i];
                line.words += gap > border ? 1 : 0;
                line.space += gap > border ? gap : 0;
            }
        }
    }

    // ---- words of the text ----

    private void splitWords() {
        List<Boolean> first = new ArrayList<>();
        boolean broken = false;
        for (int i = 0; i < text.length(); ) {
            if (Character.isWhitespace(text.charAt(i))) {
                broken |= text.charAt(i) == '\n';
                i++;
                continue;
            }
            int end = i;
            while (end < text.length() && !Character.isWhitespace(text.charAt(end))) {
                end++;
            }
            words.add(new int[] {i, end});
            first.add(broken);
            broken = false;
            i = end;
        }
        begins = new boolean[words.size()];
        before = new double[words.size() + 1];
        for (int i = 0; i < begins.length; i++) {
            begins[i] = first.get(i);
            before[i + 1] = before[i] + widthOfWord(words.get(i));
        }
    }

    /** How tall the tallest ink of this text must be, for size 1. */
    private double inkOfText() {
        boolean tall = false;
        boolean foot = false;
        for (int i = 0; i < text.length(); i++) {
            char letter = text.charAt(i);
            tall |= letter > 127 || Character.isUpperCase(letter) || Character.isDigit(letter)
                    || "bdfhijklt()[]{}|/\"'".indexOf(letter) >= 0;
            foot |= letter > 127 && Character.isLetter(letter) || FEET.indexOf(letter) >= 0;
        }
        return (tall ? TALL_INK : SMALL_INK) + (foot ? FOOT_INK : 0);
    }

    private double widthOfWord(int[] word) {
        double sum = 0;
        for (int i = word[0]; i < word[1]; i++) {
            sum += widthOf(i, word[1]);
        }
        return sum;
    }

    /** The width of the letter {@code at} in a word that ends before {@code to}. */
    private double widthOf(int at, int to) {
        char letter = text.charAt(at);
        if (letter >= 0x600 && letter < 0x780) {
            for (int i = 0; i < ARABIC.length; i++) {
                if (ARABIC[i].indexOf(letter) >= 0) {
                    boolean joined = at + 1 < to && Character.isLetter(text.charAt(at + 1));
                    return (joined ? JOINED : ALONE)[i] / 1000.0;
                }
            }
        }
        if (letter > ' ' && letter < 127) {
            for (int i = 0; i < WIDTHS.length; i++) {
                if (OF_WIDTH[i].indexOf(letter) >= 0) {
                    return WIDTHS[i] / 1000.0;
                }
            }
            return USUAL / 1000.0;
        }
        switch (Character.getType(letter)) {
            case Character.NON_SPACING_MARK:
            case Character.ENCLOSING_MARK:
            case Character.FORMAT:
                return 0;
            case Character.SURROGATE:
                // Two of them are an emoji.
                return 0.6;
            case Character.SPACE_SEPARATOR:
                return SPACE / 1000.0;
            case Character.UPPERCASE_LETTER:
                return 0.64;
            default:
        }
        if (letter == '’' || letter == '‘') {
            return 0.2;
        }
        if (letter == '—' || letter == '…' || letter >= 0x3040 && letter < 0xFB00) {
            return letter == '—' ? 0.8 : letter == '…' ? 0.7 : 1.0;
        }
        return USUAL / 1000.0;
    }

    /** What the words from {@code i} to before {@code j} take on one line, for size 1. */
    private double widthOfLine(int i, int j) {
        return before[j] - before[i] + (j - i - 1) * SPACE / 1000.0;
    }

    // ---- sharing the words out over the lines ----

    /**
     * The first word of each line, and the one after the last.
     *
     * @param part the text may have begun above the picture, and may go on below
     */
    private int[] share(List<Line> lines, double guess, boolean part) {
        // The best way to begin with each word, and what it costs.
        int[][] ways = new int[part ? words.size() : 1][];
        double[] costs = new double[ways.length];
        Arrays.fill(costs, MOST_COST * lines.size());
        // Fonts of the Arabic script differ much more.
        double free = isArabic() ? 1.5 : 1.0;
        for (double step = -0.42; step < 0.43; step += 0.03) {
            double off = step / 0.25;
            share(lines, guess * Math.exp(step * free), off * off, ways, costs);
        }
        // Many parts have lines of the right length. The right one also has the right words.
        int[] best = null;
        double least = part ? FITS : FITS * 2;
        double next = NEVER;
        for (int[] way : ways) {
            double sum = way == null ? NEVER : misfit(lines, way);
            if (sum < least) {
                next = best == null ? NEVER : least;
                least = sum;
                best = way;
            } else {
                next = Math.min(next, sum);
            }
        }
        return next < least * 1.6 + CLEAR ? null : best;
    }

    /** How far the words are from their usual lengths, on average. */
    private double misfit(List<Line> lines, int[] first) {
        double sum = Math.min(misfit(lines, first, false), misfit(lines, first, true));
        return sum / (first[lines.size()] - first[0]);
    }

    private double misfit(List<Line> lines, int[] first, boolean backwards) {
        double sum = 0;
        for (int k = 0; k < lines.size(); k++) {
            sum += new Order(first[k], first[k + 1], backwards).cut(lines.get(k));
        }
        return sum;
    }

    private boolean isBackwards() {
        return new Bidi(text, Bidi.DIRECTION_DEFAULT_LEFT_TO_RIGHT).getBaseLevel() == 1;
    }

    private boolean isArabic() {
        int arabic = 0;
        int all = 0;
        for (int i = 0; i < text.length(); i++) {
            char letter = text.charAt(i);
            all += Character.isLetter(letter) ? 1 : 0;
            arabic += letter >= 0x600 && letter < 0x780 ? 1 : 0;
        }
        return arabic * 2 > all;
    }

    /** Do it for this size of the font, and note in {@code ways} what is better than before. */
    private void share(List<Line> lines, double size, double extra, int[][] ways, double[] costs) {
        boolean part = ways.length > 1;
        int count = words.size();
        double most = 0;
        for (double cost : costs) {
            most = Math.max(most, cost);
        }
        double[] now = new double[count + 1];
        Arrays.fill(now, NEVER);
        for (int i = 0; i < ways.length; i++) {
            now[i] = extra;
        }
        int[][] from = new int[lines.size()][count + 1];
        for (int k = 0; k < lines.size(); k++) {
            Line line = lines.get(k);
            double wide = line.right() - line.left();
            double slack = size * SLACK + wide * SLACK_PART;
            double[] next = new double[count + 1];
            Arrays.fill(next, NEVER);
            for (int i = 0; i < count; i++) {
                if (now[i] >= most) {
                    continue;
                }
                for (int j = i + 1; j <= count && (j == i + 1 || !begins[j - 1]); j++) {
                    int miss = j - i - line.words;
                    // The gaps are known. In a stretched line they are wider than usual.
                    double off = miss == 0
                            ? ((before[j] - before[i]) * size - (wide - line.space)) / slack
                            : (widthOfLine(i, j) * size - wide) / slack;
                    if (off > FAR && miss >= 0) {
                        break;
                    }
                    boolean isEnd = j == count || begins[j];
                    if (Math.abs(off) > FAR || (k + 1 < lines.size() && j == count)
                            || (part && miss != 0)) {
                        continue;
                    }
                    double sum = now[i] + off * off + miss * miss * (isEnd ? 1.0 : 1.2);
                    if (sum < next[j]) {
                        next[j] = sum;
                        from[k][j] = i;
                    }
                }
            }
            now = next;
        }
        for (int j = part ? 1 : count; j <= count; j++) {
            if (now[j] >= most) {
                continue;
            }
            int[] first = new int[lines.size() + 1];
            first[lines.size()] = j;
            for (int k = lines.size() - 1; k >= 0; k--) {
                first[k] = from[k][first[k + 1]];
            }
            if (now[j] < costs[first[0]]) {
                costs[first[0]] = now[j];
                ways[first[0]] = first;
            }
        }
    }

    // ---- the letters ----

    private int[] put(List<Line> lines, int[] first, double size) {
        // Where both scripts meet, the order of the words depends on the page. It mostly
        // follows the first letter.
        boolean backwards = isBackwards();
        backwards ^= misfit(lines, first, !backwards) < misfit(lines, first, backwards) - 1;
        int[] places = new int[text.length() * 4];
        double[] tops = evenTops(lines);
        for (int k = 0; k < lines.size(); k++) {
            int top = (int) Math.max(0, Math.round(tops[k] - size * 0.12));
            int bottom = (int) Math.min(height, Math.round(tops[k] + size * 1.08));
            Order order = new Order(first[k], first[k + 1], backwards);
            order.cut(lines.get(k));
            order.put(top, bottom, places);
        }
        return places;
    }

    /** Lines stand evenly. One without tall letters only seems to begin lower. */
    private static double[] evenTops(List<Line> lines) {
        double[] tops = new double[lines.size()];
        int count = tops.length;
        for (int k = 0; k < count; k++) {
            tops[k] = lines.get(k).top;
        }
        if (count < 3) {
            return tops;
        }
        double[] steps = new double[count - 1];
        for (int k = 0; k + 1 < count; k++) {
            steps[k] = tops[k + 1] - tops[k];
        }
        Arrays.sort(steps);
        double step = steps[(count - 1) / 2];
        for (int k = 1; k < count; k++) {
            double expected = tops[k - 1] + step;
            if (Math.abs(tops[k] - expected) < step * 0.25) {
                tops[k] = Math.min(tops[k], expected);
            }
        }
        return tops;
    }

    /** The words of one line in the order in which they are seen, from left to right. */
    private final class Order {
        final int from;
        final int count;
        final byte[] levels;
        final Integer[] seen;
        /** Where they begin and end. */
        final int[] sides;

        Order(int from, int to, boolean backwards) {
            this.from = from;
            count = to - from;
            levels = new byte[count];
            seen = new Integer[count];
            sides = new int[count * 2];
            int start = words.get(from)[0];
            Bidi bidi = new Bidi(text.substring(start, words.get(to - 1)[1]),
                    backwards ? Bidi.DIRECTION_RIGHT_TO_LEFT : Bidi.DIRECTION_LEFT_TO_RIGHT);
            for (int i = 0; i < count; i++) {
                levels[i] = (byte) bidi.getLevelAt(words.get(from + i)[0] - start);
                seen[i] = i;
            }
            Bidi.reorderVisually(levels, 0, seen, 0, count);
        }

        /**
         * Find the sides. Of the gaps those are taken that are wide and make the words about
         * as long as they should be. Returns how badly it fits.
         */
        double cut(Line line) {
            int[] pieces = line.pieces;
            int last = pieces.length / 2;
            double scale = (line.right() - line.left()) / widthOfLine(from, from + count);
            double[] wide = new double[count];
            for (int i = 0; i < count; i++) {
                wide[i] = widthOfWord(words.get(from + seen[i])) * scale;
            }
            if (last < count) {
                // Something joins them. Share the line out by their widths.
                double at = line.left();
                for (int i = 0; i < count; i++) {
                    sides[i * 2] = (int) Math.round(at);
                    sides[i * 2 + 1] = (int) Math.round(at + wide[i]);
                    at += wide[i] + SPACE / 1000.0 * scale;
                }
                return 0;
            }
            // What the first words cost, if the last of them ends with this piece.
            double[][] costs = new double[count + 1][last + 1];
            int[][] starts = new int[count + 1][last + 1];
            for (double[] row : costs) {
                Arrays.fill(row, NEVER);
            }
            costs[0][0] = 0;
            for (int i = 0; i < count; i++) {
                for (int start = i; start < last; start++) {
                    if (costs[i][start] >= NEVER) {
                        continue;
                    }
                    double sum = costs[i][start];
                    if (start > 0) {
                        double gap = pieces[start * 2] - pieces[start * 2 - 1];
                        double lack = Math.max(0, 1 - gap / line.border);
                        sum += lack * lack * 6;
                    }
                    for (int end = start + 1; end <= last; end++) {
                        if (end > start + 1) {
                            double gap = pieces[end * 2 - 2] - pieces[end * 2 - 3];
                            sum += gap > line.border ? Math.min(3, 0.5 + 3 * (gap / line.border - 1)) : 0;
                        }
                        double off = pieces[end * 2 - 1] - pieces[start * 2] - wide[i];
                        off /= scale * 0.25 + wide[i] * 0.12;
                        if (sum + off * off < costs[i + 1][end]) {
                            costs[i + 1][end] = sum + off * off;
                            starts[i + 1][end] = start;
                        }
                    }
                }
            }
            for (int i = count, end = last; i > 0; i--) {
                int start = starts[i][end];
                sides[i * 2 - 2] = pieces[start * 2];
                sides[i * 2 - 1] = pieces[end * 2 - 1];
                end = start;
            }
            return costs[count][last];
        }

        void put(int top, int bottom, int[] places) {
            for (int i = 0; i < count; i++) {
                int[] word = words.get(from + seen[i]);
                boolean backwards = levels[seen[i]] % 2 == 1;
                double all = Math.max(0.01, widthOfWord(word));
                double wide = sides[i * 2 + 1] - sides[i * 2];
                double done = 0;
                for (int at = word[0]; at < word[1]; at++) {
                    double next = done + widthOf(at, word[1]);
                    double near = sides[i * 2] + wide * (backwards ? all - next : done) / all;
                    double far = sides[i * 2] + wide * (backwards ? all - done : next) / all;
                    side(places, at, near, top, far, bottom);
                    done = next;
                }
            }
            // A space lies between the words that it parts.
            for (int i = 0; i + 1 < count; i++) {
                if (Math.abs(seen[i] - seen[i + 1]) == 1) {
                    int at = words.get(from + Math.min(seen[i], seen[i + 1]))[1];
                    side(places, at, sides[i * 2 + 1], top, sides[i * 2 + 2], bottom);
                }
            }
        }
    }

    private static void side(int[] places, int at, double left, int top, double right, int bottom) {
        places[at * 4] = (int) Math.round(left);
        places[at * 4 + 1] = top;
        places[at * 4 + 2] = (int) Math.round(right);
        places[at * 4 + 3] = bottom;
    }
}
