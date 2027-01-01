package com.xvpfoundation.xvp.ui

import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.icu.text.MeasureFormat
import android.icu.util.Measure
import android.icu.util.MeasureUnit
import android.net.Uri
import android.provider.Settings
import androidx.annotation.DrawableRes
import androidx.annotation.StringRes
import androidx.compose.runtime.MutableState
import com.xvpfoundation.xvp.Chapter
import com.xvpfoundation.xvp.PlayerState
import com.xvpfoundation.xvp.Repeat
import com.xvpfoundation.xvp.Track
import com.xvpfoundation.xvp.XvpPlayer
import java.io.File
import java.text.NumberFormat
import java.util.Locale
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.DurationUnit

/** The pages of the menu. [All] leads to the others. */
internal enum class MenuPage(@param:StringRes val title: Int, @param:DrawableRes val icon: Int) {
    All(R.string.xvp_settings, R.drawable.xvp_settings),
    Quality(R.string.xvp_quality, R.drawable.xvp_quality),
    Subtitles(R.string.xvp_subtitles, R.drawable.xvp_subtitles),
    Delay(R.string.xvp_subtitle_delay, R.drawable.xvp_subtitles),
    Audio(R.string.xvp_audio, R.drawable.xvp_audio),
    Speed(R.string.xvp_speed, R.drawable.xvp_speed),
    Chapters(R.string.xvp_chapters, R.drawable.xvp_chapters),
    Playlist(R.string.xvp_playlist, R.drawable.xvp_playlist),
    Repeat(R.string.xvp_repeat, R.drawable.xvp_repeat),
}

/** One line of a page. */
internal class Choice(
    val text: String,
    /** Null if it is not one of several to choose from. */
    val isSelected: Boolean? = null,
    val detail: String? = null,
    @param:DrawableRes val icon: Int? = if (isSelected == true) R.drawable.xvp_selected else null,
    /** Where the line leads to. Null closes the menu. */
    val page: MenuPage? = null,
    /** Does what the line says. */
    val choose: () -> Unit = {},
)

/** The pages with something to choose. An ad has none, and neither has a film that cannot play. */
internal fun PlayerState.menuPages(canSpeak: Boolean = false): List<MenuPage> =
    buildList {
        if (ad != null || media == null || error?.canRetry == false) return@buildList
        if (tracks.video.size > 1) add(MenuPage.Quality)
        if (tracks.subtitles.any { !it.isForced || canSpeak }) add(MenuPage.Subtitles)
        if (tracks.audio.size > 1) add(MenuPage.Audio)
        if (!isLive) add(MenuPage.Speed)
        if (chapters.isNotEmpty()) add(MenuPage.Chapters)
        if (queue.items.size > 1) add(MenuPage.Playlist)
        if (!isLive) add(MenuPage.Repeat)
    }

