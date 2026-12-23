package com.thamir.mesa
import android.view.View
import android.view.ViewGroup
import android.view.inspector.WindowInspector
import android.widget.TextView
object LabSpy {
    fun where() = android.os.Handler(android.os.Looper.getMainLooper()).post {
        for (root in WindowInspector.getGlobalWindowViews()) { walk(root); android.util.Log.i("LAB", "WINDOW ${root.javaClass.simpleName} ${root.width}x${root.height} vis=${root.visibility} type=${(root.layoutParams as? android.view.WindowManager.LayoutParams)?.type}") }
    }
    private fun walk(v: View) {
        if (v.visibility != View.VISIBLE || v.alpha < 0.05f) return
        if (v is android.webkit.WebView) return
        val at = IntArray(2); v.getLocationOnScreen(at)
        val words = (v.contentDescription ?: (v as? TextView)?.text ?: "").toString().replace('\t', ' ').replace('\n', ' ')
        if (v.isClickable && words.isNotBlank() && v.width > 0) android.util.Log.i("LAB", "AT\t$words\t${at[0] + v.width / 2 + 0}\t${at[1] + v.height / 2}")
        if (v is ViewGroup) for (i in 0 until v.childCount) walk(v.getChildAt(i))
    }
}
