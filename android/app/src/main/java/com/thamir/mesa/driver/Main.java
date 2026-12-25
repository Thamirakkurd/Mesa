package com.thamir.mesa.driver;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.UiAutomation;
import android.content.ClipData;
import android.content.ComponentName;
import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.PixelFormat;
import android.hardware.display.VirtualDisplay;
import android.media.AudioManager;
import android.media.Image;
import android.media.ImageReader;
import android.os.Build;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Base64;
import android.util.Log;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.lang.reflect.Constructor;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.net.InetAddress;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.LinkedHashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.Executor;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;

/**
 * Persistent Shizuku {@code app_process} helper providing thin Android OS primitives
 * to Mesa's Rust runtime over authenticated loopback sockets.
 *
 * <p>No HTTP client, no AI logic, no state persistence: only UiAutomation tree reads,
 * AccessibilityEvent change notifications, direct InputEvent injection, Unicode
 * {@code ACTION_SET_TEXT} / clipboard paste, off-screen VirtualDisplay management,
 * the screen for the app in Draft UI, and screenshots.
 *
 * <p>Three connections, so that a slow job never delays a tap:
 * {@code cmd} answers one line per command, {@code frames} answers screenshot commands,
 * and {@code events} is written to whenever the screen changes. Each starts with the
 * line {@code <token> <role>}. Losing the {@code cmd} connection ends the process.
 */
public final class Main {
    /** Longest wait for another screen reader to finish. */
    private static final long CONNECT_TIMEOUT_MS = 5_000;
    /** How long a page or game without a text box may take to read the clipboard. */
    private static final long PASTE_MS = 400;
    /** Longer text is pasted, since each key takes a few milliseconds. */
    private static final int MAX_KEYS = 80;
    /** Distance between two touches of a drawn line, in pixels. */
    private static final double PATH_STEP_PX = 12;
    /** Least time between two change notices. */
    private static final long NOTICE_GAP_MS = 12;
    private static final int FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES = 1;
    // PUBLIC | OWN_CONTENT_ONLY | SUPPORTS_TOUCH | DESTROY_CONTENT_ON_REMOVAL | TRUSTED: what the
    // user does not take over is closed with it, and does not jump onto the phone's own screen.
    private static final int VD_FLAGS = 1 | 8 | 64 | 256 | 1024;
    /**
     * TOUCH_FEEDBACK_DISABLED | OWN_FOCUS | STEAL_TOP_FOCUS_DISABLED, from Android 14 on: the
     * assistant writes there while the user writes on the phone's own screen, and neither takes
     * the keyboard from the other. Without the last one, each touch there closes the user's.
     */
    private static final int VD_OWN_FOCUS = 1 << 13 | 1 << 14 | 1 << 16;

    private static final class VirtualDisplaySlot {
        final VirtualDisplay display;
        final ImageReader reader;
        final int width;
        final int height;
        /** The newest picture. The display only sends one when something changes. */
        Bitmap last;

        VirtualDisplaySlot(VirtualDisplay display, ImageReader reader, int width, int height) {
            this.display = display;
            this.reader = reader;
            this.width = width;
            this.height = height;
        }

        void release() {
            try {
                display.release();
            } catch (Throwable ignored) {
                // Best-effort VirtualDisplay cleanup.
            }
            try {
                reader.close();
            } catch (Throwable ignored) {
                // Best-effort ImageReader cleanup.
            }
        }
    }

    private final UiAutomation ui;
    private final HandlerThread thread;
    private final ScreenState screen;
    private final Method injectQuickly = findQuickInject();
    private final Map<Integer, VirtualDisplaySlot> virtualDisplays = new HashMap<>();
    /** The app that Draft UI shows, once there was one. */
    private LiveScreen live;

    private Main(UiAutomation ui, HandlerThread thread) {
        this.ui = ui;
        this.thread = thread;
        this.screen = new ScreenState(new ScreenState.Source() {
            @Override
            public List<AccessibilityWindowInfo> windows(int displayId) {
                if (displayId == 0 || Build.VERSION.SDK_INT < 30) {
                    return ui.getWindows();
                }
                return ui.getWindowsOnAllDisplays().get(displayId);
            }

            @Override
            public AccessibilityNodeInfo activeRoot() {
                return ui.getRootInActiveWindow();
            }

            @Override
            public void refresh() {
                // Before Android 14 the memory cannot be cleared. It is then as old as
                // the newest change the app has reported.
                if (Build.VERSION.SDK_INT >= 34) {
                    ui.clearCache();
                }
            }

            @Override
            public Set<String> seen(int displayId) {
                return appsSeenOn(displayId);
            }

            @Override
            public Bitmap picture(int displayId) {
                return Main.this.picture(displayId);
            }
        });
    }

