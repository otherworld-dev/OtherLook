//! Android glue besides the WebView: the JVM and app context for JNI calls, notifications
//! (posted by `Notifier.kt`), the periodic background mail check (`MailCheckWorker.kt`,
//! which calls back into [`background`]), TLS set-up, and a small Kotlin plugin
//! (`OtherLookPlugin.kt`) for what needs the activity: the document pickers, opening a file
//! in another app, and the notification permission prompt.
//!
//! JNI calls run on whichever thread makes them, so posting a notification or scheduling
//! work never waits for the Android main thread. Plugin calls do hop to the main thread and
//! wait for it, so they're only made from async commands (never from the main thread, which
//! would deadlock) and with a time limit where nothing on screen answers them.

use std::sync::OnceLock;
use std::time::Duration;

use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tauri::plugin::{PluginHandle, TauriPlugin};
use tauri::{AppHandle, Emitter, Manager, Wry};

pub mod background;

/// The JVM, the application context and its class loader (app classes such as `Notifier`
/// can't be found from a native thread without it).
struct Jvm {
    vm: JavaVM,
    context: GlobalRef,
    loader: GlobalRef,
}

static JVM: OnceLock<Jvm> = OnceLock::new();

/// The app's handle once Tauri is up, for events that arrive through JNI.
static APP: OnceLock<AppHandle> = OnceLock::new();

/// Sets up JNI access from the activity tao registered with ndk-context (the app's start,
/// on the main thread). Does nothing if the background check got there first.
pub fn init_from_activity() {
    if JVM.get().is_some() {
        return;
    }
    let ctx = ndk_context::android_context();
    // SAFETY: the VM and activity pointers tao registered when the activity was created;
    // the VM lives as long as the process and the activity outlives this call.
    let result = unsafe { JavaVM::from_raw(ctx.vm().cast()) }.map_err(|e| e.to_string()).and_then(|vm| {
        let mut env = vm.attach_current_thread().map_err(|e| e.to_string())?;
        let activity = unsafe { JObject::from_raw(ctx.context().cast()) };
        init(&mut env, &activity)
    });
    if let Err(e) = result {
        log::error!("android: couldn't set up JNI: {e}");
    }
}

/// Keeps the app handle for events that come in through JNI (a tapped notification).
pub fn set_app(app: &AppHandle) {
    let _ = APP.set(app.clone());
}

/// The app handle, once Tauri is up in this process.
pub fn app() -> Option<&'static AppHandle> {
    APP.get()
}

/// Sets up JNI access from a context passed in by Kotlin, then TLS.
fn init(env: &mut JNIEnv, context: &JObject) -> Result<(), String> {
    if JVM.get().is_some() {
        return Ok(());
    }
    let made = env.with_local_frame(16, |env| -> Result<Jvm, Failure> {
        let app = env.call_method(context, "getApplicationContext", "()Landroid/content/Context;", &[])?.l()?;
        let loader = env.call_method(&app, "getClassLoader", "()Ljava/lang/ClassLoader;", &[])?.l()?;
        Ok(Jvm { vm: env.get_java_vm()?, context: env.new_global_ref(&app)?, loader: env.new_global_ref(loader)? })
    });
    let made = match made {
        Ok(m) => m,
        Err(Failure(why)) => return Err(why),
    };
    if JVM.set(made).is_err() {
        return Ok(());
    }
    init_tls();
    Ok(())
}

/// The JVM, for the Keystore code.
pub fn vm() -> Option<&'static JavaVM> {
    JVM.get().map(|j| &j.vm)
}

/// Runs `f` with a JNI environment for this thread (attached if need be), in its own local
/// reference frame, with the application context. A thrown Java exception comes back as
/// its text, cleared so the thread can go on using JNI.
fn with_env<T>(f: impl FnOnce(&mut JNIEnv, &JObject) -> jni::errors::Result<T>) -> Result<T, String> {
    let jvm = JVM.get().ok_or("JNI isn't set up yet")?;
    let mut env = jvm.vm.attach_current_thread().map_err(|e| e.to_string())?;
    env.with_local_frame(32, |env| f(env, jvm.context.as_obj()).map_err(|e| Failure(failure(env, e))))
        .map_err(|Failure(why)| why)
}

