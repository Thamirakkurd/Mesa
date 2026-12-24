package com.thamir.mesa.driver;

import android.accessibilityservice.AccessibilityServiceInfo;
import android.app.UiAutomation;
import android.content.Context;
import android.hardware.display.VirtualDisplay;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.SystemClock;
import android.view.Surface;
import java.lang.reflect.Constructor;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.util.concurrent.Executor;
import java.util.concurrent.FutureTask;
import java.util.concurrent.TimeUnit;

public final class Lab {
    // PUBLIC | OWN_CONTENT_ONLY | SUPPORTS_TOUCH | DESTROY_CONTENT_ON_REMOVAL | TRUSTED
    static int FLAGS = 1 | 8 | 64 | 256 | 1024;
    private static final long CONNECT_TIMEOUT_MS = 5000;
    private static final int FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES = 1;

    public static void main(String[] args) {
        Looper.prepareMainLooper();
        new Thread(() -> {
            try {
                if (args[0].equals("live")) { new LiveScreens().announce(args[1]); }
                else { new Walk(connectUi(), args[1], args[2], Integer.parseInt(args[3])).run(); System.exit(0); }
            } catch (Throwable err) { err.printStackTrace(); System.exit(1); }
        }).start();
        Looper.loop();
    }

    static VirtualDisplay createDisplay(int w, int h, int dpi, Surface surface) throws Exception {
        VirtualDisplay made = createVirtualDisplayViaGlobal(w, h, dpi, surface);
        if (made == null || made.getDisplay() == null) throw new IllegalStateException("no screen");
        return made;
    }

    private static UiAutomation connectUi() throws Exception {
        HandlerThread thread = new HandlerThread("ui"); thread.start();
        Object conn = Class.forName("android.app.UiAutomationConnection").getDeclaredConstructor().newInstance();
        Constructor<UiAutomation> make = UiAutomation.class.getDeclaredConstructor(Looper.class, Class.forName("android.app.IUiAutomationConnection"));
        make.setAccessible(true);
        UiAutomation ui = make.newInstance(thread.getLooper(), conn);
        connect(ui);
        AccessibilityServiceInfo info = ui.getServiceInfo();
        info.flags |= AccessibilityServiceInfo.FLAG_RETRIEVE_INTERACTIVE_WINDOWS | AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS;
        ui.setServiceInfo(info);
        return ui;
    }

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

    private static VirtualDisplay createVirtualDisplayViaGlobal(
            int width, int height, int dpi, Surface surface) throws Exception {
        Class<?> builderCls = Class.forName("android.hardware.display.VirtualDisplayConfig$Builder");
        Object builder = builderCls
                .getConstructor(String.class, int.class, int.class, int.class)
                .newInstance("mesa-live", width, height, dpi);
        builderCls.getMethod("setSurface", Surface.class).invoke(builder, surface);
        builderCls.getMethod("setFlags", int.class).invoke(builder, FLAGS);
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

}