    /**
     * The apps that can be seen on a display, also behind a dialog, with the topmost one first,
     * or null before Android 12, which calls all of this differently.
     */
    private static Set<String> appsSeenOn(int displayId) {
        try {
            Object tasks = service("activity_task", "android.app.IActivityTaskManager$Stub");
            List<?> roots = (List<?>) Class.forName("android.app.IActivityTaskManager")
                    .getMethod("getAllRootTaskInfosOnDisplay", int.class)
                    .invoke(tasks, displayId);
            Set<String> names = new LinkedHashSet<>();
            for (Object root : roots) {
                Class<?> info = root.getClass();
                if (!info.getField("visible").getBoolean(root)) {
                    continue;
                }
                for (String field : new String[] {"topActivity", "baseActivity"}) {
                    ComponentName activity = (ComponentName) info.getField(field).get(root);
                    if (activity != null) {
                        names.add(activity.getPackageName());
                    }
                }
                for (String name : (String[]) info.getField("childTaskNames").get(root)) {
                    names.add(name.split("/", 2)[0]);
                }
            }
            return names;
        } catch (ReflectiveOperationException | RuntimeException err) {
            return null;
        }
    }

    /** What a display shows now. Its points can be read, and the caller recycles it. */
    private Bitmap picture(int displayId) {
        Bitmap taken = displayId == 0 ? ui.takeScreenshot() : captureVirtualDisplayBitmap(displayId);
        if (taken == null || taken.getConfig() != Bitmap.Config.HARDWARE) {
            return taken;
        }
        Bitmap readable = taken.copy(Bitmap.Config.ARGB_8888, false);
        taken.recycle();
        return readable;
    }

    public static void main(String[] args) {
        if (args.length < 1) {
            System.err.println("usage: com.thamir.mesa.driver.Main <port>");
            System.exit(2);
            return;
        }
        int port;
        try {
            port = Integer.parseInt(args[0]);
        } catch (NumberFormatException e) {
            System.err.println("invalid port");
            System.exit(2);
            return;
        }
        String token = System.getenv("MESA_DRIVER_TOKEN");
        if (token == null || token.isEmpty()) {
            System.err.println("missing MESA_DRIVER_TOKEN");
            System.exit(2);
            return;
        }
        // Newer Android versions hand the accessibility connection a handler on the main
        // looper and crash without one, so the main thread only serves that looper.
        Looper.prepareMainLooper();
        new Thread(() -> work(port, token), "mesa-driver").start();
        Looper.loop();
    }

    /** Connect to the screen and answer Mesa until it hangs up, then end the process. */
    private static void work(int port, String token) {
        Main driver = null;
        int code = 0;
        try {
            driver = connectUiAutomation();
            driver.serve(port, token);
        } catch (Throwable t) {
            System.err.println("mesa-driver fatal: " + t.getClass().getSimpleName() + ": " + t.getMessage());
            code = 1;
        } finally {
            if (driver != null) {
                driver.shutdown();
            }
            System.exit(code);
        }
    }

    /**
     * Android allows one UiAutomation at a time. A {@code uiautomator dump} that is just
     * finishing blocks this one for a moment, so try again for a few seconds.
     */
    private static void connect(UiAutomation ui) throws Exception {
        long deadline = SystemClock.uptimeMillis() + CONNECT_TIMEOUT_MS;
        while (true) {
            try {
                try {
                    Method withFlags = UiAutomation.class.getDeclaredMethod("connect", int.class);
                    withFlags.setAccessible(true);
                    // Without this flag Android turns off TalkBack and Mesa's own service.
                    withFlags.invoke(ui, FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES);
                } catch (NoSuchMethodException e) {
                    Method plain = UiAutomation.class.getDeclaredMethod("connect");
                    plain.setAccessible(true);
                    plain.invoke(ui);
                }
                return;
            } catch (InvocationTargetException e) {
                if (SystemClock.uptimeMillis() >= deadline) {
                    throw e;
                }
                SystemClock.sleep(300);
            }
        }
    }

    private static Main connectUiAutomation() throws Exception {
        HandlerThread ht = new HandlerThread("mesa-driver-ui");
        ht.start();
        Looper looper = ht.getLooper();
        Class<?> connClass = Class.forName("android.app.UiAutomationConnection");
        Object conn = connClass.getDeclaredConstructor().newInstance();
        Class<?> iConn = Class.forName("android.app.IUiAutomationConnection");
        Constructor<UiAutomation> ctor = UiAutomation.class.getDeclaredConstructor(Looper.class, iConn);
        ctor.setAccessible(true);
        UiAutomation ui = ctor.newInstance(looper, conn);
        connect(ui);
        try {
            AccessibilityServiceInfo info = ui.getServiceInfo();
            if (info != null) {
                info.flags |= AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS
                        | AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS
                        | AccessibilityServiceInfo.FLAG_INCLUDE_NOT_IMPORTANT_VIEWS;
                ui.setServiceInfo(info);
            }
        } catch (Throwable ignored) {
            // Continue with default service flags if OEM restricts updates.
        }
        Main driver = new Main(ui, ht);
        ui.setOnAccessibilityEventListener(driver.screen::onEvent);
        return driver;
    }

    private static Socket open(int port, String token, String role) throws Exception {
        Socket socket = new Socket(InetAddress.getByName("127.0.0.1"), port);
        socket.setTcpNoDelay(true);
        socket.getOutputStream().write((token + " " + role + "\n").getBytes(StandardCharsets.UTF_8));
        socket.getOutputStream().flush();
        return socket;
    }

