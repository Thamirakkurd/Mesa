package com.thamir.mesa.driver;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.UiAutomation;
import android.content.ClipData;
import android.graphics.Bitmap;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.hardware.display.VirtualDisplay;
import android.media.Image;
import android.media.ImageReader;
import android.os.Build;
import android.os.Bundle;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Base64;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.accessibility.AccessibilityEvent;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.BufferedInputStream;
import java.io.BufferedOutputStream;
import java.io.ByteArrayOutputStream;
import java.io.DataOutputStream;
import java.io.EOFException;
import java.io.InputStream;
import java.lang.reflect.Constructor;
import java.lang.reflect.Method;
import java.net.InetAddress;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.Executor;
import java.util.concurrent.atomic.AtomicLong;

/**
 * Persistent Shizuku {@code app_process} helper providing thin Android OS primitives
 * to Mesa's Rust runtime over an authenticated loopback socket.
 *
 * <p>No HTTP client, no AI logic, no state persistence: only UiAutomation tree reads,
 * AccessibilityEvent change notifications, direct InputEvent injection, Unicode
 * {@code ACTION_SET_TEXT} / clipboard paste, off-screen VirtualDisplay management,
 * and change-gated screenshots.
 */
public final class Main {
    private static final int MAX_NODES = 400;
    private static final int FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES = 1;
    private static final int VD_FLAGS = 1 | 8 | 64 | 1024; // PUBLIC | OWN_CONTENT_ONLY | SUPPORTS_TOUCH | TRUSTED

    private static final class VirtualDisplaySlot {
        final VirtualDisplay display;
        final ImageReader reader;
        final int width;
        final int height;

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
    private final AtomicLong uiVersion = new AtomicLong(1L);
    private final Object changeLock = new Object();
    private final Map<Integer, VirtualDisplaySlot> virtualDisplays = new HashMap<>();
    private volatile String lastPackage = "";
    private volatile String lastClass = "";