struct Failure(String);

impl From<jni::errors::Error> for Failure {
    fn from(e: jni::errors::Error) -> Self {
        Failure(e.to_string())
    }
}

/// The Java exception's text if one was thrown (cleared), else the JNI error.
fn failure(env: &mut JNIEnv, e: jni::errors::Error) -> String {
    if !env.exception_check().unwrap_or(false) {
        return e.to_string();
    }
    let thrown = env.exception_occurred();
    let _ = env.exception_clear();
    thrown
        .ok()
        .and_then(|t| {
            let s = env.call_method(&t, "toString", "()Ljava/lang/String;", &[]).ok()?.l().ok()?;
            let text: String = env.get_string(&JString::from(s)).ok()?.into();
            Some(text)
        })
        .unwrap_or_else(|| e.to_string())
}

/// One of the app's own classes, through the app's class loader.
fn app_class<'a>(env: &mut JNIEnv<'a>, name: &str) -> jni::errors::Result<JClass<'a>> {
    let loader = JVM.get().map(|j| j.loader.as_obj()).ok_or(jni::errors::Error::NullPtr("class loader"))?;
    let name = env.new_string(name)?;
    let class = env
        .call_method(loader, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;", &[JValue::Object(&name)])?
        .l()?;
    Ok(JClass::from(class))
}

// ------------------------------------------------------------------------------- TLS

/// How TLS was set up, for the log (set up before logging starts).
static TLS_STATUS: OnceLock<String> = OnceLock::new();

/// A line for the log saying how connections are checked.
pub fn tls_status() -> &'static str {
    TLS_STATUS.get().map(String::as_str).unwrap_or("TLS: not set up yet")
}

/// Hands the engine the certificate authorities Android trusts (system and user-installed)
/// and sets up rustls-platform-verifier, so connections are checked by Android itself.
fn init_tls() {
    let roots = match with_env(|env, _| trusted_roots(env)) {
        Ok(roots) => {
            let n = roots.len();
            otherlook_engine::android_tls::set_trusted_roots(roots);
            format!("{n} trusted CAs from AndroidCAStore")
        }
        Err(e) => format!("couldn't read Android's trusted CAs ({e})"),
    };
    let Some(jvm) = JVM.get() else { return };
    // rustls-platform-verifier uses jni 0.22, so it gets the raw pointers.
    let vm_raw = jvm.vm.get_java_vm_pointer();
    let context_raw = jvm.context.as_obj().as_raw();
    // SAFETY: the process's one VM, and a global reference that lives as long as `JVM`.
    let vm = unsafe { jni22::JavaVM::from_raw(vm_raw.cast()) };
    let result = vm.attach_current_thread(|env| -> Result<(), jni22::errors::Error> {
        let context = unsafe { jni22::objects::JObject::from_raw(env, context_raw.cast()) };
        rustls_platform_verifier::android::init_with_env(env, context)
    });
    let verifier = match result {
        Ok(()) => {
            otherlook_engine::android_tls::use_platform_verifier();
            "Android's certificate verifier for IMAP, Nextcloud and sign-in".to_string()
        }
        Err(e) => format!("no platform verifier ({e}); the trusted CAs for everything"),
    };
    let _ = TLS_STATUS.set(format!("TLS: {verifier}; {roots} for SMTP"));
}