    private void serve(int port, String token) throws Exception {
        try (Socket cmd = open(port, token, "cmd");
                Socket frames = open(port, token, "frames");
                Socket events = open(port, token, "events");
                Socket shell = open(port, token, "shell")) {
            background("mesa-driver-frames", () -> answer(frames));
            background("mesa-driver-events", () -> announce(events));
            background("mesa-driver-shell", () -> runCommands(shell));
            answer(cmd);
        }
    }

    private interface Job {
        void run() throws Exception;
    }

    private static void background(String name, Job job) {
        Thread worker = new Thread(() -> {
            try {
                job.run();
            } catch (Throwable ignored) {
                // The connection closed. The cmd connection decides when to exit.
            }
        }, name);
        worker.setDaemon(true);
        worker.start();
    }

    /** Answer commands on one connection until it closes. */
    private void answer(Socket socket) throws Exception {
        BufferedInputStream in = new BufferedInputStream(socket.getInputStream());
        DataOutputStream out = new DataOutputStream(new BufferedOutputStream(socket.getOutputStream()));
        while (true) {
            String line = readLine(in);
            if (line == null) {
                return;
            }
            line = line.trim();
            if (line.isEmpty()) {
                continue;
            }
            String[] parts = line.split(" ");
            if ("QUIT".equals(parts[0])) {
                writeLine(out, "OK");
                return;
            }
            try {
                handleCommand(parts[0], parts, out);
            } catch (Throwable t) {
                String msg = t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName();
                writeLine(out, "ERR " + msg.replace('\n', ' ').replace('\r', ' '));
            }
        }
    }

    /** Run shell commands ({@code RUN <ms> <base64>}) one at a time until the connection closes. */
    private static void runCommands(Socket socket) throws Exception {
        BufferedInputStream in = new BufferedInputStream(socket.getInputStream());
        DataOutputStream out = new DataOutputStream(new BufferedOutputStream(socket.getOutputStream()));
        String line;
        while ((line = readLine(in)) != null) {
            String[] parts = line.trim().split(" ");
            if (!"RUN".equals(parts[0])) {
                continue; // A stop, seen by the command it was for, or too late for it.
            }
            try {
                String command = new String(Base64.decode(parts[2], Base64.DEFAULT), StandardCharsets.UTF_8);
                ShellCommand.run(command, Long.parseLong(parts[1]), in, out);
            } catch (Exception e) {
                writeLine(out, "ERR " + String.valueOf(e.getMessage()).replace('\n', ' '));
            }
        }
    }

    /** Write the newest change number each time the screen changes. */
    private void announce(Socket socket) throws Exception {
        DataOutputStream out = new DataOutputStream(new BufferedOutputStream(socket.getOutputStream()));
        long sent = 0;
        long moved = 0;
        int keyboard = 0;
        while (true) {
            long current = screen.waitForChange(sent, 10_000);
            int edge = screen.keyboard();
            if (edge != keyboard) {
                keyboard = edge;
                writeLine(out, "K " + edge);
            }
            long moves = screen.moves();
            if (moves != moved) {
                moved = moves;
                writeLine(out, "M " + moves);
            }
            // Also written on a timeout, so a dead connection is noticed.
            writeLine(out, "V " + current);
            sent = current;
            SystemClock.sleep(NOTICE_GAP_MS);
        }
    }

