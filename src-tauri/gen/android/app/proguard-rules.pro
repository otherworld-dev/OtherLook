# OtherLook's R8 rules for release builds (on top of the Tauri libraries' consumer rules).

# Called from Rust through JNI (src-tauri/src/android.rs), which R8 can't see.
-keep class dev.otherworld.otherlook.Notifier {
  public static *;
}
-keep class dev.otherworld.otherlook.MailCheckWorker {
  public static *;
  public <init>(...);
}
-keep class dev.otherworld.otherlook.NativeMail {
  *;
}

# The Kotlin plugin is found by name and its commands by their annotations.
-keep class dev.otherworld.otherlook.OtherLookPlugin {
  *;
}
-keepattributes *Annotation*,Signature,InnerClasses,EnclosingMethod

# WorkManager keeps its queue in a Room database whose generated class is made by
# reflection; without this R8 drops its constructor and the app crashes at start.
-keep class * extends androidx.room.RoomDatabase {
  <init>();
}

# rustls-platform-verifier's Kotlin half is only called from Rust.
-keep, includedescriptorclasses class org.rustls.platformverifier.** { *; }

# Keep line numbers for readable crash reports; the source file names stay hidden.
-keepattributes SourceFile,LineNumberTable
-renamesourcefileattribute SourceFile
