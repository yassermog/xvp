package com.xvpfoundation.xvp.ui

import android.content.ComponentName
import android.content.Intent
import android.content.IntentFilter
import android.view.accessibility.AccessibilityManager
import android.provider.Settings
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.assert
import androidx.compose.ui.test.assertCountEquals
import androidx.compose.ui.test.assertIsDisplayed
import androidx.compose.ui.test.assertIsSelected
import androidx.compose.ui.test.click
import androidx.compose.ui.test.hasScrollToNodeAction
import androidx.compose.ui.test.hasText
import androidx.compose.ui.test.isSelected
import androidx.compose.ui.test.onNodeWithTag
import androidx.compose.ui.test.onNodeWithText
import androidx.compose.ui.test.percentOffset
import androidx.compose.ui.test.performClick
import androidx.compose.ui.test.performScrollToNode
import androidx.compose.ui.test.performTouchInput
import com.xvpfoundation.xvp.Ad
import com.xvpfoundation.xvp.Cue
import com.xvpfoundation.xvp.Media
import com.xvpfoundation.xvp.PlaybackQueue
import com.xvpfoundation.xvp.PlayerState
import com.xvpfoundation.xvp.Repeat
import com.xvpfoundation.xvp.Track
import com.xvpfoundation.xvp.Tracks
import com.xvpfoundation.xvp.test.SimulatedMedia
import com.xvpfoundation.xvp.ui.Stage.Device
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue
import kotlin.time.Duration.Companion.minutes
import kotlin.time.Duration.Companion.seconds
import org.junit.Rule
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf

@RunWith(RobolectricTestRunner::class)
class PlayerMenuTest {
    @get:Rule internal val stage = Stage()
    private val rule = stage.rule

    private val isLine = SemanticsMatcher.expectValue(SemanticsProperties.Role, Role.RadioButton)

    private fun open(page: MenuPage) {
        stage.button(R.string.xvp_settings).performClick()
        choose(stage.text(page.title))
    }

    private fun choose(line: String) {
        val _ = rule.onNode(hasScrollToNodeAction()).performScrollToNode(hasText(line))
        rule.onNodeWithText(line).performClick()
        stage.wait(1.seconds)
    }

    private fun texts(): List<String> =
        rule.onAllNodes(isLine).fetchSemanticsNodes().map { it.config[SemanticsProperties.Text].first().text }

    private fun goBack() = rule.runOnUiThread { rule.activity.onBackPressedDispatcher.onBackPressed() }

    @Test
    fun itLeadsToAllThereIsToChoose() {
        stage.play(listOf(Films.house, Films.river), device = Device.Tablet)
        stage.button(R.string.xvp_settings).performClick()
        for (page in MenuPage.entries - MenuPage.All - MenuPage.Delay) stage.words(page.title).assertIsDisplayed()
        stage.words(R.string.xvp_subtitle_delay).assertDoesNotExist()
        stage.words(R.string.xvp_automatic_now, "1080p").assertIsDisplayed() // what is chosen now
        stage.words(R.string.xvp_usual_speed).assertIsDisplayed()
    }

    @Test
    fun aQualityCanBeChosenAndLeftToThePlayer() {
        val player = stage.play(device = Device.Tablet).player
        open(MenuPage.Quality)
        assertEquals(listOf("Auto (1080p)", "1080p", "720p", "360p"), texts())
        rule.onNodeWithText("Auto (1080p)").assertIsSelected()
        choose("720p")
        assertEquals("v2", player.state.value.tracks.selectedVideo?.id)
        rule.onAllNodes(isLine).assertCountEquals(0)

        open(MenuPage.Quality)
        rule.onNodeWithText("720p").assertIsSelected()
        choose("Auto")
        assertNull(player.state.value.tracks.selectedVideo)
    }