    private void handleCommand(String cmd, String[] parts, DataOutputStream out) throws Exception {
        String refusal = screen.refusal(parts);
        if (refusal != null) {
            writeLine(out, refusal);
            return;
        }
        switch (cmd) {
            case "PING":
                writeLine(out, "PONG");
                break;
            case "LOCKED":
                screen.lockApps(parts.length >= 2 ? parts[1] : "");
                writeLine(out, "OK");
                break;
            case "FRONT":
                // A locked app was answered above.
                writeLine(out, screen.isEmpty(Integer.parseInt(parts[1])) ? "OK none" : "OK");
                break;
            case "TREE": {
                int displayId = parts.length >= 2 ? Integer.parseInt(parts[1]) : 0;
                writeLine(out, "TREE " + screen.dump(displayId));
                break;
            }
            case "TEXT": {
                boolean letters = parts.length >= 3 && "1".equals(parts[2]);
                writeLine(out, "TEXT " + screen.texts(Integer.parseInt(parts[1]), letters));
                break;
            }
            case "TAP": {
                float x = Float.parseFloat(parts[1]);
                float y = Float.parseFloat(parts[2]);
                int displayId = parts.length >= 4 ? Integer.parseInt(parts[3]) : 0;
                injectTap(x, y, displayId);
                writeLine(out, "OK");
                break;
            }
            case "DOUBLE_TAP": {
                float x = Float.parseFloat(parts[1]);
                float y = Float.parseFloat(parts[2]);
                int displayId = parts.length >= 4 ? Integer.parseInt(parts[3]) : 0;
                injectTap(x, y, displayId);
                SystemClock.sleep(55);
                injectTap(x, y, displayId);
                writeLine(out, "OK");
                break;
            }
            case "SWIPE": {
                float x1 = Float.parseFloat(parts[1]);
                float y1 = Float.parseFloat(parts[2]);
                float x2 = Float.parseFloat(parts[3]);
                float y2 = Float.parseFloat(parts[4]);
                int durationMs = parts.length >= 6 ? Integer.parseInt(parts[5]) : 280;
                int displayId = parts.length >= 7 ? Integer.parseInt(parts[6]) : 0;
                injectSwipe(x1, y1, x2, y2, Math.max(20, Math.min(durationMs, 10_000)), displayId);
                writeLine(out, "OK");
                break;
            }
            case "TRACE": {
                int durationMs = Math.max(20, Math.min(Integer.parseInt(parts[1]), 10_000));
                int displayId = Integer.parseInt(parts[2]);
                float[] points = new float[parts.length - 3];
                for (int i = 0; i < points.length; i++) {
                    points[i] = Float.parseFloat(parts[i + 3]);
                }
                injectPath(points, durationMs, displayId);
                writeLine(out, "OK");
                break;
            }
            case "KEY": {
                int keyCode = Integer.parseInt(parts[1]);
                int displayId = parts.length >= 3 ? Integer.parseInt(parts[2]) : 0;
                if (!mediaVolume(keyCode, displayId)) {
                    injectKey(keyCode, displayId);
                }
                writeLine(out, "OK");
                break;
            }
            case "SET_TEXT": {
                String b64 = parts.length >= 2 ? parts[1] : "";
                int displayId = parts.length >= 3 ? Integer.parseInt(parts[2]) : 0;
                byte[] raw = Base64.decode(b64, Base64.DEFAULT);
                String text = new String(raw, StandardCharsets.UTF_8);
                if (type(text, displayId)) {
                    writeLine(out, "OK");
                } else {
                    writeLine(out, "ERR no text box took the text");
                }
                break;
            }
            case "FRAME": {
                int maxEdge = parts.length >= 2 ? Integer.parseInt(parts[1]) : 1280;
                int quality = parts.length >= 3 ? Integer.parseInt(parts[2]) : 75;
                int displayId = parts.length >= 4 ? Integer.parseInt(parts[3]) : 0;
                sendFrame(maxEdge, quality, displayId, out);
                break;
            }
            case "VD_CREATE": {
                int w = parts.length >= 2 ? Integer.parseInt(parts[1]) : 720;
                int h = parts.length >= 3 ? Integer.parseInt(parts[2]) : 1280;
                int dpi = parts.length >= 4 ? Integer.parseInt(parts[3]) : 320;
                int displayId = createVirtualDisplay(w, h, dpi);
                writeLine(out, "VD " + displayId);
                break;
            }
            case "VD_DESTROY": {
                int displayId = parts.length >= 2 ? Integer.parseInt(parts[1]) : 0;
                destroyVirtualDisplay(displayId);
                writeLine(out, "OK");
                break;
            }
            case "LIVE": {
                if (live == null) {
                    live = new LiveScreen(new LiveScreen.Hands() {
                        @Override
                        public void inject(InputEvent event, int display) {
                            injectEvent(event, display);
                        }

                        @Override
                        public UiAutomation ui() {
                            return ui;
                        }
                    });
                }
                live.announce(parts[1]);
                writeLine(out, "OK");
                break;
            }
            case "LIVE_START":
            case "LIVE_BACK":
            case "LIVE_WALK":
            case "LIVE_STAY":
            case "LIVE_PAGE":
            case "LIVE_WORDS":
            case "LIVE_END":
                if (live == null) {
                    writeLine(out, "ERR no app is shown");
                } else {
                    writeLine(out, handleLive(cmd, parts));
                }
                break;
            default:
                writeLine(out, "ERR unknown command " + cmd);
                break;
        }
    }

    private String handleLive(String cmd, String[] parts) {
        switch (cmd) {
            case "LIVE_START":
                live.start();
                break;
            case "LIVE_BACK":
                live.back();
                break;
            case "LIVE_WALK":
                live.walk(Integer.parseInt(parts[1]));
                break;
            case "LIVE_STAY":
                live.stopWalk();
                break;
            case "LIVE_PAGE":
                live.open(Integer.parseInt(parts[1]));
                break;
            case "LIVE_WORDS":
                return "WORDS " + Base64.encodeToString(
                        live.words().getBytes(StandardCharsets.UTF_8), Base64.NO_WRAP);
            default:
                live.end();
        }
        return "OK";
    }

    /** One moment of a touch that began at {@code downTime}. */
    private void touch(int action, long downTime, float x, float y, int displayId) {
        MotionEvent event = MotionEvent.obtain(
                downTime, SystemClock.uptimeMillis(), action, x, y, 0);
        event.setSource(InputDevice.SOURCE_TOUCHSCREEN);
        injectEvent(event, displayId);
        event.recycle();
    }

    private void injectTap(float x, float y, int displayId) {
        screen.onPress((int) x, (int) y);
        long downTime = SystemClock.uptimeMillis();
        touch(MotionEvent.ACTION_DOWN, downTime, x, y, displayId);
        SystemClock.sleep(16);
        touch(MotionEvent.ACTION_UP, downTime, x, y, displayId);
    }