    private Main(UiAutomation ui, HandlerThread thread) {
        this.ui = ui;
        this.thread = thread;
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
        Main driver = null;
        try {
            driver = connectUiAutomation();
            driver.serve(port, token);
        } catch (Throwable t) {
            System.err.println("mesa-driver fatal: " + t.getClass().getSimpleName() + ": " + t.getMessage());
            System.exit(1);
        } finally {
            if (driver != null) {
                driver.shutdown();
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
        try {
            Method connectFlags = UiAutomation.class.getDeclaredMethod("connect", int.class);
            connectFlags.setAccessible(true);
            connectFlags.invoke(ui, FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES);
        } catch (Throwable ignored) {
            Method connect = UiAutomation.class.getDeclaredMethod("connect");
            connect.setAccessible(true);
            connect.invoke(ui);
        }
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
        ui.setOnAccessibilityEventListener(driver::onAccessibilityEvent);
        return driver;
    }

    private void onAccessibilityEvent(AccessibilityEvent event) {
        if (event == null) {
            return;
        }
        int type = event.getEventType();
        if (type == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED
                || type == AccessibilityEvent.TYPE_WINDOW_CONTENT_CHANGED
                || type == AccessibilityEvent.TYPE_VIEW_SCROLLED
                || type == AccessibilityEvent.TYPE_WINDOWS_CHANGED) {
            if (type == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
                CharSequence pkg = event.getPackageName();
                CharSequence cls = event.getClassName();
                if (pkg != null && pkg.length() > 0) {
                    lastPackage = pkg.toString();
                }
                if (cls != null && cls.length() > 0) {
                    lastClass = cls.toString();
                }
            }
            uiVersion.incrementAndGet();
            synchronized (changeLock) {
                changeLock.notifyAll();
            }
        }
    }

    private void serve(int port, String token) throws Exception {
        try (Socket socket = new Socket(InetAddress.getByName("127.0.0.1"), port)) {
            socket.setTcpNoDelay(true);
            BufferedInputStream in = new BufferedInputStream(socket.getInputStream());
            DataOutputStream out = new DataOutputStream(new BufferedOutputStream(socket.getOutputStream()));
            writeLine(out, token);
            while (true) {
                String line = readLine(in);
                if (line == null) {
                    break;
                }
                line = line.trim();
                if (line.isEmpty()) {
                    continue;
                }
                String[] parts = line.split(" ");
                String cmd = parts[0];
                if ("QUIT".equals(cmd)) {
                    writeLine(out, "OK");
                    break;
                }
                try {
                    handleCommand(cmd, parts, out);
                } catch (Throwable t) {
                    String msg = t.getMessage() != null ? t.getMessage() : t.getClass().getSimpleName();
                    writeLine(out, "ERR " + msg.replace('\n', ' ').replace('\r', ' '));
                }
            }
        }
    }

    private void handleCommand(String cmd, String[] parts, DataOutputStream out) throws Exception {
        switch (cmd) {
            case "PING":
                writeLine(out, "PONG " + uiVersion.get());
                break;
            case "TREE": {
                int displayId = parts.length >= 2 ? Integer.parseInt(parts[1]) : 0;
                writeLine(out, "TREE " + dumpTreeJson(displayId));
                break;
            }
            case "WAIT_CHANGE": {
                long after = parts.length >= 2 ? Long.parseLong(parts[1]) : 0L;
                long timeoutMs = parts.length >= 3 ? Long.parseLong(parts[2]) : 500L;
                long current = waitForChange(after, Math.max(10L, Math.min(timeoutMs, 10_000L)));
                if (current > after) {
                    writeLine(out, "CHANGED " + current);
                } else {
                    writeLine(out, "TIMEOUT " + current);
                }
                break;
            }
            case "TAP": {
                float x = Float.parseFloat(parts[1]);
                float y = Float.parseFloat(parts[2]);
                int displayId = parts.length >= 4 ? Integer.parseInt(parts[3]) : 0;
                injectTap(x, y, displayId);
                writeLine(out, "OK " + uiVersion.get());
                break;
            }
            case "DOUBLE_TAP": {
                float x = Float.parseFloat(parts[1]);
                float y = Float.parseFloat(parts[2]);
                int displayId = parts.length >= 4 ? Integer.parseInt(parts[3]) : 0;
                injectTap(x, y, displayId);
                SystemClock.sleep(55);
                injectTap(x, y, displayId);
                writeLine(out, "OK " + uiVersion.get());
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
                writeLine(out, "OK " + uiVersion.get());
                break;
            }
            case "KEY": {
                int keyCode = Integer.parseInt(parts[1]);
                int displayId = parts.length >= 3 ? Integer.parseInt(parts[2]) : 0;
                injectKey(keyCode, displayId);
                writeLine(out, "OK " + uiVersion.get());
                break;
            }
            case "SET_TEXT": {
                String b64 = parts.length >= 2 ? parts[1] : "";
                int displayId = parts.length >= 3 ? Integer.parseInt(parts[2]) : 0;
                byte[] raw = Base64.decode(b64, Base64.DEFAULT);
                String text = new String(raw, StandardCharsets.UTF_8);
                boolean ok = injectUnicodeText(text, displayId);
                if (ok) {
                    writeLine(out, "OK " + uiVersion.get());
                } else {
                    writeLine(out, "ERR no focused text input accepted text");
                }
                break;
            }
            case "FRAME": {
                long after = parts.length >= 2 ? Long.parseLong(parts[1]) : 0L;
                int maxEdge = parts.length >= 3 ? Integer.parseInt(parts[2]) : 1280;
                int quality = parts.length >= 4 ? Integer.parseInt(parts[3]) : 75;
                int displayId = parts.length >= 5 ? Integer.parseInt(parts[4]) : 0;
                sendFrame(after, maxEdge, quality, displayId, out);
                break;
            }
            case "APP_FUNCTIONS":
                writeLine(out, "APP_FUNCTIONS " + queryAppFunctionsJson());
                break;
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
                writeLine(out, "OK " + uiVersion.get());
                break;
            }
            default:
                writeLine(out, "ERR unknown command " + cmd);
                break;
        }
    }

    private long waitForChange(long afterVersion, long timeoutMs) {
        long current = uiVersion.get();
        if (current > afterVersion) {
            return current;
        }
        long deadline = SystemClock.uptimeMillis() + timeoutMs;
        synchronized (changeLock) {
            while ((current = uiVersion.get()) <= afterVersion) {
                long remaining = deadline - SystemClock.uptimeMillis();
                if (remaining <= 0) {
                    break;
                }
                try {
                    changeLock.wait(remaining);
                } catch (InterruptedException ignored) {
                    break;
                }
            }
        }
        return uiVersion.get();
    }

    private String dumpTreeJson(int displayId) throws Exception {
        List<AccessibilityNodeInfo> roots = new ArrayList<>();
        String pkg = "";
        int maxW = 0;
        int maxH = 0;
        try {
            List<AccessibilityWindowInfo> windows = ui.getWindows();
            if (windows != null && !windows.isEmpty()) {
                for (AccessibilityWindowInfo win : windows) {
                    if (win == null) {
                        continue;
                    }
                    if (Build.VERSION.SDK_INT >= 30 && win.getDisplayId() != displayId) {
                        continue;
                    }
                    AccessibilityNodeInfo root = win.getRoot();
                    if (root != null) {
                        if (pkg.isEmpty() && win.isActive() && root.getPackageName() != null) {
                            pkg = root.getPackageName().toString();
                        }
                        Rect wb = new Rect();
                        win.getBoundsInScreen(wb);
                        if (wb.right > maxW) {
                            maxW = wb.right;
                        }
                        if (wb.bottom > maxH) {
                            maxH = wb.bottom;
                        }
                        roots.add(root);
                    }
                }
            }
        } catch (Throwable ignored) {
            // Fall through to getRootInActiveWindow.
        }
        if (roots.isEmpty()) {
            AccessibilityNodeInfo active = ui.getRootInActiveWindow();
            if (active != null) {
                if (active.getPackageName() != null) {
                    pkg = active.getPackageName().toString();
                }
                Rect rb = new Rect();
                active.getBoundsInScreen(rb);
                maxW = Math.max(maxW, rb.right);
                maxH = Math.max(maxH, rb.bottom);
                roots.add(active);
            }
        }
        if (pkg.isEmpty()) {
            pkg = lastPackage;
        }
        String activity = pkg;
        if (!pkg.isEmpty() && !lastClass.isEmpty() && pkg.equals(lastPackage)) {
            activity = pkg + "/" + lastClass;
        }
        JSONArray nodes = new JSONArray();
        Rect bounds = new Rect();
        for (AccessibilityNodeInfo root : roots) {
            collectNodes(root, bounds, nodes);
        }
        JSONObject payload = new JSONObject();
        payload.put("v", uiVersion.get());
        payload.put("pkg", pkg);
        payload.put("act", activity);
        payload.put("w", maxW);
        payload.put("h", maxH);
        payload.put("nodes", nodes);
        return payload.toString();
    }

    private void collectNodes(AccessibilityNodeInfo node, Rect bounds, JSONArray out) throws Exception {
        if (node == null || out.length() >= MAX_NODES) {
            return;
        }
        if (!node.isVisibleToUser()) {
            return;
        }
        node.getBoundsInScreen(bounds);
        boolean validBounds = bounds.right > bounds.left && bounds.bottom > bounds.top;
        String text = seqToString(node.getText());
        String desc = seqToString(node.getContentDescription());
        String resId = node.getViewIdResourceName() != null ? node.getViewIdResourceName() : "";
        String cls = seqToString(node.getClassName());
        boolean clickable = node.isClickable();
        boolean longClickable = node.isLongClickable();
        boolean scrollable = node.isScrollable();
        boolean focusable = node.isFocusable();
        boolean focused = node.isFocused();
        boolean editable = node.isEditable();
        boolean interesting = clickable || longClickable || scrollable || editable || focused
                || !text.isEmpty() || !desc.isEmpty();
        if (validBounds && interesting) {
            JSONObject obj = new JSONObject();
            if (!text.isEmpty()) {
                obj.put("t", text);
            }
            if (!desc.isEmpty()) {
                obj.put("d", desc);
            }
            if (!resId.isEmpty()) {
                obj.put("r", resId);
            }
            if (!cls.isEmpty()) {
                obj.put("c", cls);
            }
            JSONArray rect = new JSONArray();
            rect.put(bounds.left);
            rect.put(bounds.top);
            rect.put(bounds.right);
            rect.put(bounds.bottom);
            obj.put("b", rect);
            if (clickable) {
                obj.put("cl", true);
            }
            if (longClickable) {
                obj.put("lc", true);
            }
            if (scrollable) {
                obj.put("sc", true);
            }
            if (focusable || editable) {
                obj.put("fo", true);
            }
            obj.put("en", node.isEnabled());
            if (node.isChecked()) {
                obj.put("ch", true);
            }
            if (focused) {
                obj.put("fc", true);
            }
            if (node.isPassword()) {
                obj.put("pw", true);
            }
            out.put(obj);
        }
        int childCount = node.getChildCount();
        for (int i = 0; i < childCount && out.length() < MAX_NODES; i++) {
            AccessibilityNodeInfo child = node.getChild(i);
            if (child != null) {
                collectNodes(child, bounds, out);
            }
        }
    }

    private void injectTap(float x, float y, int displayId) {
        long downTime = SystemClock.uptimeMillis();
        MotionEvent down = MotionEvent.obtain(downTime, downTime, MotionEvent.ACTION_DOWN, x, y, 0);
        down.setSource(InputDevice.SOURCE_TOUCHSCREEN);
        injectEvent(down, displayId);
        down.recycle();
        SystemClock.sleep(16);
        long upTime = SystemClock.uptimeMillis();
        MotionEvent up = MotionEvent.obtain(downTime, upTime, MotionEvent.ACTION_UP, x, y, 0);
        up.setSource(InputDevice.SOURCE_TOUCHSCREEN);
        injectEvent(up, displayId);
        up.recycle();
    }

    private void injectSwipe(float x1, float y1, float x2, float y2, int durationMs, int displayId) {
        long downTime = SystemClock.uptimeMillis();
        MotionEvent down = MotionEvent.obtain(downTime, downTime, MotionEvent.ACTION_DOWN, x1, y1, 0);
        down.setSource(InputDevice.SOURCE_TOUCHSCREEN);
        injectEvent(down, displayId);
        down.recycle();

        int steps = Math.max(2, Math.min(60, durationMs / 12));
        long stepMs = Math.max(5L, durationMs / steps);
        for (int i = 1; i < steps; i++) {
            SystemClock.sleep(stepMs);
            float t = (float) i / (float) steps;
            float cx = x1 + (x2 - x1) * t;
            float cy = y1 + (y2 - y1) * t;
            MotionEvent move = MotionEvent.obtain(
                    downTime, SystemClock.uptimeMillis(), MotionEvent.ACTION_MOVE, cx, cy, 0);
            move.setSource(InputDevice.SOURCE_TOUCHSCREEN);
            injectEvent(move, displayId);
            move.recycle();
        }
        SystemClock.sleep(stepMs);
        MotionEvent up = MotionEvent.obtain(
                downTime, SystemClock.uptimeMillis(), MotionEvent.ACTION_UP, x2, y2, 0);
        up.setSource(InputDevice.SOURCE_TOUCHSCREEN);
        injectEvent(up, displayId);
        up.recycle();
    }

    private void injectKey(int keyCode, int displayId) {
        long now = SystemClock.uptimeMillis();
        KeyEvent down = new KeyEvent(now, now, KeyEvent.ACTION_DOWN, keyCode, 0);
        KeyEvent up = new KeyEvent(now, now + 10, KeyEvent.ACTION_UP, keyCode, 0);
        injectEvent(down, displayId);
        injectEvent(up, displayId);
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
        ui.injectInputEvent(event, false);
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

    private boolean injectUnicodeText(String text, int displayId) {
        // 1. Fast path: direct ACTION_SET_TEXT on focused editable node (~5 ms,
        // full Unicode Kurdish/Arabic/emoji, zero clipboard churn).
        AccessibilityNodeInfo target = findFocusedEditable(displayId);
        if (target != null) {
            Bundle args = new Bundle();
            args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text);
            if (target.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)) {
                return true;
            }
        }
        // 2. Fallback: silent IClipboard set + KEYCODE_PASTE (279).
        if (setPrimaryClip(text)) {
            SystemClock.sleep(15);
            injectKey(KeyEvent.KEYCODE_PASTE, displayId);
            return true;
        }
        return false;
    }

