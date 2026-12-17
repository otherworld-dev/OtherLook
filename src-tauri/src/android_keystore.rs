//! Android's stand-in for the OS keychain: account passwords are kept in a file in the app's
//! private storage ([`FileSecrets`]), each one sealed with AES-256-GCM under a key that lives
//! in the Android Keystore and can't be read out of it. The entry's name is bound in as
//! associated data, so a sealed password can't be moved onto another account.
//!
//! The Keystore is reached through JNI on whichever thread asks (attaching it to the VM if
//! need be), rather than through a Kotlin plugin: plugin calls hop to the Android main thread
//! and would deadlock if the engine asked for a password from there.

use std::path::Path;
use std::sync::{Arc, Mutex};

use jni::objects::{JByteArray, JObject, JValue};
use jni::JNIEnv;
use otherlook_engine::{Error, FileSecrets, Result, SealedBox};

/// The Keystore alias of the key that seals passwords.
const ALIAS: &str = "otherlook-secrets";
/// First byte of every sealed password: the layout below.
const FORMAT: u8 = 1;
const GCM_TAG_BITS: i32 = 128;
const ENCRYPT_MODE: i32 = 1;
const DECRYPT_MODE: i32 = 2;
/// KeyProperties.PURPOSE_ENCRYPT | PURPOSE_DECRYPT.
const PURPOSES: i32 = 3;

/// The password store for a database with this scope: `secrets.json` next to the database.
pub fn secrets(data_dir: &Path, scope: String) -> Arc<FileSecrets> {
    Arc::new(FileSecrets::new(data_dir.join("secrets.json"), scope, Arc::new(KeystoreBox)))
}

/// AES-256-GCM with the Keystore key. Sealed layout: FORMAT, IV length, IV, ciphertext+tag.
pub struct KeystoreBox;

/// One Keystore operation at a time, so two first uses can't both create the key.
static KEYSTORE: Mutex<()> = Mutex::new(());

impl SealedBox for KeystoreBox {
    fn seal(&self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        let (iv, ciphertext) = with_env(|env| {
            let key = key(env)?;
            let cipher = cipher(env)?;
            env.call_method(&cipher, "init", "(ILjava/security/Key;)V", &[JValue::Int(ENCRYPT_MODE), JValue::Object(&key)])?;
            let ciphertext = finish(env, &cipher, aad, plaintext)?;
            let iv: JByteArray = env.call_method(&cipher, "getIV", "()[B", &[])?.l()?.into();
            Ok((env.convert_byte_array(&iv)?, ciphertext))
        })?;
        let iv_len = u8::try_from(iv.len()).map_err(|_| Error::Secret("Android Keystore: unexpected IV".into()))?;
        let mut out = vec![FORMAT, iv_len];
        out.extend(iv);
        out.extend(ciphertext);
        Ok(out)
    }

    fn open(&self, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
        let damaged = || Error::Secret("a saved password is damaged".into());
        let [format, iv_len, rest @ ..] = sealed else { return Err(damaged()) };
        if *format != FORMAT || rest.len() < *iv_len as usize {
            return Err(damaged());
        }
        let (iv, ciphertext) = rest.split_at(*iv_len as usize);
        with_env(|env| {
            let key = key(env)?;
            let cipher = cipher(env)?;
            let iv = env.byte_array_from_slice(iv)?;
            let spec = env.new_object(
                "javax/crypto/spec/GCMParameterSpec",
                "(I[B)V",
                &[JValue::Int(GCM_TAG_BITS), JValue::Object(&iv)],
            )?;
            env.call_method(
                &cipher,
                "init",
                "(ILjava/security/Key;Ljava/security/spec/AlgorithmParameterSpec;)V",
                &[JValue::Int(DECRYPT_MODE), JValue::Object(&key), JValue::Object(&spec)],
            )?;
            finish(env, &cipher, aad, ciphertext)
        })
    }
}

fn cipher<'a>(env: &mut JNIEnv<'a>) -> jni::errors::Result<JObject<'a>> {
    let transformation = env.new_string("AES/GCM/NoPadding")?;
    env.call_static_method(
        "javax/crypto/Cipher",
        "getInstance",
        "(Ljava/lang/String;)Ljavax/crypto/Cipher;",
        &[JValue::Object(&transformation)],
    )?
    .l()
}

/// Feeds the associated data and the input to an initialised cipher; returns the output.
fn finish(env: &mut JNIEnv, cipher: &JObject, aad: &[u8], input: &[u8]) -> jni::errors::Result<Vec<u8>> {
    let aad = env.byte_array_from_slice(aad)?;
    env.call_method(cipher, "updateAAD", "([B)V", &[JValue::Object(&aad)])?;
    let input = env.byte_array_from_slice(input)?;
    let output: JByteArray = env.call_method(cipher, "doFinal", "([B)[B", &[JValue::Object(&input)])?.l()?.into();
    env.convert_byte_array(&output)
}