/// The DER certificates in `AndroidCAStore`: the system CAs the user hasn't turned off, and
/// the CAs the user installed.
fn trusted_roots(env: &mut JNIEnv) -> jni::errors::Result<Vec<Vec<u8>>> {
    let kind = env.new_string("AndroidCAStore")?;
    let store = env
        .call_static_method(
            "java/security/KeyStore",
            "getInstance",
            "(Ljava/lang/String;)Ljava/security/KeyStore;",
            &[JValue::Object(&kind)],
        )?
        .l()?;
    env.call_method(&store, "load", "(Ljava/security/KeyStore$LoadStoreParameter;)V", &[JValue::Object(&JObject::null())])?;
    let aliases = env.call_method(&store, "aliases", "()Ljava/util/Enumeration;", &[])?.l()?;
    let mut out = Vec::new();
    while env.call_method(&aliases, "hasMoreElements", "()Z", &[])?.z()? {
        let der = env.with_local_frame(8, |env| -> jni::errors::Result<Option<Vec<u8>>> {
            let alias = env.call_method(&aliases, "nextElement", "()Ljava/lang/Object;", &[])?.l()?;
            let cert = env
                .call_method(&store, "getCertificate", "(Ljava/lang/String;)Ljava/security/cert/Certificate;", &[JValue::Object(&alias)])?
                .l()?;
            if cert.is_null() {
                return Ok(None);
            }
            let bytes = env.call_method(&cert, "getEncoded", "()[B", &[])?.l()?;
            Ok(Some(env.convert_byte_array(jni::objects::JByteArray::from(bytes))?))
        })?;
        out.extend(der);
    }
    Ok(out)
}

// ----------------------------------------------------------------------- notifications

/// Notification channels (made in `Notifier.kt`).
pub const MAIL_CHANNEL: &str = "mail";
pub const REMINDER_CHANNEL: &str = "reminders";

/// A notification, and what tapping it opens ("message", "event" or "task", by local id).
pub struct Note<'a> {
    pub id: i32,
    pub channel: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub open_kind: &'a str,
    pub open_id: i64,
}

/// The notification id of an account's new mail: one per account, replaced as more comes.
pub fn mail_note_id(account_id: i64) -> i32 {
    1_000_000 + (account_id.rem_euclid(1_000_000) as i32)
}

/// The notification id of a reminder.
pub fn reminder_note_id(event_id: Option<i64>, task_id: Option<i64>) -> i32 {
    match (event_id, task_id) {
        (Some(id), _) => 2_000_000 + (id.rem_euclid(1_000_000) as i32),
        (None, Some(id)) => 3_000_000 + (id.rem_euclid(1_000_000) as i32),
        (None, None) => 4_000_000,
    }
}

/// Posts a notification unless the app is on screen (or notifications are off). Returns
/// whether it was posted.
pub fn notify(note: &Note) -> bool {
    let result = with_env(|env, context| {
        let class = app_class(env, "dev.otherworld.otherlook.Notifier")?;
        let channel = env.new_string(note.channel)?;
        let title = env.new_string(note.title)?;
        let body = env.new_string(note.body)?;
        let kind = env.new_string(note.open_kind)?;
        env.call_static_method(
            class,
            "show",
            "(Landroid/content/Context;ILjava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;J)Z",
            &[
                JValue::Object(context),
                JValue::Int(note.id),
                JValue::Object(&channel),
                JValue::Object(&title),
                JValue::Object(&body),
                JValue::Object(&kind),
                JValue::Long(note.open_id),
            ],
        )?
        .z()
    });
    result.unwrap_or_else(|e| {
        log::warn!("notification failed: {e}");
        false
    })
}

/// Takes what the last tapped notification asked to open ("message:12" in Kotlin).
pub fn take_launch_target() -> Option<crate::commands::LaunchTarget> {
    let text = with_env(|env, _| {
        let class = app_class(env, "dev.otherworld.otherlook.Notifier")?;
        let s = env.call_static_method(class, "takeLaunchTarget", "()Ljava/lang/String;", &[])?.l()?;
        if s.is_null() {
            return Ok(None);
        }
        let s: String = env.get_string(&JString::from(s))?.into();
        Ok(Some(s))
    })
    .unwrap_or_else(|e| {
        log::warn!("couldn't read the tapped notification: {e}");
        None
    })?;
    crate::commands::parse_launch_target(&text)
}

/// `Notifier.remember` calls this when a notification was tapped: tells the UI to take it.
#[no_mangle]
pub extern "system" fn Java_dev_otherworld_otherlook_NativeMail_launchTargetChanged(_env: JNIEnv, _class: JClass) {
    let _ = std::panic::catch_unwind(|| {
        if let Some(app) = APP.get() {
            let _ = app.emit_to("main", crate::commands::LAUNCH_TARGET_EVENT, ());
        }
    });
}

