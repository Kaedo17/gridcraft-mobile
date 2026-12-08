package ai.storyteller.gridcraft;

import android.app.NativeActivity;
import android.view.KeyEvent;

/**
 * GridCraft's Android activity: Back dismisses, it does not leave the spreadsheet.
 *
 * android.app.NativeActivity overrides no key method and no back method, and from Android 13 the
 * window's own back dispatcher decides Back before any key event reaches the app, so the dispatcher
 * finishes the activity and GridCraft goes to the background with a dialog still open. Registering a
 * back callback is the way this window answers Back, so this activity registers one (Android 13+) and
 * answers the legacy Back key (Android 12 and below) in onKeyDown/onKeyUp/onBackPressed.
 *
 * The answer is GridCraft's Escape, which dismisses a dialog, a menu or a cancellation on every host.
 * Java cannot hand a key event to NativeActivity's native input queue, so the answer crosses the
 * boundary as a record rather than a key: the callback calls the activity's own native library
 * (`backInvoked`, bound to this class at start-up by JNI in android_access.rs, which only notes the
 * gesture); GridCraft's event loop takes that record and answers Escape itself, on the loop thread.
 * Home still leaves the app.
 *
 * An unbound `backInvoked` is caught rather than left to throw: an exception from this callback
 * reaches Android's message queue and Android kills the process, which would lose the workbook —
 * worse than a Back that does nothing, and the dialog's own close control still dismisses it.
 *
 * The activity also saves the settings when it is backgrounded: a cached process gets no warning
 * before Android kills it, and GridCraft's event loop runs no frames while the activity is paused,
 * so `onPause` and `onDestroy` call the activity's own native library (`backgrounded`), which
 * saves from the last frame's settings on this thread. GridCraft's loop saves the live settings
 * once more on its next frame.
 *
 * This is platform glue, not app logic: no spreadsheet decision is made here, no GridCraft API is
 * called, and nothing finishes the activity. See AGENTS.md's "This repository" for the named
 * exceptions, and `cargo xtask apk` for how this class lands in the APK's classes.dex.
 */
public class GridcraftActivity extends NativeActivity {
    /** Back, recorded for GridCraft's loop by the activity's native library. */
    private static native void backInvoked();

    /** Backgrounding, recorded for GridCraft's loop by the activity's native library. */
    private static native void backgrounded();

    /** Android 13 and newer answer Back themselves through the window's back dispatcher, and
     * `NativeActivity` registers no callback, so the dispatcher finishes the activity. Registering
     * one is the public way for a window to answer Back. */
    @Override
    protected void onCreate(android.os.Bundle saved) {
        super.onCreate(saved);
        registerBackCallback();
    }

    /** Registers the back callback on the window's dispatcher, once per dispatcher object.
     *
     *  DIAGNOSTIC AND FIX: on the device class this port is verified on (a Xiaomi at Android 17)
     *  the callback registered here before the window attaches is not on the window dispatcher's
     *  list afterwards (dumpsys shows only the system's own), and an injected Back key then reaches
     *  neither this callback nor the legacy key path. Re-registering against the dispatcher the
     *  window actually uses, once it is attached and focused, is the part that can stick; the
     *  identity guard keeps a re-registered callback from being registered twice on one dispatcher.
     *  The manifest's `enable_on_back_invoked_callback` asks for the platform back APIs too, but
     *  cargo-apk 0.10 does not write the flag, so this registration is what answers Back. */
    private void registerBackCallback() {
        if (android.os.Build.VERSION.SDK_INT < 33) {
            return;
        }
        android.window.OnBackInvokedDispatcher dispatcher = getOnBackInvokedDispatcher();
        int id = System.identityHashCode(dispatcher);
        if (id == backDispatcherId) {
            return;
        }
        dispatcher.registerOnBackInvokedCallback(
            android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, this::answerBack);
        backDispatcherId = id;
        android.util.Log.i("GridCraft", "back callback registered on dispatcher " + Integer.toHexString(id));
    }