    private AccessibilityNodeInfo findFocusedEditable(int displayId) {
        try {
            AccessibilityNodeInfo root = null;
            if (displayId != 0 && Build.VERSION.SDK_INT >= 30) {
                List<AccessibilityWindowInfo> windows = ui.getWindows();
                if (windows != null) {
                    for (AccessibilityWindowInfo win : windows) {
                        if (win != null && win.getDisplayId() == displayId && win.getRoot() != null) {
                            AccessibilityNodeInfo focused = win.getRoot().findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
                            if (focused != null && focused.isEditable()) {
                                return focused;
                            }
                            root = win.getRoot();
                        }
                    }
                }
            } else {
                root = ui.getRootInActiveWindow();
                if (root != null) {
                    AccessibilityNodeInfo focused = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
                    if (focused != null && focused.isEditable()) {
                        return focused;
                    }
                }
            }
            if (root != null) {
                return searchEditable(root);
            }
        } catch (Throwable ignored) {
            // Fall through to clipboard fallback.
        }
        return null;
    }

    private AccessibilityNodeInfo searchEditable(AccessibilityNodeInfo node) {
        if (node == null || !node.isVisibleToUser()) {
            return null;
        }
        if (node.isEditable() && node.isFocused()) {
            return node;
        }
        int count = node.getChildCount();
        for (int i = 0; i < count; i++) {
            AccessibilityNodeInfo found = searchEditable(node.getChild(i));
            if (found != null) {
                return found;
            }
        }
        return null;
    }