/// Whether notifications can be shown: "granted", "ask" (Android 13 and later, not
/// granted yet: the app has to ask) or "off" (turned off in the system settings).
pub fn notification_state() -> String {
    with_env(|env, context| {
        let class = app_class(env, "dev.otherworld.otherlook.Notifier")?;
        let s = env
            .call_static_method(class, "permissionState", "(Landroid/content/Context;)Ljava/lang/String;", &[JValue::Object(context)])?
            .l()?;
        let s: String = env.get_string(&JString::from(s))?.into();
        Ok(s)
    })
    .unwrap_or_else(|e| {
        log::warn!("couldn't read the notification permission: {e}");
        "granted".into()
    })
}

// ------------------------------------------------------------------- background check

/// Schedules (or cancels) the periodic background mail check.
pub fn set_background_check(enabled: bool) {
    let result = with_env(|env, context| {
        let class = app_class(env, "dev.otherworld.otherlook.MailCheckWorker")?;
        env.call_static_method(class, "schedule", "(Landroid/content/Context;Z)V", &[JValue::Object(context), JValue::Bool(enabled.into())])?;
        Ok(())
    });
    match result {
        Ok(()) => log::info!("background mail check {}", if enabled { "scheduled every 15 minutes" } else { "off" }),
        Err(e) => log::warn!("couldn't schedule the background mail check: {e}"),
    }
}

/// Wakes the app for the next reminder when it isn't running or is in the background (a
/// one-off WorkManager job at that time; Android may run it a little late, more so in Doze).
/// `next` is when it's due (Unix seconds), `None` for no reminder coming. Only reschedules
/// when the time changes.
pub fn schedule_reminder_wakeup(next: Option<i64>) {
    static SCHEDULED: std::sync::Mutex<Option<Option<i64>>> = std::sync::Mutex::new(None);
    {
        let mut last = SCHEDULED.lock().unwrap_or_else(|e| e.into_inner());
        if *last == Some(next) {
            return;
        }
        *last = Some(next);
    }
    let delay_ms = match next {
        Some(at) => (at - chrono::Utc::now().timestamp()).max(0) * 1000,
        None => -1,
    };
    let result = with_env(|env, context| {
        let class = app_class(env, "dev.otherworld.otherlook.MailCheckWorker")?;
        env.call_static_method(class, "scheduleReminder", "(Landroid/content/Context;J)V", &[JValue::Object(context), JValue::Long(delay_ms)])?;
        Ok(())
    });
    if let Err(e) = result {
        log::warn!("couldn't schedule the next reminder: {e}");
    }
}

/// `MailCheckWorker.doWork` (a WorkManager thread): a quick check for new mail, with or
/// without the rest of the app running. Returns a line for the log.
#[no_mangle]
pub extern "system" fn Java_dev_otherworld_otherlook_NativeMail_checkMail<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    context: JObject<'l>,
    data_dir: JString<'l>,
) -> jni::sys::jstring {
    let dir: Option<String> = env.get_string(&data_dir).ok().map(Into::into);
    let outcome = match (dir, init(&mut env, &context)) {
        (Some(dir), Ok(())) => std::panic::catch_unwind(|| background::check(std::path::Path::new(&dir)))
            .unwrap_or_else(|_| "the check panicked".to_string()),
        (None, _) => "no data folder given".to_string(),
        (_, Err(e)) => format!("JNI set-up failed: {e}"),
    };
    env.new_string(outcome).map(|s| s.into_raw()).unwrap_or(std::ptr::null_mut())
}

// ------------------------------------------------------------------------ the plugin

/// The Kotlin plugin, for what needs the activity.
pub struct Plugin(PluginHandle<Wry>);

