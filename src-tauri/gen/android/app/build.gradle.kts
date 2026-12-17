import java.util.Properties
import org.jetbrains.kotlin.gradle.dsl.JvmTarget

plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
    id("rust")
}

val tauriProperties = Properties().apply {
    val propFile = file("tauri.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}

// Release signing with the upload key (private Android release notes): from keystore.properties
// next to this project (gitignored), or the OTHERLOOK_UPLOAD_* environment variables:
//   storeFile      OTHERLOOK_UPLOAD_KEYSTORE        the .jks, kept outside the repository
//   storePassword  OTHERLOOK_UPLOAD_STORE_PASSWORD  or storePasswordFile /
//                                                   OTHERLOOK_UPLOAD_STORE_PASSWORD_FILE
//   keyAlias       OTHERLOOK_UPLOAD_KEY_ALIAS       "upload" if not given
//   keyPassword    OTHERLOOK_UPLOAD_KEY_PASSWORD    the store password if not given
// Without a store file, release builds come out unsigned.
val keystoreProperties = Properties().apply {
    val propFile = rootProject.file("keystore.properties")
    if (propFile.exists()) {
        propFile.inputStream().use { load(it) }
    }
}
fun signingValue(key: String, env: String): String? =
    keystoreProperties.getProperty(key) ?: providers.environmentVariable(env).orNull
fun signingSecret(key: String, env: String): String? =
    signingValue(key, env) ?: signingValue("${key}File", "${env}_FILE")?.let {
        providers.fileContents(layout.projectDirectory.file(it)).asText.get().trim()
    }
val uploadKeystore = signingValue("storeFile", "OTHERLOOK_UPLOAD_KEYSTORE")

// The Kotlin half of rustls-platform-verifier (Android's certificate check for the engine)
// must be the version Cargo.lock has for rustls-platform-verifier-android.
val rustlsVerifierVersion: String = providers.fileContents(
    rootProject.layout.projectDirectory.file("../../../Cargo.lock")
).asText.map { lock ->
    val lines = lock.lines()
    val at = lines.indexOfFirst { it.trim() == "name = \"rustls-platform-verifier-android\"" }
    require(at >= 0) { "rustls-platform-verifier-android isn't in Cargo.lock" }
    lines.drop(at + 1).first { it.trimStart().startsWith("version = ") }.substringAfter('"').substringBefore('"')
}.get()

android {
    compileSdk = 37
    namespace = "dev.otherworld.otherlook"
    defaultConfig {
        manifestPlaceholders["usesCleartextTraffic"] = "false"
        applicationId = "dev.otherworld.otherlook"
        minSdk = 24
        targetSdk = 37
        versionCode = tauriProperties.getProperty("tauri.android.versionCode", "1").toInt()
        versionName = tauriProperties.getProperty("tauri.android.versionName", "1.0")
    }
    signingConfigs {
        create("release") {
            if (uploadKeystore != null) {
                storeFile = file(uploadKeystore)
                storePassword = signingSecret("storePassword", "OTHERLOOK_UPLOAD_STORE_PASSWORD")
                keyAlias = signingValue("keyAlias", "OTHERLOOK_UPLOAD_KEY_ALIAS") ?: "upload"
                keyPassword = signingSecret("keyPassword", "OTHERLOOK_UPLOAD_KEY_PASSWORD") ?: storePassword
            }
        }
    }
    buildTypes {
        getByName("debug") {
            manifestPlaceholders["usesCleartextTraffic"] = "true"
            isDebuggable = true
            isJniDebuggable = true
            isMinifyEnabled = false
            packaging {
                jniLibs.keepDebugSymbols.add("*/arm64-v8a/*.so")
                jniLibs.keepDebugSymbols.add("*/armeabi-v7a/*.so")
                jniLibs.keepDebugSymbols.add("*/x86/*.so")
                jniLibs.keepDebugSymbols.add("*/x86_64/*.so")
            }
        }
        getByName("release") {
            if (uploadKeystore != null) {
                signingConfig = signingConfigs.getByName("release")
            }
            // R8: shrinks and obfuscates the Kotlin/Java side and drops unused resources. What
            // Rust calls through JNI or Tauri finds by reflection is kept (proguard-rules.pro
            // and the Tauri libraries' consumer rules). The Rust library is stripped by Cargo.
            optimization {
               enable = true
            }
            proguardFiles(
                *fileTree(".") {
                  include("**/*.pro")
                  exclude("build/**")
                }.files.toTypedArray()
            )
        }
    }
    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_1_8
        targetCompatibility = JavaVersion.VERSION_1_8
    }
    buildFeatures {
        buildConfig = true
    }
}

kotlin {
    compilerOptions {
        jvmTarget = JvmTarget.JVM_1_8
    }
}

rust {
    rootDirRel = "../../../"
}

dependencies {
    implementation("androidx.webkit:webkit:1.14.0")
    implementation("androidx.appcompat:appcompat:1.7.1")
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("com.google.android.material:material:1.12.0")
    implementation("androidx.lifecycle:lifecycle-process:2.10.0")
    // The periodic background mail check (MailCheckWorker).
    implementation("androidx.work:work-runtime:2.10.5")
    // Android's certificate verifier for rustls (Kotlin half; version from Cargo.lock).
    implementation("org.rustls:rustls-platform-verifier:$rustlsVerifierVersion")
    testImplementation("junit:junit:4.13.2")
    androidTestImplementation("androidx.test.ext:junit:1.1.4")
    androidTestImplementation("androidx.test.espresso:espresso-core:3.5.0")
}

apply(from = file("tauri.build.gradle.kts"))
