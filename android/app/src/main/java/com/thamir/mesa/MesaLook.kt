package com.thamir.mesa

import android.app.WallpaperColors
import android.app.WallpaperManager
import android.content.Context
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.fonts.Font
import android.graphics.fonts.FontFamily
import android.graphics.Typeface
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.webkit.JavascriptInterface
import java.util.concurrent.CopyOnWriteArraySet
import kotlin.math.atan2
import kotlin.math.cbrt
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.pow
import kotlin.math.sin

/**
 * How Mesa looks outside its own page: the floating assistant, the first frame and the
 * system bars. The page decides (Appearance) and reports here; the wallpaper is read here
 * and reported to the page. The steps of light and colour are those of
 * `crates/mesa-ui/styles/10-tokens.css`.
 */
object MesaLook {
    /** The colours of one moment. */
    class Palette(
        val bg: Int,
        val glass: Int,
        val glassOverBlur: Int,
        val glassIn: Int,
        val line: Int,
        val on: Int,
        val soft: Int,
        val p: Int,
        val onP: Int,
        val bad: Int,
    )

    private const val TAG = "MesaLook"
    private const val PREFS = "mesa_look"
    private const val WALLPAPER = "wallpaper"
    private const val FIRST_HUE = 345f

    private val main = Handler(Looper.getMainLooper())
    private val listeners = CopyOnWriteArraySet<() -> Unit>()
    private var loaded = false
    private var watching = false

    private var hue = FIRST_HUE
    private var colourful = 1f
    private var mode = "light"
    private var scene = WALLPAPER

    /** Panels may blur what is behind them. */
    var blur = true
        private set

    /** The user wants things to appear without travelling. */
    var still = false
        private set

    /** The landscape is on the screen, up to the clock. */
    var home = false
        private set

    /** How far the page's own bar reaches up from the bottom, in dp. */
    var pageBar = 0f
        private set

    /** The wallpaper as a hue and how colourful it is, if the phone tells. */
    var wallpaper: Pair<Float, Float>? = null
        private set

    fun listen(listener: () -> Unit) {
        listeners.add(listener)
    }

    fun forget(listener: () -> Unit) {
        listeners.remove(listener)
    }

    fun isDark(ctx: Context): Boolean = when (mode) {
        "light" -> false
        "system" -> (ctx.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) !=
            Configuration.UI_MODE_NIGHT_NO
        else -> true
    }

    /** Read what was known when Mesa last ran, and start to follow the wallpaper. */
    @Synchronized
    fun start(ctx: Context) {
        val app = ctx.applicationContext
        if (!loaded) {
            loaded = true
            val saved = app.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            hue = saved.getFloat("hue", FIRST_HUE)
            colourful = saved.getFloat("colourful", 1f)
            mode = saved.getString("mode", null) ?: "light"
            scene = saved.getString("scene", null) ?: WALLPAPER
            blur = saved.getBoolean("blur", true)
            still = saved.getBoolean("still", false)
        }
        if (watching) return
        watching = true
        val manager = WallpaperManager.getInstance(app)
        try {
            manager.addOnColorsChangedListener({ colours, which ->
                if (which and WallpaperManager.FLAG_SYSTEM != 0) take(app, colours)
            }, main)
        } catch (err: RuntimeException) {
            Log.w(TAG, "wallpaper cannot be followed: ${err.javaClass.simpleName}")
        }
        // The first answer can take a moment: the phone may have to look at the picture.
        Thread {
            val colours = try {
                manager.getWallpaperColors(WallpaperManager.FLAG_SYSTEM)
            } catch (err: RuntimeException) {
                Log.w(TAG, "wallpaper cannot be read: ${err.javaClass.simpleName}")
                null
            }
            main.post { take(app, colours) }
        }.start()
    }

    /** The page's side of it: every change in Appearance arrives here as one line. */
    class Bridge(ctx: Context) {
        private val app = ctx.applicationContext