pub fn plugin() -> TauriPlugin<Wry> {
    tauri::plugin::Builder::new("otherlook")
        .setup(|app, api| {
            let handle = api.register_android_plugin("dev.otherworld.otherlook", "OtherLookPlugin")?;
            app.manage(Plugin(handle));
            Ok(())
        })
        .build()
}

/// Calls a plugin command. Must not be called on the main thread. `limit` bounds the wait
/// where nothing on screen answers (a picker the user is in can take as long as they like).
async fn call<T: DeserializeOwned>(app: &AppHandle, command: &str, args: impl Serialize, limit: Option<Duration>) -> Result<T, String> {
    let plugin = app.try_state::<Plugin>().ok_or("The Android plugin isn't loaded.")?;
    let run = plugin.0.run_mobile_plugin_async::<T>(command, args);
    let result = match limit {
        Some(limit) => tokio::time::timeout(limit, run).await.map_err(|_| format!("Android didn't answer ({command})."))?,
        None => run.await,
    };
    result.map_err(|e| match e {
        tauri::plugin::mobile::PluginInvokeError::InvokeRejected(r) => r.message.unwrap_or_else(|| format!("{command} failed")),
        e => e.to_string(),
    })
}

/// A document the user picked: its content URI and display name.
#[derive(Debug, Clone, Deserialize)]
pub struct PickedDocument {
    pub uri: String,
    pub name: String,
}

#[derive(Deserialize)]
struct Picked {
    files: Vec<PickedDocument>,
}

/// The system "open document" picker (ACTION_OPEN_DOCUMENT); several files may be chosen.
pub async fn pick_documents(app: &AppHandle) -> Result<Vec<PickedDocument>, String> {
    Ok(call::<Picked>(app, "pickFiles", (), None).await?.files)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CopyArgs<'a> {
    uri: &'a str,
    dir: &'a str,
    max_bytes: i64,
}

#[derive(Deserialize)]
struct Copied {
    path: String,
}

/// Copies a picked document into `dir` (app-private storage) through the content resolver,
/// under its display name made safe. Returns the file. Refuses more than `max_bytes` (-1:
/// no limit).
pub async fn copy_document(app: &AppHandle, uri: &str, dir: &std::path::Path, max_bytes: i64) -> Result<std::path::PathBuf, String> {
    let dir = dir.to_string_lossy();
    let copied: Copied = call(app, "copyToCache", CopyArgs { uri, dir: &dir, max_bytes }, Some(Duration::from_secs(300))).await?;
    Ok(copied.path.into())
}

#[derive(Serialize)]
struct SaveArgs<'a> {
    path: &'a str,
    name: &'a str,
    mime: &'a str,
}

#[derive(Deserialize)]
struct Saved {
    name: Option<String>,
}

/// The system "create document" picker (ACTION_CREATE_DOCUMENT), then `path` copied into
/// the chosen document through the content resolver. Returns the document's name, or
/// `None` if the user cancelled. `path` is removed either way.
pub async fn save_document(app: &AppHandle, path: &std::path::Path, name: &str, mime: &str) -> Result<Option<String>, String> {
    let path = path.to_string_lossy();
    Ok(call::<Saved>(app, "saveDocument", SaveArgs { path: &path, name, mime }, None).await?.name)
}

#[derive(Serialize)]
struct OpenArgs<'a> {
    path: &'a str,
    mime: &'a str,
}

/// Opens a file in the app's cache in another app: a FileProvider URI in an ACTION_VIEW
/// intent, readable by that app only.
pub async fn open_file(app: &AppHandle, path: &std::path::Path, mime: &str) -> Result<(), String> {
    let path = path.to_string_lossy();
    call::<serde_json::Value>(app, "openFile", OpenArgs { path: &path, mime }, Some(Duration::from_secs(30))).await.map(|_| ())
}

#[derive(Deserialize)]
struct PermissionAnswer {
    state: String,
}

/// Asks Android for the notification permission (Android 13 and later). Returns the
/// state afterwards, as [`notification_state`].
pub async fn request_notifications(app: &AppHandle) -> Result<String, String> {
    Ok(call::<PermissionAnswer>(app, "requestNotifications", (), None).await?.state)
}