    @Test
    fun subtitlesHaveAButtonOfTheirOwn() {
        val player = stage.play().player
        stage.button(R.string.xvp_subtitles).performClick()
        stage.words(R.string.xvp_off).assertIsSelected()
        choose("Arabic")
        assertEquals("s2", player.state.value.tracks.currentSubtitles?.id)
        stage.button(R.string.xvp_subtitles).performClick()
        rule.onNodeWithText("Arabic").assertIsSelected()
        choose("Off")
        assertNull(player.state.value.tracks.currentSubtitles)
    }

    @Test
    fun adjustSubtitlesFromTheDelayChosenByTheApp() {
        val player = stage.play(device = Device.Tablet).player
        player.setSubtitleDelay(0.125.seconds)
        stage.button(R.string.xvp_subtitles).performClick()
        rule.onNodeWithText("Subtitle delay").assertDoesNotExist()
        choose("Arabic")
        stage.button(R.string.xvp_subtitles).performClick()
        choose("Subtitle delay")
        rule.onNodeWithText("0.125 seconds later").assertIsSelected()
        choose("1.5 seconds earlier")
        assertEquals((-1.5).seconds, player.state.value.subtitleDelay)
        stage.button(R.string.xvp_subtitles).performClick()
        choose("Subtitle delay")
        choose("3 seconds later")
        assertEquals(3.seconds, player.state.value.subtitleDelay)
        stage.button(R.string.xvp_subtitles).performClick()
        choose("Subtitle delay")
        choose("In sync")
        assertEquals(0.seconds, player.state.value.subtitleDelay)
    }

    @Test
    fun anotherLanguageLeavesTheFirstAlone() {
        val player = stage.play().player
        stage.button(R.string.xvp_subtitles).performClick()
        choose(texts().first { it.startsWith("English") })
        stage.button(R.string.xvp_subtitles).performClick()
        choose("Second language · Arabic")
        assertEquals("s1", player.state.value.tracks.currentSubtitles?.id)
        assertEquals("s2", player.state.value.tracks.secondSubtitles?.id)
    }

    @Test
    fun theSecondCaptionServiceCanBecomeTheFirst() {
        val one = Track.Subtitles("CC1", language = "en", isCaptions = true)
        val two = Track.Subtitles("SERVICE1", language = "fr", isCaptions = true)
        val tracks = Tracks(subtitles = listOf(one, two))
        val player = stage.play(item = SimulatedMedia(tracks = tracks), device = Device.Tablet).player
        fun select(label: String) {
            stage.button(R.string.xvp_subtitles).performClick()
            choose(label)
        }
        select("English (CC)")
        select("Second language · French (CC)")
        assertEquals(two, player.state.value.tracks.secondSubtitles)
        select("French (CC)")
        assertEquals(two, player.state.value.tracks.currentSubtitles)
        assertNull(player.state.value.tracks.secondSubtitles)
        select("Second language · English (CC)")
        assertEquals(one, player.state.value.tracks.secondSubtitles)
        select("Second language · Off")
        assertNull(player.state.value.tracks.secondSubtitles)
        assertEquals(two, player.state.value.tracks.currentSubtitles)
    }

    @Test
    fun tracksWithTheSameNameKeepTheirNumberInBothMenus() {
        val one = Track.Subtitles("1", language = "en")
        val two = Track.Subtitles("2", language = "en")
        val tracks = Tracks(subtitles = listOf(one, two))
        val player = stage.play(item = SimulatedMedia(tracks = tracks), device = Device.Tablet).player
        stage.button(R.string.xvp_subtitles).performClick()
        choose("English (2)")
        stage.button(R.string.xvp_subtitles).performClick()
        rule.onNodeWithText("English (2)").assertIsSelected()
        choose("Second language · English (1)")
        assertEquals(two, player.state.value.tracks.currentSubtitles)
        assertEquals(one, player.state.value.tracks.secondSubtitles)
    }

