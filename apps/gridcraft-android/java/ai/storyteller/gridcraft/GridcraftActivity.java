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
        if (android.os.Build.VERSION.SDK_INT >= 33) {
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, this::answerBack);
            // DIAGNOSTIC: the device's dumpsys shows no activity callback on the window dispatcher
            // although this line runs; log that the registration ran, so a missing callback in the
            // dump pins the gap on the system side, not in this class.
            android.util.Log.i("GridCraft", "back callback registered on the window dispatcher");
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