    /** Draw through these points (x, y, x, y, ...) at an even speed. */
    private void injectPath(float[] points, int durationMs, int displayId) {
        double length = 0;
        for (int i = 2; i + 1 < points.length; i += 2) {
            length += Math.hypot(points[i] - points[i - 2], points[i + 1] - points[i - 1]);
        }
        long downTime = SystemClock.uptimeMillis();
        touch(MotionEvent.ACTION_DOWN, downTime, points[0], points[1], displayId);
        double gone = 0;
        for (int i = 2; i + 1 < points.length; i += 2) {
            float dx = points[i] - points[i - 2];
            float dy = points[i + 1] - points[i - 1];
            double part = Math.hypot(dx, dy);
            int steps = (int) Math.max(1, Math.round(part / PATH_STEP_PX));
            for (int step = 1; step <= steps; step++) {
                float t = (float) step / steps;
                // Late steps are not waited for, so many short ones do not add up.
                long due = downTime + Math.round((gone + part * t) / Math.max(1, length) * durationMs);
                SystemClock.sleep(Math.max(0, due - SystemClock.uptimeMillis()));
                touch(MotionEvent.ACTION_MOVE, downTime, points[i - 2] + dx * t, points[i - 1] + dy * t, displayId);
            }
            gone += part;
        }
        SystemClock.sleep(8);
        int last = points.length - 2;
        touch(MotionEvent.ACTION_UP, downTime, points[last], points[last + 1], displayId);
    }

    private void injectSwipe(float x1, float y1, float x2, float y2, int durationMs, int displayId) {
        long downTime = SystemClock.uptimeMillis();
        touch(MotionEvent.ACTION_DOWN, downTime, x1, y1, displayId);
        int steps = Math.max(2, Math.min(60, durationMs / 12));
        long stepMs = Math.max(5L, durationMs / steps);
        for (int i = 1; i < steps; i++) {
            SystemClock.sleep(stepMs);
            float t = (float) i / (float) steps;
            float cx = x1 + (x2 - x1) * t;
            float cy = y1 + (y2 - y1) * t;
            touch(MotionEvent.ACTION_MOVE, downTime, cx, cy, displayId);
        }
        SystemClock.sleep(stepMs);
        touch(MotionEvent.ACTION_UP, downTime, x2, y2, displayId);
    }

    /**
     * Turn the sound of music and videos up or down. While nothing plays, Android answers the
     * first press of such a key with the slider alone, and the volume stays as it was.
     *
     * @return false when this is no volume key, or Android does not say how loud it is
     */
    private boolean mediaVolume(int keyCode, int displayId) {
        int way = keyCode == KeyEvent.KEYCODE_VOLUME_UP ? AudioManager.ADJUST_RAISE
                : keyCode == KeyEvent.KEYCODE_VOLUME_DOWN ? AudioManager.ADJUST_LOWER : 0;
        Object audio = way == 0 ? null : service("audio", "android.media.IAudioService$Stub");
        int before = audio == null ? -1 : musicVolume(audio);
        if (before < 0) {
            return false;
        }
        try {
            audio.getClass().getMethod("adjustStreamVolume",
                    int.class, int.class, int.class, String.class).invoke(audio,
                    AudioManager.STREAM_MUSIC, way, AudioManager.FLAG_SHOW_UI, "com.android.shell");
        } catch (Throwable ignored) {
            // The key itself does it below.
        }
        for (int press = 0; press < 2 && !volumeMoved(audio, before); press++) {
            injectKey(keyCode, displayId);
        }
        return true;
    }

    private static boolean volumeMoved(Object audio, int before) {
        for (int look = 0; look < 8; look++) {
            if (musicVolume(audio) != before) {
                return true;
            }
            SystemClock.sleep(25);
        }
        return false;
    }

    /** How loud music and videos are, or -1 when Android does not say. */
    private static int musicVolume(Object audio) {
        try {
            return (Integer) audio.getClass().getMethod("getStreamVolume", int.class)
                    .invoke(audio, AudioManager.STREAM_MUSIC);
        } catch (Throwable ignored) {
            return -1;
        }
    }

    private void injectKey(int keyCode, int displayId) {
        long now = SystemClock.uptimeMillis();
        injectEvent(new KeyEvent(now, now, KeyEvent.ACTION_DOWN, keyCode, 0), displayId);
        injectEvent(new KeyEvent(now, SystemClock.uptimeMillis(), KeyEvent.ACTION_UP, keyCode, 0), displayId);
    }

    private void injectEvent(InputEvent event, int displayId) {
        if (displayId != 0) {
            try {
                Method setDisplayId = InputEvent.class.getMethod("setDisplayId", int.class);
                setDisplayId.invoke(event, displayId);
            } catch (Throwable ignored) {
                // Fall back to default display if unavailable.
            }
            if (injectViaInputManager(event)) {
                return;
            }
        }
        if (!inject(event)) {
            throw new IllegalStateException("Android refused the input");
        }
    }