    @Test
    fun rollingCaptionsDoNotLeaveOldWordsOrRepeatAnIndentedLine() {
        val manager = shadowOf(rule.activity.getSystemService(AccessibilityManager::class.java))
        manager.setTouchExplorationEnabled(true)
        val simulation = stage.play(device = Device.Tablet)
        val spoken = SemanticsMatcher.expectValue(SemanticsProperties.LiveRegion, LiveRegionMode.Polite)
        stage.button(R.string.xvp_subtitles).performClick()
        choose("Read subtitles aloud")
        fun show(text: String) {
            simulation.showCues(listOf(Cue(text, 0.seconds, 3.seconds)))
            stage.wait(1.seconds)
        }
        show("One\nTwo")
        rule.onNodeWithText("One\nTwo").assert(spoken)
        show("Two")
        rule.onNodeWithText("One", substring = true).assertDoesNotExist()
        rule.onAllNodes(spoken).assertCountEquals(0)
        show("  Two\nThree")
        rule.onNodeWithText("Three").assert(spoken)
        manager.setTouchExplorationEnabled(false)
        stage.wait(1.seconds)
        rule.onNodeWithText("  Two\nThree").assert(!spoken)
    }

    @Test
    fun talkBackCanReadNewLinesOfForcedSubtitles() {
        val manager = shadowOf(rule.activity.getSystemService(AccessibilityManager::class.java))
        manager.setTouchExplorationEnabled(true)
        val forced = Track.Subtitles("1", language = "de", isForced = true)
        val tracks = Tracks(subtitles = listOf(forced), currentSubtitles = forced)
        val simulation = stage.play(item = SimulatedMedia(tracks = tracks))
        val spoken = SemanticsMatcher.expectValue(SemanticsProperties.LiveRegion, LiveRegionMode.Polite)
        val first = Cue("Hallo", 0.seconds, 3.seconds)
        simulation.showCues(listOf(first))
        stage.wait(1.seconds)
        rule.onNodeWithText("Hallo").assert(!spoken)
        stage.button(R.string.xvp_subtitles).performClick()
        choose("Read subtitles aloud")
        rule.onNodeWithText("Hallo").assert(spoken)
        val second = Cue("Guten Tag", 1.seconds, 3.seconds)
        simulation.showCues(listOf(first, second, Cue("Good day", 1.seconds, 3.seconds, isSecond = true)))
        stage.wait(1.seconds)
        rule.onNodeWithText("Guten Tag").assert(spoken)
        simulation.showCues(listOf(second))
        stage.wait(1.seconds)
        rule.onNodeWithText("Guten Tag").assert(spoken)
        stage.button(R.string.xvp_subtitles).performClick()
        choose("Stop reading subtitles")
        rule.onNodeWithText("Guten Tag").assert(!spoken)
    }

    @Test
    fun thoseThatEverybodyShouldReadAreNoChoice() {
        val forced = Track.Subtitles("1", language = "de", isForced = true)
        val tracks = Tracks(subtitles = listOf(forced), currentSubtitles = forced)
        stage.play(item = SimulatedMedia(tracks = tracks))
        stage.button(R.string.xvp_subtitles).assertDoesNotExist()
    }

    @Test
    fun soundSpeedAndChaptersCanBeChosen() {
        val player = stage.play(device = Device.Tablet).player
        open(MenuPage.Audio)
        choose("German")
        assertEquals("a2", player.state.value.tracks.currentAudio?.id)

        open(MenuPage.Speed)
        stage.words(R.string.xvp_usual_speed).assertIsSelected()
        choose("1.5×")
        assertEquals(1.5f, player.state.value.speed)

        open(MenuPage.Chapters)
        rule.onNode(isLine and isSelected()).assert(hasText("Arrival"))
        choose("The letter")
        assertTrue(player.position() >= 2.minutes)
    }