    private static boolean setPrimaryClip(String text) {
        try {
            Class<?> sm = Class.forName("android.os.ServiceManager");
            IBinder binder = (IBinder) sm.getMethod("getService", String.class).invoke(null, "clipboard");
            if (binder == null) {
                return false;
            }
            Class<?> stub = Class.forName("android.content.IClipboard$Stub");
            Object clipboard = stub.getMethod("asInterface", IBinder.class).invoke(null, binder);
            if (clipboard == null) {
                return false;
            }
            ClipData clip = ClipData.newPlainText("mesa", text);
            for (Method m : clipboard.getClass().getMethods()) {
                if (!"setPrimaryClip".equals(m.getName())) {
                    continue;
                }
                Class<?>[] params = m.getParameterTypes();
                try {
                    if (params.length == 2) {
                        m.invoke(clipboard, clip, "com.android.shell");
                        return true;
                    } else if (params.length == 3 && params[2] == int.class) {
                        m.invoke(clipboard, clip, "com.android.shell", 0);
                        return true;
                    } else if (params.length == 4) {
                        m.invoke(clipboard, clip, "com.android.shell", null, 0);
                        return true;
                    } else if (params.length == 5) {
                        m.invoke(clipboard, clip, "com.android.shell", null, 0, 0);
                        return true;
                    }
                } catch (Throwable ignored) {
                    // Try next overload.
                }
            }
        } catch (Throwable ignored) {
            return false;
        }
        return false;
    }

