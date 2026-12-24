package com.thamir.mesa.driver;

import android.app.UiAutomation;
import android.content.AttributionSource;
import android.hardware.display.VirtualDisplay;
import android.os.Binder;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.os.SystemClock;
import android.util.Log;
import android.view.InputEvent;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.accessibility.AccessibilityNodeInfo;
import android.view.accessibility.AccessibilityWindowInfo;

import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.util.List;

/**
 * The screen on which the app of a project runs while the user sees it in Draft UI.
 *
 * <p>Android draws it straight into a surface of Mesa's window, and the user's touches come
 * back the same way, so neither goes through Rust. Mesa's window speaks with this object
 * through {@code LiveApp.kt}; what happens here is told through the provider {@code LiveLink}.
 */
final class LiveScreen extends Binder {
    /** What Mesa's window asks for. The same numbers stand in {@code LiveApp.kt}. */
    private static final String NAME = "com.thamir.mesa.live";
    private static final int SHOW = 1;
    private static final int TOUCH = 2;
    private static final int DETACH = 3;

    // PUBLIC | OWN_CONTENT_ONLY | SUPPORTS_TOUCH | DESTROY_CONTENT_ON_REMOVAL | TRUSTED
    private static final int FLAGS = 1 | 8 | 64 | 256 | 1024;
    static final String TAG = "mesa-live";
    /** An app without a window for so long has ended. Some start themselves again, which takes a while. */
    private static final long GONE_MS = 1_300;
    /** After the button to go back it is clear why there is none. */
    private static final long LEFT_MS = 400;
    private static final long BACK_MS = 3_000;
    private static final long LOOK_MS = 300;
    /** Longest wait for the first window of an app that has started. A slow phone takes its time. */
    private static final long START_MS = 20_000;
    private static final long START_LOOK_MS = 1_500;
    /** The windows are not all back at once when the screen is seen again. */
    private static final long AGAIN_MS = 3_000;
    private static final int CRASH_LINES = 40;

    /** What {@link Main} lends to this screen. */
    interface Hands {
        void inject(InputEvent event, int display);

        UiAutomation ui();
    }

    private final Hands hands;
    /** Everything that takes time happens here, one after the other. */
    private final Handler jobs;
    private Object provider;
    private String authority;
    private VirtualDisplay screen;
    private volatile int id;
    private volatile String component = "";
    private volatile Walk walk;
    /** Since when the app has no window, or 0. */
    private long emptySince;
    private boolean hadWindow;
    private long backAt;
    /** The time of day at which the app was started. */
    private long startedAt;
    private volatile boolean runs;
    /** The app has ended. Whoever shows this screen again wants it back. */
    private volatile boolean isOver;
    /** Since when Mesa shows the screen, or 0. Android takes the windows from one that is not seen. */
    private volatile long seenAt;

    LiveScreen(Hands hands) {
        this.hands = hands;
        HandlerThread thread = new HandlerThread("mesa-driver-live");
        thread.start();
        jobs = new Handler(thread.getLooper());
    }