    @Test
    fun aSpeedOfTheAppIsInTheListToo() {
        val player = stage.play(device = Device.Tablet).player
        player.setSpeed(1.1f)
        open(MenuPage.Speed)
        assertEquals(
            listOf("0.25×", "0.5×", "0.75×", "Normal", "1.1×", "1.25×", "1.5×", "2×", "2.5×", "3×"),
            texts(),
        )
        rule.onNodeWithText("1.1×").assertIsSelected()
    }

    @Test
    fun thereAreOnlyPagesWithAChoice() {
        fun pages(tracks: Tracks = Tracks(), isLive: Boolean = false) =
            PlayerState(queue = PlaybackQueue(listOf(Films.house)), tracks = tracks, isLive = isLive).menuPages()
        assertEquals(emptyList(), PlayerState().menuPages())
        assertEquals(emptyList(), pages(isLive = true)) // nobody can hear faster than somebody speaks
        val simple = Tracks(video = Films.tracks.video.take(1), audio = Films.tracks.audio.take(1))
        assertEquals(listOf(MenuPage.Speed, MenuPage.Repeat), pages(simple))
        assertEquals(
            MenuPage.entries - MenuPage.All - MenuPage.Delay - MenuPage.Chapters - MenuPage.Playlist,
            pages(Films.tracks),
        )
    }

    @Test
    fun itGoesToAnotherItemOfThePlaylist() {
        val player = stage.play(listOf(Films.house, Films.river), device = Device.Tablet).player
        open(MenuPage.Playlist)
        rule.onNodeWithText("The house at the river").assertIsSelected()
        choose("River")
        assertEquals(1, player.state.value.queue.index)
    }

    @Test
    fun anItemWithoutATitleHasANameOrANumberAndNeverAToken() {
        val names =
            listOf(
                "https://example.com/Night%20Signal.mp4?token=eyJhbGciOi.secret&expires=1767225600" to "Night Signal",
                "https://example.com/live/master.m3u8#t=10" to "master",
                "https://example.com/watch/?token=secret/film.mp4" to "3",
                "content://media/document/video%3A1234" to "4",
                "content://files/document/primary%3AMovies%2FMy%20film.mkv" to "My film",
                "content://files/document/primary%3AMovie%3A%20Part%201.mp4" to "Movie: Part 1",
                "content://files/shared/Movie%3A%20Part%202.mp4" to "Movie: Part 2",
                "/storage/Who? 50% #2.mp4" to "Who? 50% #2",
                "https://example.com/%20.mp4" to "9",
                "data:video/mp4;base64,AAAA/secret" to "10",
            )
        val _ = stage.play(names.map { (uri, _) -> Media(uri) } + Films.river, device = Device.Tablet)
        open(MenuPage.Playlist)
        assertEquals(names.map { (_, name) -> name } + "River", texts())
    }

    @Test
    fun oneItemCanRepeatAndAPlaylistAsAWhole() {
        val player = stage.play(device = Device.Tablet).player
        open(MenuPage.Repeat)
        assertEquals(listOf("Off", "This one"), texts())
        choose("This one")
        assertEquals(Repeat.One, player.state.value.queue.repeat)

        player.updateQueue { it.items + Films.river }
        open(MenuPage.Repeat)
        rule.onNodeWithText("This one").assertIsSelected()
        choose("All")
        assertEquals(Repeat.All, player.state.value.queue.repeat)
    }

    @Test
    fun theLookOfSubtitlesIsChosenInTheSettingsOfAndroid() {
        stage.play(device = Device.Tablet)
        stage.button(R.string.xvp_subtitles).performClick()
        stage.words(R.string.xvp_subtitle_settings).assertDoesNotExist() // nobody there to open them
        goBack()
        stage.wait(1.seconds)

        val page = ComponentName("com.android.settings", "Captions")
        shadowOf(rule.activity.packageManager).run {
            val _ = addActivityIfNotPresent(page)
            val filter = IntentFilter(Settings.ACTION_CAPTIONING_SETTINGS)
            filter.addCategory(Intent.CATEGORY_DEFAULT)
            addIntentFilterForActivity(page, filter)
        }
        stage.button(R.string.xvp_subtitles).performClick()
        choose("Size and style")
        assertEquals(Settings.ACTION_CAPTIONING_SETTINGS, shadowOf(rule.activity).nextStartedActivity.action)
    }