        /** "hue colourful mode scene blur still home bar", separated by spaces. */
        @JavascriptInterface
        fun set(line: String) {
            val parts = line.split(' ')
            if (parts.size < 8) return
            val newHue = parts[0].toFloatOrNull() ?: return
            val newColour = parts[1].toFloatOrNull() ?: return
            main.post {
                hue = newHue
                colourful = newColour
                mode = parts[2]
                scene = parts[3]
                blur = parts[4] == "1"
                still = parts[5] == "1"
                home = parts[6] == "1"
                pageBar = parts[7].toFloatOrNull() ?: 0f
                save(app)
                changed()
            }
        }
    }

    private fun take(app: Context, colours: WallpaperColors?) {
        val found = colours?.let(::best) ?: accent(app) ?: return
        if (found == wallpaper) return
        wallpaper = found
        if (scene == WALLPAPER) {
            hue = found.first
            colourful = found.second
            save(app)
        }
        changed()
    }

    private fun changed() = listeners.forEach { it() }

    private fun save(app: Context) {
        app.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit()
            .putFloat("hue", hue)
            .putFloat("colourful", colourful)
            .putString("mode", mode)
            .putString("scene", scene)
            .putBoolean("blur", blur)
            .putBoolean("still", still)
            .apply()
    }

    /** The most telling of the wallpaper's main colours. A grey one gives a calm app. */
    private fun best(colours: WallpaperColors): Pair<Float, Float> {
        val weighted = listOfNotNull(
            colours.primaryColor to 1f,
            colours.secondaryColor?.let { it to 0.8f },
            colours.tertiaryColor?.let { it to 0.6f },
        )
        val (strongest, _) = weighted.maxByOrNull { (colour, weight) ->
            polar(colour.toArgb()).first * weight
        } ?: return FIRST_HUE to 1f
        return tint(strongest.toArgb())
    }

    /** What the phone itself took from a wallpaper that it does not show to apps. */
    private fun accent(ctx: Context): Pair<Float, Float>? {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return null
        return tint(ctx.getColor(android.R.color.system_accent1_500))
    }

    private fun tint(colour: Int): Pair<Float, Float> {
        val (strength, turn) = polar(colour)
        val lively = if (strength < 0.02f) 0.2f else (strength / 0.1f).coerceIn(0.45f, 1.1f)
        return turn to lively
    }