    /**
     * The public call waits until every window animation has finished, which holds each
     * tap back by up to several hundred milliseconds. Rust already waits for the screen
     * to settle, so the hidden variant without that wait is used where it exists.
     */
    private boolean inject(InputEvent event) {
        Method quick = injectQuickly;
        if (quick != null) {
            try {
                return (Boolean) quick.invoke(ui, event, false, false);
            } catch (IllegalAccessException | ClassCastException ignored) {
                // Use the public call instead.
            } catch (InvocationTargetException e) {
                throw new IllegalStateException(String.valueOf(e.getCause()));
            }
        }
        return ui.injectInputEvent(event, false);
    }

    private static Method findQuickInject() {
        try {
            Method method = UiAutomation.class.getDeclaredMethod(
                    "injectInputEvent", InputEvent.class, boolean.class, boolean.class);
            method.setAccessible(true);
            return method;
        } catch (NoSuchMethodException | SecurityException ignored) {
            return null;
        }
    }

    private static boolean injectViaInputManager(InputEvent event) {
        for (String className : new String[]{
                "android.hardware.input.InputManagerGlobal",
                "android.hardware.input.InputManager"
        }) {
            try {
                Class<?> cls = Class.forName(className);
                Object mgr = cls.getMethod("getInstance").invoke(null);
                if (mgr != null) {
                    Method inject = cls.getMethod("injectInputEvent", InputEvent.class, int.class);
                    Object ok = inject.invoke(mgr, event, 0);
                    if (Boolean.TRUE.equals(ok)) {
                        return true;
                    }
                }
            } catch (Throwable ignored) {
                // Try next class or fall back to UiAutomation.
            }
        }
        return false;
    }

    /** Write text in the box with the cursor, in place of what it holds. */
    private boolean type(String text, int displayId) {
        AccessibilityNodeInfo box = screen.awaitBox(displayId);
        // Direct: about 5 ms, any language.
        if (box != null && ScreenState.write(box, text)) {
            return true;
        }
        // Some boxes refuse that, and some web pages and games show no box at all. Keys go
        // where the cursor is, so it must be in the right box.
        String before = "";
        if (box != null) {
            if (!box.isFocused()) {
                return false;
            }
            before = ScreenState.written(box);
            ScreenState.selectAll(box);
        }
        KeyEvent[] keys = keysFor(text);
        if (keys == null) {
            return paste(text, box, before, displayId);
        }
        for (KeyEvent key : keys) {
            injectEvent(KeyEvent.changeTimeRepeat(key, SystemClock.uptimeMillis(), 0), displayId);
        }
        return box == null || ScreenState.awaitText(box, before, text);
    }