    @Test
    fun anAppHasLinesOfItsOwn() {
        var isReported = false
        val report = PlayerSetting("Report a problem", value = "None yet") { isReported = true }
        stage.play(device = Device.Tablet, settings = listOf(report))
        stage.button(R.string.xvp_settings).performClick()
        rule.onNodeWithText("None yet").assertExists()
        choose("Report a problem")
        assertTrue(isReported)
        rule.onNodeWithText("Report a problem").assertDoesNotExist()
    }

    @Test
    fun backGoesOnePageBackAndThenAway() {
        stage.play(device = Device.Tablet)
        open(MenuPage.Audio)
        stage.button(R.string.xvp_back).performClick()
        stage.wait(1.seconds)
        stage.words(R.string.xvp_quality).assertIsDisplayed()

        rule.onNodeWithText("Audio").performClick()
        stage.wait(1.seconds)
        goBack()
        stage.wait(1.seconds)
        stage.words(R.string.xvp_quality).assertIsDisplayed()
        goBack()
        stage.wait(1.seconds)
        stage.words(R.string.xvp_quality).assertDoesNotExist()
        assertFalse(rule.activity.isFinishing)
    }

    @Test
    fun theControlsStayWhileItIsOpen() {
        stage.play(device = Device.Tablet)
        open(MenuPage.Audio)
        stage.wait(1.minutes)
        assertTrue(stage.controls.isVisible)
        choose("German")
        stage.wait(4.seconds)
        assertFalse(stage.controls.isVisible)
    }

    @Test
    fun aTapBesideItClosesItAndDoesNothingElse() {
        val player = stage.play(device = Device.Tablet).player
        open(MenuPage.Audio)
        rule.onNodeWithTag(Stage.TAG).performTouchInput { click(percentOffset(0.5f, 0.5f)) }
        stage.wait(1.seconds)
        rule.onAllNodes(isLine).assertCountEquals(0)
        assertTrue(stage.controls.isVisible)
        assertTrue(player.state.value.isPlaying)
    }

    @Test
    fun aTapOnItsTitleLeavesItOpen() {
        stage.play(device = Device.Tablet)
        open(MenuPage.Audio)
        stage.words(R.string.xvp_audio).performClick()
        stage.wait(1.seconds)
        rule.onAllNodes(isLine).assertCountEquals(3)
    }

    @Test
    fun anAdClosesIt() {
        val simulation = stage.play(device = Device.Tablet)
        open(MenuPage.Audio)
        simulation.showAd(Ad("ad", index = 0, count = 1))
        stage.wait(1.seconds)
        rule.onAllNodes(isLine).assertCountEquals(0)
        simulation.showAd(null)
        stage.wait(1.seconds)
        rule.onAllNodes(isLine).assertCountEquals(0)
    }

    @Test
    fun anItemWithoutThatPageClosesIt() {
        val simulation = stage.simulation { if (it.id == Films.house.id) Films.film else SimulatedMedia() }
        simulation.player.play(listOf(Films.house, Films.river))
        stage.show(Device.Tablet) { VideoPlayer(simulation.player) }
        stage.wait(1.seconds)
        open(MenuPage.Audio)
        simulation.player.next()
        stage.wait(1.seconds)
        rule.onAllNodes(isLine).assertCountEquals(0)
    }

    @Test
    fun itsTitleIsForScreenReaders() {
        stage.play(device = Device.Tablet)
        open(MenuPage.Speed)
        rule.onNode(SemanticsMatcher.expectValue(SemanticsProperties.PaneTitle, "Playback speed")).assertExists()
    }
}
