package dev.otherworld.otherlook

import android.content.Intent
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.LayerDrawable
import android.os.Bundle
import android.view.Gravity
import android.view.View
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    // Light status bar icons on the app's blue (or charcoal) top bar.
    enableEdgeToEdge(statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT))
    super.onCreate(savedInstanceState)
    // Edge to edge is forced from Android 15, and the WebView doesn't report the system bars
    // as safe areas, so keep the page clear of the status bar, the navigation bar and the
    // keyboard by padding the content view. The padding is painted like the page's edges:
    // the top bar's colour behind the status bar, the tab bar's behind the navigation bar.
    val content = findViewById<View>(android.R.id.content)
    val night = (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
    val top = if (night) 0xFF1B1C1F.toInt() else 0xFF0F6CBD.toInt()
    val bottom = if (night) 0xFF1D1E21.toInt() else 0xFFFAFAFA.toInt()
    ViewCompat.setOnApplyWindowInsetsListener(content) { view, insets ->
      val bars = insets.getInsets(
        WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout() or WindowInsetsCompat.Type.ime()
      )
      view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      val bg = LayerDrawable(arrayOf<Drawable>(ColorDrawable(bottom), ColorDrawable(top)))
      bg.setLayerGravity(1, Gravity.TOP or Gravity.FILL_HORIZONTAL)
      bg.setLayerHeight(1, bars.top)
      view.background = bg
      WindowInsetsCompat.CONSUMED
    }
    Notifier.createChannels(this)
    // Started by tapping a notification: the UI opens what it was about.
    Notifier.remember(intent)
  }

  override fun onNewIntent(intent: Intent) {
    super.onNewIntent(intent)
    setIntent(intent)
    Notifier.remember(intent)
  }

  // Notifications are left out while the app is on screen.
  override fun onStart() {
    super.onStart()
    Notifier.visible = true
  }

  override fun onStop() {
    Notifier.visible = false
    super.onStop()
  }
}