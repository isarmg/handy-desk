# Replace AndroidX annotation consumer rules, retaining their semantics outside
# GameActivity. Its @Keep JNI classes need body optimization to remove text logs.
-keep,allowobfuscation @interface androidx.annotation.Keep
-keep @androidx.annotation.Keep class !com.google.androidgamesdk.**,** { *; }
-keepclasseswithmembers class !com.google.androidgamesdk.**,** {
    @androidx.annotation.Keep <methods>;
}
-keepclasseswithmembers class !com.google.androidgamesdk.**,** {
    @androidx.annotation.Keep <fields>;
}
-keepclasseswithmembers class !com.google.androidgamesdk.**,** {
    @androidx.annotation.Keep <init>(...);
}
-keepclassmembers,allowobfuscation class * {
    @androidx.annotation.DoNotInline <methods>;
}

# JNI uses string-based class/member lookup. Keep names and every member, but
# allow method body optimization; do not allow shrinking or obfuscation.
-keep,allowoptimization class com.google.androidgamesdk.** { *; }

# Upstream GameTextInput logs plaintext at debug level. Retain info/warn/error
# diagnostics; the final DEX gate also rejects surviving sensitive log formats.
-assumenosideeffects class android.util.Log {
    public static int d(...);
    public static int v(...);
}

# Rust resolves these methods and inset fields by their Java names.
-keep,allowoptimization class org.sarmg.nativeclient.AndroidImeBridge** { *; }
-keep class androidx.core.view.WindowInsetsCompat$Type {
    public static int systemBars();
    public static int displayCutout();
    public static int ime();
}
-keep class androidx.core.graphics.Insets {
    public int left;
    public int top;
    public int right;
    public int bottom;
}

# Playback uses JNI lookup and RegisterNatives rather than named ELF exports.
-keep,allowoptimization class org.sarmg.nativeclient.AndroidPlaybackAudio {
    public <init>(android.content.Context, long);
    public boolean activate();
    public void close();
    private static native void nativeStopped(long, int);
}

# The opt-in session presentation request is looked up through JNI.
-keepclassmembers class org.sarmg.nativeclient.smoke.SmokeActivity {
    public void setRemoteSessionPresentation(boolean);
    public void rotateRemoteSession();
    public void placeRemoteVideoSurface(long, int, int, int, int, int);
}
-keep,allowoptimization class org.sarmg.nativeclient.RemoteVideoLayer {
    private static native void nativeSurfaceChanged(long, android.view.Surface, int, int);
    private static native void nativeSurfaceFrameRateChanged(long, int);
}