    /** The key presses that write a short line, or null when there are none for it. */
    private static KeyEvent[] keysFor(String text) {
        // A line break would press Enter, and that sends a message.
        return text.length() > MAX_KEYS || text.indexOf('\n') >= 0 ? null
                : KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD).getEvents(text.toCharArray());
    }

    /** For what no key can write. The user gets their own clipboard back. */
    private boolean paste(String text, AccessibilityNodeInfo box, String before, int displayId) {
        Object clipboard = service("clipboard", "android.content.IClipboard$Stub");
        if (clipboard == null) {
            return false;
        }
        Object previous = callClipboard(clipboard, "getPrimaryClip", null);
        if (callClipboard(clipboard, "setPrimaryClip", ClipData.newPlainText("mesa", text)) == null) {
            return false;
        }
        SystemClock.sleep(15);
        injectKey(KeyEvent.KEYCODE_PASTE, displayId);
        // The app reads the clipboard when it gets to it, so it must still be there then.
        boolean written = true;
        if (box == null) {
            SystemClock.sleep(PASTE_MS);
        } else {
            written = ScreenState.awaitText(box, before, text);
        }
        ClipData restored = previous instanceof ClipData
                ? (ClipData) previous
                : ClipData.newPlainText("", "");
        callClipboard(clipboard, "setPrimaryClip", restored);
        return written;
    }

    /** One of Android's own services, or null when it cannot be reached. */
    static Object service(String name, String stubClass) {
        try {
            Class<?> sm = Class.forName("android.os.ServiceManager");
            IBinder binder = (IBinder) sm.getMethod("getService", String.class).invoke(null, name);
            if (binder == null) {
                return null;
            }
            Class<?> stub = Class.forName(stubClass);
            return stub.getMethod("asInterface", IBinder.class).invoke(null, binder);
        } catch (Throwable ignored) {
            return null;
        }
    }

    /**
     * Call a hidden clipboard method. Its extra arguments differ between Android
     * versions, so they are filled in by type: the caller's package first, then
     * nothing, user 0 and the default device.
     *
     * @return the result, {@code true} for a method without one, or null on failure
     */
    private static Object callClipboard(Object clipboard, String name, ClipData clip) {
        for (Method method : clipboard.getClass().getMethods()) {
            if (!name.equals(method.getName())) {
                continue;
            }
            Class<?>[] types = method.getParameterTypes();
            Object[] args = new Object[types.length];
            boolean named = false;
            for (int i = 0; i < types.length; i++) {
                if (types[i] == ClipData.class) {
                    args[i] = clip;
                } else if (types[i] == String.class && !named) {
                    args[i] = "com.android.shell";
                    named = true;
                } else if (types[i] == int.class) {
                    args[i] = 0;
                } else if (types[i] == boolean.class) {
                    args[i] = false;
                }
            }
            try {
                Object result = method.invoke(clipboard, args);
                return method.getReturnType() == void.class ? Boolean.TRUE : result;
            } catch (Throwable ignored) {
                // Try the next overload.
            }
        }
        return null;
    }

    private void sendFrame(int maxEdge, int quality, int displayId, DataOutputStream out)
            throws Exception {
        Bitmap bmp = picture(displayId);
        if (bmp == null) {
            writeLine(out, "ERR screenshot unavailable");
            return;
        }
        Bitmap scaled = bmp;
        try {
            int w = bmp.getWidth();
            int h = bmp.getHeight();
            int longest = Math.max(w, h);
            if (maxEdge > 0 && longest > maxEdge) {
                float ratio = (float) maxEdge / (float) longest;
                int nw = Math.max(1, Math.round(w * ratio));
                int nh = Math.max(1, Math.round(h * ratio));
                scaled = Bitmap.createScaledBitmap(bmp, nw, nh, true);
            }
            ByteArrayOutputStream jpeg = new ByteArrayOutputStream(32 * 1024);
            int q = Math.max(30, Math.min(95, quality));
            scaled.compress(Bitmap.CompressFormat.JPEG, q, jpeg);
            byte[] bytes = jpeg.toByteArray();
            String header = "FRAME " + scaled.getWidth() + " " + scaled.getHeight() + " " + bytes.length + "\n";
            out.write(header.getBytes(StandardCharsets.UTF_8));
            out.write(bytes);
            out.flush();
        } finally {
            if (scaled != bmp) {
                scaled.recycle();
            }
            bmp.recycle();
        }
    }

    private int createVirtualDisplay(int rawW, int rawH, int rawDpi) throws Exception {
        int width = Math.max(360, Math.min(rawW, 1440));
        int height = Math.max(640, Math.min(rawH, 2880));
        int dpi = Math.max(160, Math.min(rawDpi, 640));
        ImageReader reader = ImageReader.newInstance(width, height, PixelFormat.RGBA_8888, 2);
        VirtualDisplay vd = null;
        try {
            int flags = Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
                    ? VD_FLAGS | VD_OWN_FOCUS : VD_FLAGS;
            vd = createDisplay("mesa-bg", width, height, dpi, reader.getSurface(), flags);
            if (vd == null || vd.getDisplay() == null) {
                throw new IllegalStateException("virtual display unavailable on this device");
            }
            int displayId = vd.getDisplay().getDisplayId();
            if (displayId <= 0) {
                vd.release();
                throw new IllegalStateException("invalid virtual display id " + displayId);
            }
            keyboardOn(displayId, KEYBOARD_HIDDEN);
            synchronized (virtualDisplays) {
                VirtualDisplaySlot prev = virtualDisplays.put(
                        displayId, new VirtualDisplaySlot(vd, reader, width, height));
                if (prev != null) {
                    prev.release();
                }
            }
            return displayId;
        } catch (Throwable t) {
            if (vd != null) {
                try {
                    vd.release();
                } catch (Throwable ignored) {
                    // Best-effort cleanup on failure.
                }
            }
            reader.close();
            if (t instanceof Exception) {
                throw (Exception) t;
            }
            throw new IllegalStateException(t.getMessage(), t);
        }
    }

    static VirtualDisplay createDisplay(
            String name, int width, int height, int dpi, Surface surface, int flags) throws Exception {
        Class<?> builderCls = Class.forName("android.hardware.display.VirtualDisplayConfig$Builder");
        Object builder = builderCls
                .getConstructor(String.class, int.class, int.class, int.class)
                .newInstance(name, width, height, dpi);
        builderCls.getMethod("setSurface", Surface.class).invoke(builder, surface);
        builderCls.getMethod("setFlags", int.class).invoke(builder, flags);
        Object config = builderCls.getMethod("build").invoke(builder);

        Class<?> dmgCls = Class.forName("android.hardware.display.DisplayManagerGlobal");
        Object dmg = dmgCls.getMethod("getInstance").invoke(null);
        if (dmg == null) {
            return null;
        }
        Context context = shellContext();
        Throwable reason = null;
        Executor directExec = Runnable::run;
        for (Method m : dmgCls.getMethods()) {
            if (!"createVirtualDisplay".equals(m.getName())) {
                continue;
            }
            Class<?>[] params = m.getParameterTypes();
            if (params.length == 5
                    && params[2].isAssignableFrom(config.getClass())) {
                try {
                    Object res = m.invoke(dmg, context, null, config, null, directExec);
                    if (res instanceof VirtualDisplay) {
                        return (VirtualDisplay) res;
                    }
                } catch (InvocationTargetException e) {
                    reason = e.getCause();
                } catch (Throwable e) {
                    reason = e;
                }
            } else if (params.length == 6
                    && params[2].isAssignableFrom(config.getClass())) {
                try {
                    Object res = m.invoke(dmg, context, null, config, null, directExec, context);
                    if (res instanceof VirtualDisplay) {
                        return (VirtualDisplay) res;
                    }
                } catch (InvocationTargetException e) {
                    reason = e.getCause();
                } catch (Throwable e) {
                    reason = e;
                }
            }
        }
        if (reason != null) {
            throw new IllegalStateException(String.valueOf(reason.getMessage()), reason);
        }
        return null;
    }

    /** Where the keyboard goes for a display, as in WindowManager.DISPLAY_IME_POLICY_*. */
    static final int KEYBOARD_LOCAL = 0;
    static final int KEYBOARD_HIDDEN = 2;

    /** Without this it comes on the phone's own screen, over the app of the user. */
    static void keyboardOn(int displayId, int policy) {
        try {
            Object windows = service("window", "android.view.IWindowManager$Stub");
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                windows.getClass().getMethod("setDisplayImePolicy", int.class, int.class)
                        .invoke(windows, displayId, policy);
            } else {
                windows.getClass().getMethod("setShouldShowIme", int.class, boolean.class)
                        .invoke(windows, displayId, policy == KEYBOARD_LOCAL);
            }
        } catch (Exception err) {
            Log.w(LiveScreen.TAG, "the keyboard comes on the phone's own screen", err);
        }
    }

    /** The shell's context, or null where this process may not have one. */
    private static Context shellContext() {
        FutureTask<Context> task = new FutureTask<>(() -> {
            Class<?> threadClass = Class.forName("android.app.ActivityThread");
            Object thread = threadClass.getMethod("currentActivityThread").invoke(null);
            if (thread == null) {
                thread = threadClass.getMethod("systemMain").invoke(null);
            }
            Context system = (Context) threadClass.getMethod("getSystemContext").invoke(thread);
            // Android checks that the package belongs to this process: the shell's does.
            return system.createPackageContext("com.android.shell", 0);
        });
        // It belongs to the thread that creates it, which must have a looper.
        new Handler(Looper.getMainLooper()).post(task);
        try {
            return task.get(5, TimeUnit.SECONDS);
        } catch (Exception e) {
            return null;
        }
    }

    private Bitmap captureVirtualDisplayBitmap(int displayId) {
        VirtualDisplaySlot slot;
        synchronized (virtualDisplays) {
            slot = virtualDisplays.get(displayId);
        }
        if (slot == null) {
            return null;
        }
        Image image = null;
        try {
            image = slot.reader.acquireLatestImage();
            if (image == null) {
                return slot.last == null ? null : slot.last.copy(Bitmap.Config.ARGB_8888, false);
            }
            Image.Plane[] planes = image.getPlanes();
            if (planes == null || planes.length == 0) {
                return null;
            }
            ByteBuffer buffer = planes[0].getBuffer();
            int pixelStride = planes[0].getPixelStride();
            int rowStride = planes[0].getRowStride();
            int rowPadding = rowStride - pixelStride * slot.width;
            int paddedWidth = slot.width + (pixelStride > 0 ? rowPadding / pixelStride : 0);
            Bitmap raw = Bitmap.createBitmap(paddedWidth, slot.height, Bitmap.Config.ARGB_8888);
            raw.copyPixelsFromBuffer(buffer);
            Bitmap picture = Bitmap.createBitmap(raw, 0, 0, slot.width, slot.height);
            if (picture != raw) {
                raw.recycle();
            }
            if (slot.last != null) {
                slot.last.recycle();
            }
            // The caller recycles what it gets, so it gets a copy.
            slot.last = picture;
            return picture.copy(Bitmap.Config.ARGB_8888, false);
        } catch (Throwable ignored) {
            return null;
        } finally {
            if (image != null) {
                image.close();
            }
        }
    }

    private void destroyVirtualDisplay(int displayId) {
        VirtualDisplaySlot slot;
        synchronized (virtualDisplays) {
            slot = virtualDisplays.remove(displayId);
        }
        if (slot != null) {
            slot.release();
        }
    }

    private void destroyAllVirtualDisplays() {
        List<VirtualDisplaySlot> slots;
        synchronized (virtualDisplays) {
            slots = new ArrayList<>(virtualDisplays.values());
            virtualDisplays.clear();
        }
        for (VirtualDisplaySlot slot : slots) {
            slot.release();
        }
    }

    private void shutdown() {
        if (live != null) {
            live.end();
        }
        destroyAllVirtualDisplays();
        try {
            Method disconnect = UiAutomation.class.getDeclaredMethod("disconnect");
            disconnect.setAccessible(true);
            disconnect.invoke(ui);
        } catch (Throwable ignored) {
            // Best-effort disconnect on teardown.
        }
        thread.quitSafely();
    }

    private static void writeLine(DataOutputStream out, String line) throws Exception {
        out.write((line + "\n").getBytes(StandardCharsets.UTF_8));
        out.flush();
    }

    private static String readLine(InputStream in) throws Exception {
        ByteArrayOutputStream buf = new ByteArrayOutputStream(128);
        int b;
        while ((b = in.read()) != -1) {
            if (b == '\n') {
                return buf.toString(StandardCharsets.UTF_8.name());
            }
            if (b != '\r') {
                buf.write(b);
            }
            if (buf.size() > 64 * 1024) {
                throw new EOFException("command line too long");
            }
        }
        return buf.size() == 0 ? null : buf.toString(StandardCharsets.UTF_8.name());
    }
}