    private void sendFrame(long afterVersion, int maxEdge, int quality, int displayId, DataOutputStream out)
            throws Exception {
        long v = uiVersion.get();
        if (afterVersion > 0 && v == afterVersion) {
            writeLine(out, "UNCHANGED " + v);
            return;
        }
        Bitmap bmp = displayId == 0 ? ui.takeScreenshot() : captureVirtualDisplayBitmap(displayId);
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
            String header = "FRAME " + v + " " + scaled.getWidth() + " " + scaled.getHeight() + " " + bytes.length + "\n";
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
            vd = createVirtualDisplayViaGlobal(width, height, dpi, reader.getSurface());
            if (vd == null || vd.getDisplay() == null) {
                throw new IllegalStateException("virtual display unavailable on this device");
            }
            int displayId = vd.getDisplay().getDisplayId();
            if (displayId <= 0) {
                vd.release();
                throw new IllegalStateException("invalid virtual display id " + displayId);
            }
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

    private static VirtualDisplay createVirtualDisplayViaGlobal(
            int width, int height, int dpi, Surface surface) throws Exception {
        Class<?> builderCls = Class.forName("android.hardware.display.VirtualDisplayConfig$Builder");
        Object builder = builderCls
                .getConstructor(String.class, int.class, int.class, int.class)
                .newInstance("mesa-bg", width, height, dpi);
        builderCls.getMethod("setSurface", Surface.class).invoke(builder, surface);
        builderCls.getMethod("setFlags", int.class).invoke(builder, VD_FLAGS);
        Object config = builderCls.getMethod("build").invoke(builder);

        Class<?> dmgCls = Class.forName("android.hardware.display.DisplayManagerGlobal");
        Object dmg = dmgCls.getMethod("getInstance").invoke(null);
        if (dmg == null) {
            return null;
        }
        Object sysCtx = getSystemContext();
        Executor directExec = Runnable::run;
        for (Method m : dmgCls.getMethods()) {
            if (!"createVirtualDisplay".equals(m.getName())) {
                continue;
            }
            Class<?>[] params = m.getParameterTypes();
            if (params.length == 5
                    && params[2].isAssignableFrom(config.getClass())) {
                try {
                    Object res = m.invoke(dmg, sysCtx, null, config, null, directExec);
                    if (res instanceof VirtualDisplay) {
                        return (VirtualDisplay) res;
                    }
                } catch (Throwable ignored) {
                    // Try next overload.
                }
            } else if (params.length == 6
                    && params[2].isAssignableFrom(config.getClass())) {
                try {
                    Object res = m.invoke(dmg, sysCtx, null, config, null, directExec, sysCtx);
                    if (res instanceof VirtualDisplay) {
                        return (VirtualDisplay) res;
                    }
                } catch (Throwable ignored) {
                    // Try next overload.
                }
            }
        }
        return null;
    }

    private static Object getSystemContext() {
        try {
            Class<?> atCls = Class.forName("android.app.ActivityThread");
            Object thread = atCls.getMethod("currentActivityThread").invoke(null);
            if (thread == null) {
                if (Looper.getMainLooper() == null) {
                    Looper.prepareMainLooper();
                }
                thread = atCls.getMethod("systemMain").invoke(null);
            }
            if (thread != null) {
                return atCls.getMethod("getSystemContext").invoke(thread);
            }
        } catch (Throwable ignored) {
            // Fall back to null context if ActivityThread is restricted.
        }
        return null;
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
                return null;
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
            if (paddedWidth == slot.width) {
                return raw;
            }
            Bitmap cropped = Bitmap.createBitmap(raw, 0, 0, slot.width, slot.height);
            raw.recycle();
            return cropped;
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

    private static String queryAppFunctionsJson() {
        // Android 16+ AppFunctionManager discovery hook (graceful empty array on API < 36).
        if (Build.VERSION.SDK_INT < 36) {
            return "[]";
        }
        try {
            Class<?> sm = Class.forName("android.os.ServiceManager");
            Object svc = sm.getMethod("getService", String.class).invoke(null, "app_function");
            if (svc == null) {
                return "[]";
            }
            JSONArray arr = new JSONArray();
            arr.put("app_function_service_available");
            return arr.toString();
        } catch (Throwable ignored) {
            return "[]";
        }
    }

    private void shutdown() {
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

    private static String seqToString(CharSequence cs) {
        return cs == null ? "" : cs.toString().trim();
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