/// The sealing key, made on first use: AES-256, GCM only, never exportable.
fn key<'a>(env: &mut JNIEnv<'a>) -> jni::errors::Result<JObject<'a>> {
    let alias = env.new_string(ALIAS)?;
    let provider = env.new_string("AndroidKeyStore")?;
    let store = env
        .call_static_method(
            "java/security/KeyStore",
            "getInstance",
            "(Ljava/lang/String;)Ljava/security/KeyStore;",
            &[JValue::Object(&provider)],
        )?
        .l()?;
    env.call_method(&store, "load", "(Ljava/security/KeyStore$LoadStoreParameter;)V", &[JValue::Object(&JObject::null())])?;
    let key = env
        .call_method(
            &store,
            "getKey",
            "(Ljava/lang/String;[C)Ljava/security/Key;",
            &[JValue::Object(&alias), JValue::Object(&JObject::null())],
        )?
        .l()?;
    if !key.is_null() {
        return Ok(key);
    }

    log::info!("creating the Android Keystore key for saved passwords");
    const BUILDER: &str = "android/security/keystore/KeyGenParameterSpec$Builder";
    let returns_builder = |args: &str| format!("({args})L{BUILDER};");
    let builder = env.new_object(BUILDER, "(Ljava/lang/String;I)V", &[JValue::Object(&alias), JValue::Int(PURPOSES)])?;
    let string = env.find_class("java/lang/String")?;
    let gcm = env.new_string("GCM")?;
    let modes = env.new_object_array(1, &string, &gcm)?;
    env.call_method(&builder, "setBlockModes", returns_builder("[Ljava/lang/String;"), &[JValue::Object(&modes)])?;
    let no_padding = env.new_string("NoPadding")?;
    let paddings = env.new_object_array(1, &string, &no_padding)?;
    env.call_method(&builder, "setEncryptionPaddings", returns_builder("[Ljava/lang/String;"), &[JValue::Object(&paddings)])?;
    env.call_method(&builder, "setKeySize", returns_builder("I"), &[JValue::Int(256)])?;
    let spec = env.call_method(&builder, "build", "()Landroid/security/keystore/KeyGenParameterSpec;", &[])?.l()?;

    let aes = env.new_string("AES")?;
    let generator = env
        .call_static_method(
            "javax/crypto/KeyGenerator",
            "getInstance",
            "(Ljava/lang/String;Ljava/lang/String;)Ljavax/crypto/KeyGenerator;",
            &[JValue::Object(&aes), JValue::Object(&provider)],
        )?
        .l()?;
    env.call_method(&generator, "init", "(Ljava/security/spec/AlgorithmParameterSpec;)V", &[JValue::Object(&spec)])?;
    env.call_method(&generator, "generateKey", "()Ljavax/crypto/SecretKey;", &[])?.l()
}

/// Why a JNI call failed: the Java exception's text if one was thrown (cleared, so the
/// thread can go on using JNI), else the JNI error.
struct Failure(String);

impl From<jni::errors::Error> for Failure {
    fn from(e: jni::errors::Error) -> Self {
        Failure(e.to_string())
    }
}

fn describe(env: &mut JNIEnv, e: jni::errors::Error) -> Failure {
    if !env.exception_check().unwrap_or(false) {
        return Failure(e.to_string());
    }
    let thrown = env.exception_occurred();
    let _ = env.exception_clear();
    let text = thrown.ok().and_then(|t| {
        let s = env.call_method(&t, "toString", "()Ljava/lang/String;", &[]).ok()?.l().ok()?;
        let s = jni::objects::JString::from(s);
        let text: String = env.get_string(&s).ok()?.into();
        Some(text)
    });
    Failure(text.unwrap_or_else(|| e.to_string()))
}

/// Runs `f` with a JNI environment for this thread, in its own local reference frame.
fn with_env<T>(f: impl FnOnce(&mut JNIEnv) -> jni::errors::Result<T>) -> Result<T> {
    let _one_at_a_time = KEYSTORE.lock().unwrap_or_else(|e| e.into_inner());
    // Set up by the app's start, or by the background check when the app isn't running.
    let vm = crate::android::vm().ok_or_else(|| Error::Secret("Android Keystore: no Java VM".into()))?;
    let mut env = vm.attach_current_thread().map_err(|e| Error::Secret(format!("Android Keystore: {e}")))?;
    env.with_local_frame(32, |env| f(env).map_err(|e| describe(env, e)))
        .map_err(|Failure(why)| Error::Secret(format!("Android Keystore: {why}")))
}