    /** The dispatcher the back callback is registered on, 0 until it is. */
    private int backDispatcherId = 0;

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        // The window exists and is interactive only once it has focus; that is the first moment
        // its own dispatcher is the one Back goes through.
        if (hasFocus) {
            registerBackCallback();
            registerOnWindowDispatcher();
            diagnoseBackRoute();
        }
    }

    /** DIAGNOSTIC, once per process: where does this ROM's Back actually go?
     *
     *  The registration above sticks on no device class this port was verified on: the callback
     *  registered on the activity's dispatcher is never dispatched, and the reflection fallback
     *  fails on the window's implementation. The platform's owner interface is not part of the
     *  public SDK jar — `android.window` publishes only the callback, the dispatcher and the
     *  splash types — so there is no compile-time handle to ask it; the owner's class chain is
     *  walked by reflection instead, and every public route the jar does carry (the activity's
     *  and the window's accessors, `View#findOnBackInvokedDispatcher`, the `ViewParent` child
     *  lookup) is logged with the class and identity of what it yields. Whichever object Back is
     *  dispatched through is the one the next registration must target. */
    private boolean backRouteDiagnosed = false;

    private void diagnoseBackRoute() {
        if (backRouteDiagnosed) {
            return;
        }
        backRouteDiagnosed = true;
        final android.view.View decor = getWindow().peekDecorView();
        if (decor == null) {
            android.util.Log.w("GridCraft", "back route: no decor view to diagnose");
            return;
        }
        final android.view.ViewParent owner = decor.getParent();
        android.util.Log.i("GridCraft", "back route: the window owner is "
            + (owner == null ? "null" : owner.getClass().getName()));
        if (owner != null) {
            for (Class<?> c = owner.getClass(); c != null; c = c.getSuperclass()) {
                StringBuilder methods = new StringBuilder();
                for (java.lang.reflect.Method m : c.getDeclaredMethods()) {
                    if (m.getName().toLowerCase().contains("back")) {
                        methods.append(m.getName()).append(' ');
                    }
                }
                StringBuilder fields = new StringBuilder();
                for (java.lang.reflect.Field f : c.getDeclaredFields()) {
                    if (f.getName().toLowerCase().contains("back")) {
                        fields.append(f.getName()).append(' ');
                    }
                }
                android.util.Log.i("GridCraft", "back route: " + c.getName()
                    + " methods=[" + methods + "] fields=[" + fields + "]");
                for (Class<?> iface : c.getInterfaces()) {
                    boolean declaresAccessor = false;
                    for (java.lang.reflect.Method m : iface.getMethods()) {
                        if (m.getName().equals("getOnBackInvokedDispatcher")) {
                            declaresAccessor = true;
                            break;
                        }
                    }
                    android.util.Log.i("GridCraft", "back route: " + c.getName()
                        + " implements " + iface.getName()
                        + (declaresAccessor ? ", which declares the dispatcher accessor" : ""));
                    if (declaresAccessor) {
                        try {
                            Object dispatcher = iface.getMethod("getOnBackInvokedDispatcher").invoke(owner);
                            logDispatcherRoute(iface.getName() + " on the owner", () -> dispatcher);
                        } catch (Throwable unreachable) {
                            android.util.Log.w("GridCraft", "back route: " + iface.getName()
                                + " declares the accessor but it did not answer: " + unreachable);
                        }
                    }
                }
            }
        }
        logDispatcherRoute("activity route", this::getOnBackInvokedDispatcher);
        logDispatcherRoute("window route", () -> getWindow().getOnBackInvokedDispatcher());
        logDispatcherRoute("decor view route", () -> decor.findOnBackInvokedDispatcher());
        logDispatcherRoute("owner-as-viewparent route",
            () -> owner.findOnBackInvokedDispatcherForChild(decor, decor));
    }

    /** Logs what one dispatcher route yields: the class and the identity of the object, so the
     *  routes can be told apart from one log. A route that fails logs its own failure; the
     *  remaining routes still run. */
    private void logDispatcherRoute(String name, java.util.function.Supplier<Object> route) {
        try {
            Object dispatcher = route.get();
            android.util.Log.i("GridCraft", "back route: " + name + " yields "
                + (dispatcher == null ? "null"
                    : dispatcher.getClass().getName() + "@"
                        + Integer.toHexString(System.identityHashCode(dispatcher))));
        } catch (Throwable broken) {
            android.util.Log.w("GridCraft", "back route: " + name + " failed: " + broken);
        }
    }

    /** Registers the back callback on the window's own back dispatcher, reached through the decor
     *  view's parent (ViewRootImpl).
     *
     *  `Window#getOnBackInvokedDispatcher()` keeps handing back the pre-attach object on this
     *  device class: the callback registered on it is never dispatched (the window dispatcher's
     *  dumpsys carries only the system's own callbacks, and neither an injected Back key nor an
     *  edge gesture reaches this activity's callback or the legacy key path). The dispatcher Back
     *  is dispatched through belongs to the window's implementation, which is the decor view's
     *  parent; reaching it through reflection is the last route that does not need a manifest flag
     *  cargo-apk 0.10 does not write. */
    private void registerOnWindowDispatcher() {
        android.view.View decor = getWindow().peekDecorView();
        Object owner = decor != null ? decor.getParent() : null;
        if (owner == null) {
            android.util.Log.w("GridCraft", "no window yet for the back dispatcher");
            return;
        }
        try {
            java.lang.reflect.Method get;
            try {
                get = owner.getClass().getMethod("getOnBackInvokedDispatcher");
            } catch (NoSuchMethodException hidden) {
                get = owner.getClass().getDeclaredMethod("getOnBackInvokedDispatcher");
                get.setAccessible(true);
            }
            Object dispatcher = get.invoke(owner);
            if (dispatcher instanceof android.window.OnBackInvokedDispatcher) {
                android.window.OnBackInvokedDispatcher d = (android.window.OnBackInvokedDispatcher) dispatcher;
                int id = System.identityHashCode(d);
                if (id != backDispatcherId) {
                    d.registerOnBackInvokedCallback(android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, this::answerBack);
                    backDispatcherId = id;
                    android.util.Log.i("GridCraft", "back callback registered on the window's dispatcher "
                        + Integer.toHexString(id) + " (owner " + owner.getClass().getName() + ")");
                }
            }
        } catch (ReflectiveOperationException unbound) {
            android.util.Log.w("GridCraft", "the window's back dispatcher could not be reached: " + unbound);
        }
    }

    /** The gesture Back: record it, don't leave. */
    private void answerBack() {
        android.util.Log.i("GridCraft", "answerBack: the dispatcher called our callback");
        try {
            backInvoked();
        } catch (Throwable unbound) {
            android.util.Log.e("GridCraft", "Back could not be recorded for GridCraft's loop", unbound);
        }
    }

    /** The legacy Back key (Android 12 and below, where Back arrives as a key event). */
    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        if (keyCode == KeyEvent.KEYCODE_BACK) {
            android.util.Log.i("GridCraft", "onKeyDown: legacy Back key reached the activity");
            answerBack();
            return true;
        }
        return super.onKeyDown(keyCode, event);
    }

    @Override
    public boolean onKeyUp(int keyCode, KeyEvent event) {
        if (keyCode == KeyEvent.KEYCODE_BACK) {
            answerBack();
            return true;
        }
        return super.onKeyUp(keyCode, event);
    }

    /** The legacy back request, on the same old devices as the key above. */
    @Override
    public void onBackPressed() {
        answerBack();
    }

    /** The activity is leaving the foreground: the settings must reach the disk now, because a
     * cached process gets no warning before Android kills it and GridCraft's event loop runs no
     * frames while the activity is paused. The native call records the gesture and saves from the
     * last frame's settings on this thread; GridCraft's loop saves the live settings once more on
     * its next frame. */
    @Override
    protected void onPause() {
        super.onPause();
        answerBackgrounded();
    }

    /** The activity is going away for good; the same save, in case `onPause` was missed. */
    @Override
    protected void onDestroy() {
        super.onDestroy();
        answerBackgrounded();
    }

    private void answerBackgrounded() {
        try {
            backgrounded();
        } catch (Throwable unbound) {
            android.util.Log.e("GridCraft", "Backgrounding could not be recorded for GridCraft's loop", unbound);
        }
    }
}
