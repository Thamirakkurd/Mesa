package com.thamir.mesa.driver;

import android.content.AttributionSource;
import android.hardware.display.VirtualDisplay;
import android.os.Binder;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Parcel;
import android.os.RemoteException;
import android.view.InputEvent;
import android.view.MotionEvent;
import android.view.Surface;
import java.lang.reflect.Method;
import java.util.HashMap;
import java.util.Map;

/** Screens for real apps, whose pictures go straight into Mesa's own window. */
final class LiveScreens extends Binder {
    private static final String NAME = "com.thamir.mesa.live";
    private static final int SHOW = 1, TOUCH = 2, DETACH = 3;
    private final Map<Integer, VirtualDisplay> screens = new HashMap<>();
    private Method inject;
    private Object input;
    private Method setDisplay;

    @Override
    protected boolean onTransact(int code, Parcel data, Parcel reply, int flags) throws RemoteException {
        if (code < SHOW || code > DETACH) return super.onTransact(code, data, reply, flags);
        data.enforceInterface(NAME);
        int id = data.readInt();
        try {
            switch (code) {
                case SHOW: {
                    Surface surface = Surface.CREATOR.createFromParcel(data);
                    int wide = data.readInt(), high = data.readInt(), dpi = data.readInt();
                    String app = data.readString();
                    long old = Binder.clearCallingIdentity();
                    try { id = show(id, surface, wide, high, dpi, app); } finally { Binder.restoreCallingIdentity(old); }
                    reply.writeNoException();
                    reply.writeInt(id);
                    break;
                }
                case TOUCH: {
                    MotionEvent event = MotionEvent.CREATOR.createFromParcel(data);
                    long old = Binder.clearCallingIdentity();
                    try { touch(event, id); } finally { Binder.restoreCallingIdentity(old); }
                    break;
                }
                case DETACH: {
                    VirtualDisplay screen = screens.get(id);
                    if (screen != null) screen.setSurface(null);
                    break;
                }
            }
        } catch (Throwable err) {
            err.printStackTrace();
            if (code == SHOW) { reply.writeNoException(); reply.writeInt(0); }
        }
        return true;
    }

    private int show(int id, Surface surface, int wide, int high, int dpi, String app) throws Exception {
        VirtualDisplay screen = screens.get(id);
        if (screen != null) {
            screen.resize(wide, high, dpi);
            screen.setSurface(surface);
            return id;
        }
        screen = Lab.createDisplay(wide, high, dpi, surface);
        id = screen.getDisplay().getDisplayId();
        screens.put(id, screen);
        System.out.println("screen " + id + " " + wide + "x" + high);
        Process started = new ProcessBuilder("am", "start", "-W", "--display", String.valueOf(id), "-n", app).redirectErrorStream(true).start();
        new Thread(() -> { try { System.out.println(new String(started.getInputStream().readAllBytes())); } catch (Exception ignored) { } }).start();
        return id;
    }

    void touch(InputEvent event, int id) throws Exception {
        if (inject == null) {
            Class<?> type = Class.forName("android.hardware.input.InputManagerGlobal");
            input = type.getMethod("getInstance").invoke(null);
            inject = type.getMethod("injectInputEvent", InputEvent.class, int.class);
            setDisplay = InputEvent.class.getMethod("setDisplayId", int.class);
        }
        setDisplay.invoke(event, id);
        inject.invoke(input, event, 0);
    }

    /** Knock at Mesa's door. The shell may call providers that belong to no app of its own. */
    void announce(String authority) throws Exception {
        Object manager = Class.forName("android.app.ActivityManager").getMethod("getService").invoke(null);
        IBinder token = new Binder();
        Object holder = manager.getClass().getMethod("getContentProviderExternal", String.class, int.class, IBinder.class, String.class)
                .invoke(manager, authority, 0, token, "mesa");
        if (holder == null) throw new IllegalStateException("Mesa is not there");
        Object provider = holder.getClass().getField("provider").get(holder);
        Bundle extras = new Bundle();
        extras.putBinder("screens", this);
        AttributionSource from = new AttributionSource.Builder(android.os.Process.myUid()).setPackageName("com.android.shell").build();
        provider.getClass().getMethod("call", AttributionSource.class, String.class, String.class, String.class, Bundle.class)
                .invoke(provider, from, authority, "screens", null, extras);
        System.out.println("announced");
    }
}