    /** How strong a colour is, and its place on the wheel of `oklch()` in degrees. */
    private fun polar(colour: Int): Pair<Float, Float> {
        fun linear(part: Int): Double {
            val v = part / 255.0
            return if (v <= 0.04045) v / 12.92 else ((v + 0.055) / 1.055).pow(2.4)
        }
        val r = linear(Color.red(colour))
        val g = linear(Color.green(colour))
        val b = linear(Color.blue(colour))
        val l = cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b)
        val m = cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b)
        val s = cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b)
        val x = 1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s
        val y = 0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s
        val turn = Math.toDegrees(atan2(y, x)).toFloat()
        return hypot(x, y).toFloat() to (turn + 360f) % 360f
    }

    /** `oklch(light, strength, hue / alpha)` as an Android colour. */
    private fun colour(light: Double, strength: Double, alpha: Double = 1.0, at: Double? = null): Int {
        val turn = Math.toRadians(at ?: hue.toDouble())
        val chroma = strength * if (at == null) colourful.toDouble() else 1.0
        val x = chroma * cos(turn)
        val y = chroma * sin(turn)
        val l = (light + 0.3963377774 * x + 0.2158037573 * y).pow(3)
        val m = (light - 0.1055613458 * x - 0.0638541728 * y).pow(3)
        val s = (light - 0.0894841775 * x - 1.2914855480 * y).pow(3)
        fun part(linear: Double): Int {
            val v = linear.coerceIn(0.0, 1.0)
            val shown = if (v <= 0.0031308) v * 12.92 else 1.055 * v.pow(1 / 2.4) - 0.055
            return (shown * 255 + 0.5).toInt()
        }
        return Color.argb(
            (alpha * 255 + 0.5).toInt(),
            part(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
            part(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
            part(-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s),
        )
    }

    /** Over other apps the glass is a little denser than in the page: anything can be behind it. */
    fun palette(ctx: Context): Palette = if (isDark(ctx)) {
        Palette(
            bg = colour(0.17, 0.022),
            glass = colour(0.255, 0.05, 0.985),
            glassOverBlur = colour(0.25, 0.055, 0.76),
            glassIn = colour(0.95, 0.04, 0.13),
            line = colour(0.95, 0.04, 0.2),
            on = colour(0.95, 0.015),
            soft = colour(0.81, 0.035),
            p = colour(0.84, 0.11),
            onP = colour(0.27, 0.09),
            bad = colour(0.8, 0.12, at = 25.0),
        )
    } else {
        Palette(
            bg = colour(0.975, 0.012),
            glass = colour(0.955, 0.028, 0.985),
            glassOverBlur = colour(0.955, 0.045, 0.62),
            glassIn = colour(1.0, 0.0, 0.55),
            line = colour(1.0, 0.0, 0.7),
            on = colour(0.22, 0.03),
            // Dark enough for clear glass over a black picture.
            soft = colour(0.32, 0.045),
            p = colour(0.47, 0.14),
            onP = Color.WHITE,
            bad = colour(0.4, 0.155, at = 25.0),
        )
    }

    /**
     * The colours of the sliders over a game, by the names that `guest/game_tune.gd` has for them.
     * They are those of the page, which the game cannot read.
     */
    fun overGame(ctx: Context): Map<String, Int> {
        val palette = palette(ctx)
        val isDark = isDark(ctx)
        return mapOf(
            "glass" to if (isDark) colour(0.24, 0.03, 0.86) else colour(0.932, 0.024, 0.86),
            "button" to if (isDark) colour(0.31, 0.04) else colour(0.888, 0.034),
            "on" to palette.on,
            "soft" to palette.soft,
            "accent" to palette.p,
            "on_accent" to palette.onP,
        )
    }

    /** The colours of what lies on another app's page. That app is dark when the phone is. */
    class Page(val back: Int, val front: Int, val mark: Int, val strong: Int, val menu: Int, val onMenu: Int)

    fun page(ctx: Context): Page = if (ctx.isNight()) {
        Page(
            back = colour(0.33, 0.055),
            front = colour(0.95, 0.03),
            mark = colour(0.78, 0.12, 0.42),
            strong = colour(0.8, 0.12),
            menu = colour(0.93, 0.035),
            onMenu = colour(0.25, 0.06),
        )
    } else {
        Page(
            back = colour(0.935, 0.045),
            front = colour(0.27, 0.075),
            mark = colour(0.62, 0.15, 0.36),
            strong = colour(0.47, 0.14),
            menu = colour(0.29, 0.06),
            onMenu = colour(0.97, 0.02),
        )
    }

    private val faces = HashMap<Int, Typeface>()

    /** The page's own typeface. Scripts it lacks fall through to the phone's faces. */
    @Synchronized
    fun face(ctx: Context, weight: Int): Typeface = faces.getOrPut(weight) {
        try {
            val font = Font.Builder(ctx.resources, R.font.mesa_flex)
                .setFontVariationSettings("'wght' $weight")
                .setWeight(weight)
                .build()
            Typeface.CustomFallbackBuilder(FontFamily.Builder(font).build())
                .setSystemFallback("sans-serif")
                .build()
        } catch (err: java.io.IOException) {
            Log.w(TAG, "typeface missing: ${err.message}")
            Typeface.create(Typeface.SANS_SERIF, weight, false)
        }
    }
}