    @Override
    protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) throws RemoteException {
        if (code < SHOW || code > DETACH) {
            return super.onTransact(code, data, reply, flags);
        }
        data.enforceInterface(NAME);
        // The shell does all this, not the app that asks for it.
        long caller = Binder.clearCallingIdentity();
        try {
            switch (code) {
                case SHOW: {
                    Surface surface = Surface.CREATOR.createFromParcel(data);
                    int shown = 0;
                    try {
                        shown = show(surface, data.readInt(), data.readInt(), data.readInt(), data.readString());
                    } catch (Throwable err) {
                        Log.w(TAG, "no screen for the app", err);
                        tell("failed", String.valueOf(err.getMessage()), 0);
                    }
                    reply.writeNoException();
                    reply.writeInt(shown);
                    break;
                }
                case TOUCH: {
                    MotionEvent event = MotionEvent.CREATOR.createFromParcel(data);
                    if (event.getActionMasked() == MotionEvent.ACTION_DOWN) {
                        // The user goes on alone.
                        stopWalk();
                    }
                    if (id != 0) {
                        hands.inject(event, id);
                    }
                    event.recycle();
                    break;
                }
                default: {
                    synchronized (this) {
                        seenAt = 0;
                        if (screen != null) {
                            screen.setSurface(null);
                        }
                    }
                }
            }
        } finally {
            Binder.restoreCallingIdentity(caller);
        }
        return true;
    }

    /** Show the app in this surface. It starts when it does not run yet. */
    private synchronized int show(Surface surface, int width, int height, int dpi, String app) throws Exception {
        if (screen != null && app.equals(component)) {
            screen.resize(width, height, dpi);
            screen.setSurface(surface);
            seenAt = SystemClock.uptimeMillis();
            if (isOver) {
                start();
            }
            return id;
        }
        end();
        VirtualDisplay made = Main.createDisplay("mesa-live", width, height, dpi, surface, FLAGS);
        if (made == null || made.getDisplay() == null) {
            throw new IllegalStateException("Android gave no screen");
        }
        screen = made;
        id = made.getDisplay().getDisplayId();
        keepKeyboardHere();
        component = app;
        seenAt = SystemClock.uptimeMillis();
        start();
        return id;
    }

    /**
     * Show the keyboard on this screen when somebody types into the app. Then the app makes room for
     * it by itself, as on a whole phone. Else it would come on the phone's own screen, over the app.
     */
    private void keepKeyboardHere() {
        try {
            Object windows = Main.service("window", "android.view.IWindowManager$Stub");
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                // 0 is WindowManager.DISPLAY_IME_POLICY_LOCAL.
                windows.getClass().getMethod("setDisplayImePolicy", int.class, int.class).invoke(windows, id, 0);
            } else {
                windows.getClass().getMethod("setShouldShowIme", int.class, boolean.class)
                        .invoke(windows, id, true);
            }
        } catch (Exception err) {
            Log.w(TAG, "the keyboard comes on the phone's own screen", err);
        }
    }

    /** Start the app, or start it again. */
    void start() {
        stopWalk();
        isOver = false;
        jobs.post(() -> {
            runs = false;
            if (id == 0) {
                return;
            }
            startedAt = System.currentTimeMillis();
            String problem = launch();
            if (problem == null) {
                runs = true;
                tell("shown", "", 0);
                jobs.removeCallbacks(look);
                jobs.postDelayed(look, LOOK_MS);
            } else {
                isOver = true;
                tell("failed", problem, 0);
            }
        });
    }

    /** @return what went wrong, or null */
    String launch() {
        int display = id;
        if (display == 0) {
            return "The screen is closed";
        }
        String said = run("am", "start", "-S", "-W", "--display", String.valueOf(display), "-n", component);
        emptySince = 0;
        hadWindow = false;
        backAt = 0;
        for (String line : said.split("\n")) {
            if (line.startsWith("Error") || line.contains("Exception")) {
                return line;
            }
        }
        return null;
    }

    /** Look now and then whether the app is still there. */
    private final Runnable look = new Runnable() {
        @Override
        public void run() {
            if (id == 0 || !runs) {
                return;
            }
            long now = SystemClock.uptimeMillis();
            boolean isSeen = seenAt != 0 && now - seenAt > AGAIN_MS;
            boolean isThere = isSeen && hasWindow();
            hadWindow |= isThere;
            if (isThere || !isSeen) {
                emptySince = 0;
            } else if (emptySince == 0) {
                emptySince = now;
            } else if (isGone(now)) {
                return;
            }
            jobs.postDelayed(this, hadWindow ? LOOK_MS : START_LOOK_MS);
        }
    };

    /** Whether the app without a window has ended. Then Mesa hears of it. */
    private boolean isGone(long now) {
        long limit = !hadWindow ? START_MS : now - backAt < BACK_MS ? LEFT_MS : GONE_MS;
        boolean isLate = now - emptySince > limit;
        if (hadWindow && !isLate) {
            return false;
        }
        String crash = crash();
        if (!isLate && crash.isEmpty()) {
            return false;
        }
        runs = false;
        isOver = true;
        // Without a crash, the user has left it with the button to go back.
        tell(hadWindow && crash.isEmpty() ? "left" : "ended", crash, 0);
        return true;
    }

    /** Android also lists a window that has just gone, but such a one has no content any more. */
    boolean hasWindow() {
        return Build.VERSION.SDK_INT < Build.VERSION_CODES.R || root() != null;
    }

    /** What Android wrote down when the app crashed since it was started, or nothing. */
    private String crash() {
        String name = component.split("/")[0];
        String since = startedAt / 1000 + ".000";
        String[] all = run("logcat", "-b", "crash", "-d", "-v", "raw", "-T", since).split("\n");
        int from = -1;
        for (int i = 0; i < all.length; i++) {
            // The second one is written when a part in C or C++ crashes.
            if (all[i].startsWith("Process: " + name) || all[i].contains(">>> " + name)) {
                from = i + 1;
            }
        }
        StringBuilder said = new StringBuilder();
        for (int i = from; from > 0 && i < Math.min(all.length, from + CRASH_LINES); i++) {
            said.append(all[i]).append('\n');
        }
        return said.toString();
    }

    /** The phone's button to go back. */
    void back() {
        stopWalk();
        jobs.post(() -> {
            backAt = SystemClock.uptimeMillis();
            pressBack();
        });
    }

    void pressBack() {
        long now = SystemClock.uptimeMillis();
        hands.inject(new KeyEvent(now, now, KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_BACK, 0), id);
        hands.inject(new KeyEvent(now, now, KeyEvent.ACTION_UP, KeyEvent.KEYCODE_BACK, 0), id);
    }

    /** Go through all pages and tell each. */
    void walk(int seconds) {
        stopWalk();
        Walk next = new Walk(this, hands.ui(), component.split("/")[0], seconds);
        walk = next;
        jobs.post(() -> {
            next.run();
            tell("walked", "", 0);
        });
    }

    void stopWalk() {
        Walk now = walk;
        if (now != null) {
            now.stop();
        }
    }

    /** Go to a page that the walk has found. */
    void open(int page) {
        stopWalk();
        Walk now = walk;
        if (now != null) {
            jobs.post(() -> now.open(page));
        }
    }

    /** The words that can be read on the app's page now. */
    String words() {
        return Walk.words(root());
    }

    /** Close the app and its screen. */
    synchronized void end() {
        stopWalk();
        walk = null;
        runs = false;
        id = 0;
        if (screen != null) {
            screen.release();
            screen = null;
            String app = component.split("/")[0];
            // Whoever closes it does not wait for that.
            jobs.post(() -> run("am", "force-stop", app));
        }
        component = "";
    }

    /** The page of the app, or null when there is none. */
    AccessibilityNodeInfo root() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R || id == 0) {
            return null;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            hands.ui().clearCache();
        }
        List<AccessibilityWindowInfo> windows = hands.ui().getWindowsOnAllDisplays().get(id);
        if (windows == null) {
            return null;
        }
        for (AccessibilityWindowInfo window : windows) {
            AccessibilityNodeInfo root = window.getType() == AccessibilityWindowInfo.TYPE_APPLICATION
                    ? window.getRoot() : null;
            if (root != null) {
                return root;
            }
        }
        return null;
    }

    private static String run(String... words) {
        try {
            Process made = new ProcessBuilder(words).redirectErrorStream(true).start();
            ByteArrayOutputStream said = new ByteArrayOutputStream();
            try (InputStream from = made.getInputStream()) {
                byte[] part = new byte[8 * 1024];
                for (int length = from.read(part); length >= 0; length = from.read(part)) {
                    said.write(part, 0, length);
                }
            }
            return said.toString(StandardCharsets.UTF_8.name());
        } catch (Exception err) {
            return "Error: " + err.getMessage();
        }
    }

    /**
     * Give Mesa's window this object. Mesa's provider only lets the shell in, and the shell may
     * call providers without being an app.
     */
    void announce(String authority) throws Exception {
        Object manager = Class.forName("android.app.ActivityManager").getMethod("getService").invoke(null);
        Object holder = manager.getClass()
                .getMethod("getContentProviderExternal", String.class, int.class, IBinder.class, String.class)
                .invoke(manager, authority, 0, new Binder(), "mesa");
        if (holder == null) {
            throw new IllegalStateException("Mesa's window is not there");
        }
        this.provider = holder.getClass().getField("provider").get(holder);
        this.authority = authority;
        Bundle own = new Bundle();
        own.putBinder("screen", this);
        call("screen", own);
    }

    /** Tell Mesa's window that something has happened. It has taken note when this returns. */
    void tell(String what, String text, int number) {
        Bundle about = new Bundle();
        about.putString("text", text);
        about.putInt("number", number);
        try {
            call(what, about);
        } catch (Exception err) {
            Log.w(TAG, "Mesa was not told: " + what, err);
        }
    }

    /** The words before `authority` differ between the versions of Android. */
    private void call(String what, Bundle about) throws Exception {
        for (Method method : provider.getClass().getMethods()) {
            Class<?>[] types = method.getParameterTypes();
            if (!"call".equals(method.getName()) || types.length < 5) {
                continue;
            }
            Object[] words = new Object[types.length];
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && types[0] == AttributionSource.class) {
                words[0] = new AttributionSource.Builder(android.os.Process.myUid())
                        .setPackageName("com.android.shell").build();
            } else {
                words[0] = "com.android.shell";
            }
            words[types.length - 4] = authority;
            words[types.length - 3] = what;
            words[types.length - 1] = about;
            method.invoke(provider, words);
            return;
        }
        throw new NoSuchMethodException("call");
    }
}
