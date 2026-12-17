package dev.otherworld.otherlook

import android.Manifest
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.activity.result.ActivityResult
import androidx.core.content.FileProvider
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.InputStream
import java.io.OutputStream

@InvokeArg
class CopyArgs {
  lateinit var uri: String
  lateinit var dir: String
  var maxBytes: Long = -1
}

@InvokeArg
class SaveArgs {
  lateinit var path: String
  lateinit var name: String
  var mime: String? = null
}

@InvokeArg
class OpenArgs {
  lateinit var path: String
  var mime: String? = null
}

/**
 * What the Rust side (src-tauri/src/android.rs) needs the activity for: the system document
 * pickers, opening a file in another app, and asking for the notification permission.
 *
 * Commands run on the main thread, so file copies go to a thread of their own. The Rust side
 * only calls these from async commands, never from the main thread, which would deadlock.
 */
@TauriPlugin(
  permissions = [
    Permission(strings = [Manifest.permission.POST_NOTIFICATIONS], alias = "notifications")
  ]
)
class OtherLookPlugin(private val activity: Activity) : Plugin(activity) {

  /** Attach File: the system "open document" picker, any type, several at once. */
  @Command
  fun pickFiles(invoke: Invoke) {
    val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
      addCategory(Intent.CATEGORY_OPENABLE)
      type = "*/*"
      putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
    }
    try {
      startActivityForResult(invoke, intent, "filesPicked")
    } catch (e: ActivityNotFoundException) {
      invoke.reject("This device has no file picker.")
    }
  }

  @ActivityCallback
  fun filesPicked(invoke: Invoke, result: ActivityResult) {
    val files = JSArray()
    val data = result.data
    if (result.resultCode == Activity.RESULT_OK && data != null) {
      val uris = mutableListOf<Uri>()
      val clip = data.clipData
      if (clip != null) {
        for (i in 0 until clip.itemCount) uris.add(clip.getItemAt(i).uri)
      } else {
        data.data?.let { uris.add(it) }
      }
      for (uri in uris) {
        val file = JSObject()
        file.put("uri", uri.toString())
        file.put("name", displayName(uri) ?: "attachment")
        files.put(file)
      }
    }
    val ret = JSObject()
    ret.put("files", files)
    invoke.resolve(ret)
  }

  /** Copies a picked document into the app's cache (`dir`, under its own name). */
  @Command
  fun copyToCache(invoke: Invoke) {
    val args = invoke.parseArgs(CopyArgs::class.java)
    Thread {
      try {
        val uri = Uri.parse(args.uri)
        val dir = File(args.dir)
        dir.mkdirs()
        val target = File(dir, safeName(displayName(uri) ?: "attachment"))
        val input = activity.contentResolver.openInputStream(uri)
          ?: throw IllegalStateException("the document can't be read")
        input.use { i -> FileOutputStream(target).use { o -> copy(i, o, args.maxBytes) } }
        val ret = JSObject()
        ret.put("path", target.absolutePath)
        invoke.resolve(ret)
      } catch (e: SecurityException) {
        invoke.reject("OtherLook may no longer read that file. Attach it again.")
      } catch (e: Exception) {
        invoke.reject(e.message ?: e.toString())
      }
    }.start()
  }

  /** Save As: the system "create document" picker, then the file written into it. */
  @Command
  fun saveDocument(invoke: Invoke) {
    val args = invoke.parseArgs(SaveArgs::class.java)
    val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
      addCategory(Intent.CATEGORY_OPENABLE)
      type = mimeFor(args.name, args.mime)
      putExtra(Intent.EXTRA_TITLE, args.name)
    }
    try {
      startActivityForResult(invoke, intent, "documentCreated")
    } catch (e: ActivityNotFoundException) {
      File(args.path).delete()
      invoke.reject("This device has no file picker.")
    }
  }

  @ActivityCallback
  fun documentCreated(invoke: Invoke, result: ActivityResult) {
    val args = invoke.parseArgs(SaveArgs::class.java)
    val source = File(args.path)
    val uri = result.data?.data
    if (result.resultCode != Activity.RESULT_OK || uri == null) {
      source.delete()
      val ret = JSObject()
      ret.put("name", null)
      invoke.resolve(ret)
      return
    }
    Thread {
      try {
        val output: OutputStream = activity.contentResolver.openOutputStream(uri, "wt")
          ?: throw IllegalStateException("the document can't be written")
        FileInputStream(source).use { i -> output.use { o -> copy(i, o, -1) } }
        val ret = JSObject()
        ret.put("name", displayName(uri) ?: args.name)
        invoke.resolve(ret)
      } catch (e: Exception) {
        invoke.reject(e.message ?: e.toString())
      } finally {
        source.delete()
      }
    }.start()
  }

  /** Opens a file from the app's cache in another app, which may only read it. */
  @Command
  fun openFile(invoke: Invoke) {
    val args = invoke.parseArgs(OpenArgs::class.java)
    try {
      val file = File(args.path)
      val uri = FileProvider.getUriForFile(activity, "${activity.packageName}.fileprovider", file)
      val intent = Intent(Intent.ACTION_VIEW).apply {
        setDataAndType(uri, mimeFor(file.name, args.mime))
        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
      }
      activity.startActivity(intent)
      invoke.resolve()
    } catch (e: ActivityNotFoundException) {
      invoke.reject("No app on this device opens this kind of file. Save it instead.")
    } catch (e: Exception) {
      invoke.reject(e.message ?: e.toString())
    }
  }

  /** Asks for the notification permission (Android 13 and later). */
  @Command
  fun requestNotifications(invoke: Invoke) {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU || Notifier.permissionState(activity) != "ask") {
      answer(invoke)
    } else {
      requestPermissionForAlias("notifications", invoke, "notificationsAnswered")
    }
  }

  @PermissionCallback
  fun notificationsAnswered(invoke: Invoke) {
    answer(invoke)
  }

  private fun answer(invoke: Invoke) {
    val ret = JSObject()
    ret.put("state", Notifier.permissionState(activity))
    invoke.resolve(ret)
  }

  private fun displayName(uri: Uri): String? {
    return try {
      activity.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
        if (c.moveToFirst() && !c.isNull(0)) c.getString(0) else null
      }
    } catch (e: Exception) {
      null
    }
  }

  companion object {
    /** The last path segment, without characters file systems refuse. Never empty. */
    fun safeName(name: String): String {
      val base = name.substringAfterLast('/').substringAfterLast('\\')
      val cleaned = base.map { c -> if (c.isISOControl() || ":*?\"<>|".indexOf(c) >= 0) '_' else c }
        .joinToString("").trim().trimStart('.').trimEnd('.', ' ')
      return cleaned.ifEmpty { "attachment" }.take(200)
    }

    /** The given type unless it's missing or generic, else one from the file name. */
    fun mimeFor(name: String, given: String?): String {
      if (!given.isNullOrBlank() && given != "application/octet-stream") return given
      val ext = name.substringAfterLast('.', "").lowercase()
      return MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext) ?: "application/octet-stream"
    }

    /** Copies, stopping after `max` bytes when it's not negative. */
    fun copy(input: InputStream, output: OutputStream, max: Long) {
      val buffer = ByteArray(64 * 1024)
      var total = 0L
      while (true) {
        val want = if (max < 0) buffer.size.toLong() else minOf(buffer.size.toLong(), max - total)
        if (want <= 0) break
        val n = input.read(buffer, 0, want.toInt())
        if (n < 0) break
        output.write(buffer, 0, n)
        total += n
      }
    }
  }
}