/** What the pages offer for [state], in the words of the viewer. */
internal class MenuChoices(
    private val context: Context,
    private val player: XvpPlayer,
    private val state: PlayerState,
    private val chapter: Chapter?,
    private val settings: List<PlayerSetting>,
    private val spoken: MutableState<Boolean>? = null,
) {
    private val locale = context.resources.configuration.locales[0]
    private val tracks = state.tracks

    fun of(page: MenuPage): List<Choice> =
        when (page) {
            MenuPage.All -> all()
            MenuPage.Quality -> qualities()
            MenuPage.Subtitles -> subtitles()
            MenuPage.Delay -> delays()
            MenuPage.Audio -> audio()
            MenuPage.Speed -> speeds()
            MenuPage.Chapters -> chapters()
            MenuPage.Playlist -> playlist()
            MenuPage.Repeat -> repeats()
        }

    private fun all(): List<Choice> {
        val pages =
            state.menuPages(spoken != null).map { page ->
                val chosen = of(page).find { it.isSelected == true }?.text // to see it without going there
                Choice(context.getString(page.title), detail = chosen, icon = page.icon, page = page)
            }
        return pages + settings.map { Choice(it.title, detail = it.value, icon = it.icon, choose = it.onClick) }
    }

    private fun qualities(): List<Choice> {
        val current = tracks.currentVideo?.takeIf { tracks.selectedVideo == null }
        val automatic =
            if (current == null) context.getString(R.string.xvp_automatic)
            else context.getString(R.string.xvp_automatic_now, name(current))
        return listOf(Choice(automatic, tracks.selectedVideo == null) { player.selectVideo(null) }) +
            tracks.video.map { Choice(name(it), it.id == tracks.selectedVideo?.id) { player.selectVideo(it) } }
    }

    private fun subtitles(): List<Choice> {
        // Forced ones come by themselves, also while subtitles are off.
        val current = tracks.currentSubtitles?.takeIf { !it.isForced }
        val off = Choice(context.getString(R.string.xvp_off), current == null) { player.selectSubtitles(null) }
        val all = tracks.subtitles.filter { !it.isForced }
        // Number names before leaving the first track out of the second list.
        val labels = mutableMapOf<String, String>()
        for ((title, same) in all.groupBy(::name)) {
            same.forEachIndexed { at, track ->
                labels[track.id] = if (same.size == 1) title else String.format(locale, "%s (%d)", title, at + 1)
            }
        }
        fun title(track: Track.Subtitles) = labels[track.id] ?: name(track)
        val second = if (current == null) emptyList() else player.availableSecondSubtitles()
        return buildList {
            if (all.isNotEmpty()) add(off)
            all.forEach { track -> add(Choice(title(track), track.id == current?.id) { player.selectSubtitles(track) }) }
            if (second.isNotEmpty()) {
                val label = context.getString(R.string.xvp_second_language)
                val chosen = tracks.secondSubtitles
                add(Choice("$label · ${off.text}", chosen == null) { player.selectSecondSubtitles(null) })
                second.forEach { track ->
                    add(Choice("$label · ${title(track)}", track.id == chosen?.id) { player.selectSecondSubtitles(track) })
                }
            }
            if (current != null) {
                val page = MenuPage.Delay
                add(Choice(context.getString(page.title), detail = delay(state.subtitleDelay), page = page))
            }
            spoken?.let {
                val label = if (it.value) R.string.xvp_stop_reading_subtitles else R.string.xvp_read_subtitles
                add(Choice(context.getString(label)) { it.value = !it.value })
            }
            look()?.let { add(it) }
        }
    }

    /** How subtitles look is chosen once for all apps, in the settings of Android. Null if they have no such page. */
    private fun look(): Choice? {
        val intent = Intent(Settings.ACTION_CAPTIONING_SETTINGS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        if (intent.resolveActivity(context.packageManager) == null) return null
        return Choice(context.getString(R.string.xvp_subtitle_settings), icon = R.drawable.xvp_settings) {
            context.startActivity(intent)
        }
    }

    private fun audio(): List<Choice> =
        tracks.audio.map { Choice(name(it), it.id == tracks.currentAudio?.id) { player.selectAudio(it) } }

    private fun speeds(): List<Choice> =
        (Speeds + state.speed).distinct().sorted().map {
            val text = if (it == 1f) context.getString(R.string.xvp_usual_speed) else it.asSpeed(context, locale)
            Choice(text, it == state.speed) { player.setSpeed(it) }
        }

    private fun delays(): List<Choice> =
        ((-6..6).map { (it * 500).milliseconds } + state.subtitleDelay).distinct().sorted().map {
            Choice(delay(it), it == state.subtitleDelay) { player.setSubtitleDelay(it) }
        }

    private fun delay(offset: Duration): String {
        if (offset == Duration.ZERO) return context.getString(R.string.xvp_in_sync)
        val amount = Measure(offset.absoluteValue.toDouble(DurationUnit.SECONDS), MeasureUnit.SECOND)
        val numbers = android.icu.text.NumberFormat.getInstance(locale).apply { maximumFractionDigits = 9 }
        val text = MeasureFormat.getInstance(locale, MeasureFormat.FormatWidth.WIDE, numbers).format(amount)
        return context.getString(if (offset.isNegative()) R.string.xvp_earlier else R.string.xvp_later, text)
    }

    private fun chapters(): List<Choice> =
        state.chapters.map { Choice(it.title, it == chapter, it.start.asClock(locale)) { player.seekTo(it.start) } }

    private fun playlist(): List<Choice> =
        state.queue.items.mapIndexed { at, item ->
            val name = item.title ?: nameIn(item.uri) ?: NumberFormat.getInstance(locale).format(at + 1)
            Choice(name, at == state.queue.index, item.artist) { player.skipTo(at) }
        }

    private fun repeats(): List<Choice> {
        val all = if (state.queue.items.size > 1) R.string.xvp_repeat_all else null
        return listOfNotNull(
            Choice(context.getString(R.string.xvp_off), state.queue.repeat == Repeat.Off) {
                player.setRepeat(Repeat.Off)
            },
            Choice(context.getString(R.string.xvp_repeat_one), state.queue.repeat == Repeat.One) {
                player.setRepeat(Repeat.One)
            },
            all?.let {
                Choice(context.getString(it), state.queue.repeat == Repeat.All) { player.setRepeat(Repeat.All) }
            },
        )
    }

    private fun name(track: Track) = track.displayName(context)
}

/**
 * The name of the file that an address leads to, without its ending. Null if there is none. What follows the path can hold
 * a token, so nobody may see it.
 */
private fun nameIn(address: String): String? {
    if (address.startsWith("/")) return File(address).name.withoutEnding().ifBlank { null }
    val uri = Uri.parse(address)
    val last = Uri.decode(uri.encodedPath?.substringAfterLast('/')) ?: return null
    if (uri.scheme != ContentResolver.SCHEME_CONTENT) return last.withoutEnding().ifBlank { null }
    // Other apps have codes for their files, such as "video:1234". Only an ending shows that it is a name.
    // A document starts with its storage, such as "primary:Movies/Film.mp4". Any other colon is part of the name.
    val isDocument = uri.pathSegments.let { it.getOrNull(it.size - 2) == "document" }
    val file = (if (isDocument) last.substringAfter(':') else last).substringAfterLast('/')
    return file.withoutEnding().takeIf { it != file && it.isNotBlank() }
}

/** Leaves out ".mp4" and the like, but not the end of "Vol. 2". The names of open files are made in the same way. */
private fun String.withoutEnding(): String {
    val ending = substringAfterLast('.', "")
    val isEnding = ending.length in 2..4 && ending.all { it in 'a'..'z' || it in 'A'..'Z' || it in '0'..'9' }
    return if (isEnding && ending.any { !it.isDigit() }) dropLast(ending.length + 1) else this
}

/** What a viewer can choose from. An app can set others. */
internal val Speeds = listOf(0.25f, 0.5f, 0.75f, 1f, 1.25f, 1.5f, 2f, 2.5f, 3f)

/** Such as 1.5×. */
internal fun Float.asSpeed(context: Context, locale: Locale): String =
    context.getString(R.string.xvp_speed_value, NumberFormat.getInstance(locale).format(this))
