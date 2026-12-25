import android.content.Context;
import android.graphics.PixelFormat;
import android.hardware.display.DisplayManager;
import android.hardware.display.VirtualDisplay;
import android.media.ImageReader;
import android.os.*;
import android.view.*;
import java.io.*;
import java.lang.reflect.*;
import java.util.concurrent.Executor;
public class Hold {
    static Context shell; static int display; static View far, near; static VirtualDisplay vd; static ImageReader reader;
    static void say(String s) { System.out.println(s); System.out.flush(); }
    static View window(int id, int flags) throws Exception {
        Display d = shell.getSystemService(DisplayManager.class).getDisplay(id);
        Context c = shell.createDisplayContext(d).createWindowContext(WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY, null);
        WindowManager.LayoutParams p = new WindowManager.LayoutParams(1, 1, WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            flags | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE | WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL | WindowManager.LayoutParams.FLAG_ALT_FOCUSABLE_IM, PixelFormat.TRANSLUCENT);
        p.setTitle("mesa-hold"); View v = new View(c); c.getSystemService(WindowManager.class).addView(v, p); return v;
    }
    static void drop(View v) { v.getContext().getSystemService(WindowManager.class).removeViewImmediate(v); }
    static void service(String name, String stub, String method, Class<?>[] types, Object... args) throws Exception {
        IBinder b = (IBinder) Class.forName("android.os.ServiceManager").getMethod("getService", String.class).invoke(null, name);
        Object s = Class.forName(stub + "$Stub").getMethod("asInterface", IBinder.class).invoke(null, b);
        Class.forName(stub).getMethod(method, types).invoke(s, args);
    }
    static void run(String[] f) throws Exception {
        switch (f[0]) {
            case "open": {
                reader = ImageReader.newInstance(1080, 2400, PixelFormat.RGBA_8888, 2); reader.setOnImageAvailableListener(r -> { android.media.Image i = r.acquireLatestImage(); if (i != null) i.close(); }, new Handler(Looper.getMainLooper()));
                Class<?> bc = Class.forName("android.hardware.display.VirtualDisplayConfig$Builder");
                Object b = bc.getConstructor(String.class, int.class, int.class, int.class).newInstance("hold", 1080, 2400, 320);
                bc.getMethod("setSurface", Surface.class).invoke(b, reader.getSurface()); bc.getMethod("setFlags", int.class).invoke(b, 1 | 8 | 64 | 256 | 1024 | (1 << 13) | (1 << 14) | (f.length > 1 ? 1 << 16 : 0));
                Object config = bc.getMethod("build").invoke(b); Object g = Class.forName("android.hardware.display.DisplayManagerGlobal").getMethod("getInstance").invoke(null);
                for (Method m : g.getClass().getMethods()) if (m.getName().equals("createVirtualDisplay")) { Class<?>[] p = m.getParameterTypes(); if (p.length < 5 || !p[2].isInstance(config)) continue; Executor e = Runnable::run;
                    vd = (VirtualDisplay) (p.length == 5 ? m.invoke(g, shell, null, config, null, e) : m.invoke(g, shell, null, config, null, e, shell)); break; }
                display = vd.getDisplay().getDisplayId(); say("DISPLAY " + display); break; }
            case "policy": service("window", "android.view.IWindowManager", "setDisplayImePolicy", new Class<?>[] {int.class, int.class}, display, Integer.parseInt(f[1])); break;
            case "far": if (far == null) far = window(display, 0); break;
            case "nofar": if (far != null) drop(far); far = null; break;
            case "near": near = window(0, 0); break;
            case "nonear": if (near != null) drop(near); near = null; break;
            case "flash": { View v = window(0, 0); new Handler(Looper.getMainLooper()).postDelayed(() -> { drop(v); say("flashed"); }, f.length > 1 ? Long.parseLong(f[1]) : 60); break; }
            case "close": vd.release(); break;
            case "end": System.exit(0);
        }
        say("DID " + String.join(" ", f));
    }
    public static void main(String[] a) throws Exception {
        Looper.prepareMainLooper();
        Object t = Class.forName("android.app.ActivityThread").getMethod("systemMain").invoke(null);
        shell = ((Context) t.getClass().getMethod("getSystemContext").invoke(t)).createPackageContext("com.android.shell", 0);
        try { Class<?> m = Class.forName("com.android.internal.os.ApplicationSharedMemory"); m.getMethod("setInstance", m).invoke(null, m.getMethod("create").invoke(null)); } catch (Throwable e) { say("no memory " + e + " " + e.getCause()); }
        Handler h = new Handler(Looper.getMainLooper());
        new Thread(() -> { try { BufferedReader in = new BufferedReader(new InputStreamReader(System.in)); String line; while ((line = in.readLine()) != null) { String[] f = line.trim().split(" "); h.post(() -> { try { run(f); } catch (Throwable e) { Throwable c = e.getCause() == null ? e : e.getCause(); say("ERR " + String.join(" ", f) + " " + c); } }); } } catch (IOException e) { say("ERR " + e); } }).start();
        say("READY"); Looper.loop();
    }
}
