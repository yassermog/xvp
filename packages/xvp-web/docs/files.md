# Files, tracks and subtitles

What is in a file, what the viewer can choose from it, and the decoders behind it. `player` comes from [`createPlayer`](../README.md#the-engine-alone).

## Files, chapters and captions

Use `await player.probe(fileOrURL, signal)` to check a finite file without changing playback.
Each player accepts up to four concurrent probes. Additional probes reject
with a RangeError until a slot is free.
It reads the header, checks decoder availability and returns dimensions, frame rate,
duration, chapters and tracks. Use the returned stream indexes, which can be sparse.
Pass `{ software: true }` in the options of `open` to require FFmpeg for files.
Once the header of a file is read, `player.info` holds the same description of it. Some formats
leave out the [tags and the cover](#descriptive-tags-and-album-art), which only `probe` always
reads.

### Decoder modules

XVP decodes with the browser where it can. Software decoding comes in modules that load only when
a file needs them:

| Module     | Loads for                                                                             |
| ---------- | ------------------------------------------------------------------------------------- |
| `reader`   | Reading most files that are not MP4, QuickTime, Matroska, WebM or AVI                 |
| `decoders` | MPEG-4 video (Xvid, DivX), AC-3 and Enhanced AC-3 that the browser cannot decode      |
| `ffmpeg`   | Other common formats the browser cannot decode, such as DTS, ProRes or MPEG-2         |
| `extra`    | Older, professional and game formats, screen recordings, tracker music, MIDI and AVS3 |
| `av2`      | AV2 video                                                                             |

`decoders` holds XVP's own decoders and is 81 KB to download. FFmpeg takes over what they do not
know, such as MPEG-4 video with data partitioning.

AC-4 and MPEG-H sound play only in streams, where the browser itself decodes them. AV2 decodes in software at
standard-definition sizes. Expect 720p to drop frames on most computers.

MIDI files hold notes and no sound. A small built-in set of instruments plays them. For better
sound, choose a SoundFont of up to 96 MB before you open the file:

```ts
import { setSoundFont } from 'xvp-web'

await setSoundFont('/sounds/general-midi.sf2')
await player.open('/music/tune.mid')
```

### Play without FFmpeg

The modules above contain FFmpeg, which helps with rare formats. An application that does not
need them can turn it off for the page, before it opens anything:

```ts
import { setFFmpeg } from 'xvp-web'

setFFmpeg(false)
```

XVP then never requests one of its files. These still play as before:

- MP4, QuickTime, Matroska, WebM and AVI files with codecs that the browser decodes
- MPEG-4 video (Xvid, DivX), AC-3 and Enhanced AC-3 sound in these files, for which XVP has its own
  decoders
- HLS, DASH and live streams with codecs that the browser decodes, and MP3 radio. HLS segments in
  MPEG-TS need H.264 pictures, AAC sound or both.
- Text captions and seek previews

Of the 24 files in the format comparison of XVP, 12 play whole in Chrome on a Mac, 3 play without
their sound, and 9 do not play. Other browsers decode other codecs, so test the ones that you
support. FFmpeg is needed for:

- FLV, WMV, MXF, and files (not streams) in MPEG-TS or MPEG-PS
- AVI files without an index, or with an older codec such as MS-MPEG-4 or Motion JPEG
- Music files such as MP3, WAV, FLAC, Ogg and MIDI
- Codecs that the browser does not decode, such as MPEG-2, ProRes, DTS and TrueHD, and plain PCM
  sound in QuickTime files
- Long MP4 files in many fragments that do not say when each of them begins, or where the sound
  or the picture comes very late or never, if they lie on a server
- Chapters of an MP4 file that only a text track names. The film plays without them.
- Bitmap subtitles, reverse playback, inverse telecine, tone mapping, `{ software: true }`,
  `decodeFile` and `prepareAudioSequence`
- MPEG-TS broadcasts, and MPEG-TS segments with HEVC or with interlaced pictures in two halves

`open` then fails with an `XvpError` whose code is `unsupported` and whose message names the
reason. If only the sound needs FFmpeg, the pictures play and `playback.message` says what is
missing. `playback.subtitleError` does so for a subtitle track. XVP cannot tell a damaged or
encrypted file from one that only FFmpeg reads, so those get the same message.

Your site can leave these eight files out, 24 MB in total or about 10 MB compressed. All LGPL code
of the package is in them:

- `reader.mjs` and `reader.wasm`
- `ffmpeg.mjs` and `ffmpeg.wasm`
- `extra.mjs` and `extra.wasm`
- `av2.mjs` and `av2.wasm`

If you serve the package itself, delete them from `assets/`, and delete the folder `codecs/` and
`codec-notice.html`, which only accompany them. A bundler such as Vite copies them with a hash in
their names, so delete them from its output:

```sh
rm dist/assets/{reader,ffmpeg,extra,av2}-*.{mjs,wasm}
```

Keep every other file, including the workers, `xvp_bg.wasm`, `files_bg.wasm`, `decoders_bg.wasm`,
`downloads_bg.wasm` and `RUST-NOTICES.txt`.

### Descriptive tags and album art

```ts
const info = await player.probe(file, signal)
heading.textContent = info.tags?.title ?? file.name
if (info.artwork) {
  const url = URL.createObjectURL(info.artwork)
  const image = new Image()
  image.alt = ''
  image.src = url
  try {
    await image.decode()
    if (!signal.aborted) cover.replaceChildren(image)
  } finally {
    URL.revokeObjectURL(url)
  }
}
```

Clear the previous cover and abort its signal when replacing a source.
Treat all tags as untrusted text. The optional `tags` object reports
container title, artist, album, album_artist, composer, genre, date, track,
disc and copyright when present. Each field uses up to 512 source bytes.
Control characters and bidirectional formatting controls become spaces.
Tag names and availability depend on the container reader.

`artwork` is an optional Blob with the original compressed bytes of one
attached JPEG or static PNG. Images over 2 MiB, over 4096 pixels on either
axis or over 8,388,608 pixels in area are excluded. Header inspection does
not guarantee the image decodes. Handle a rejected decode and keep audio
available. Embedded image metadata may include private information. Keep
the bytes local unless the user chooses to share them. SDK playback does
not request a copy of the image. Call `probe` to retrieve it separately.

### Camera angles in a file

For synchronized cameras in the same container, `probe().video` lists the
embedded picture streams and excludes attached cover art. During managed
playback `player.tracks.list` includes video choices when the file has more than
one. The player exposes them under **Tracks → Camera angle**.

```ts
await player.open(file, { protocol: 'file' })
const views = player.tracks.list.filter((track) => track.kind === 'video')
const side = views.find((view) => view.label.startsWith('Side'))
if (side) await player.tracks.select('video', side.index)
```

Pass `null` to return to the first video stream. Track selection checks the
new headers before replacing readers. It retains the latest position, play
intent, selected soundtrack and delay. Switching can briefly buffer. The
promise resolves when the selection is accepted. Wait for the next picture
before inspecting the canvas. Thumbnails and reverse playback follow the
selected view. A later selection or source change cancels a pending probe.
An invalid index leaves the current view intact. Decoder errors after a
switch use the usual software fallback and may end playback. Use aligned
streams on the same timeline. The player cannot infer camera alignment
from track names or correct mismatched edits.

### Browser output for MP4

For a trusted local MP4, choose browser presentation explicitly with
`await player.open(file, { output: 'browser' })`. The same setting takes the
public URL of an MP4, see [receiver controls](controls.md#browser-receiver-controls).
Queue entries accept it as `options.output`. A local input
must be a finite MP4 with a file type box. Use a `video/mp4` Blob or File
for video and `audio/mp4` for audio only. XVP checks for a picture on the
video route and rejects a picture on the audio-only route. An audio-only
source has no snapshot or picture-in-picture output. Custom readers, adaptive preferences, DRM, request
options and forced software decoding are incompatible. The browser decides
which tracks it can play. A first picture cannot guarantee audible sound or
continuous playback. Unsupported input fails without a network retry.

Managed files have a decoded picture budget of 4096 × 2304 pixels in
total. A supported browser can handle a larger local MP4, including some
7680 × 4320 HEVC clips, through its own video element. For a visible local
video preview, XVP allows up to 250 ms after data arrives for the first
video frame callback, including on smaller files. The browser owns decoding and memory. This route
has no guaranteed hardware acceleration, sustained 8K frame rate or
managed fallback above the picture budget.

Rust still owns play intent, pause, replay and queue advancement. Browser
file output uses a video element for demuxing, decoding, timing and display.
`playback.decoder` reports `Browser file`. Browser quality counters can
include frames awaiting presentation. You can seek, use sidecar subtitles
and capture the current video picture once a seek finishes. Section repeat
depends on page callbacks and can overshoot while the page is busy.

For chapters, embedded tracks, precise frame stepping, thumbnails, EQ or
audio delay, use the default output or switch back on the same item.

```ts
await player.output.useManaged()
player.pause()
const alternate = player.tracks.list.filter((track) => track.kind === 'audio')[1]
if (alternate) await player.tracks.select('audio', alternate.index)
```

The switch releases the element before opening the managed decoders. It
keeps the queue index, sidecar, section, playback intent and latest seek.
Pause during the switch to prevent resuming. You can also call this after
a browser decoder error to retry the local file from its last position,
paused. The switch can fail if XVP cannot decode the tracks. Opening a new
source or destroying the player cancels it. Replaying a queue entry uses
its original options. Use `probe` independently for metadata.

`await player.output.useBrowser()` goes the other way and hands a managed MP4
to the browser's own player at the same position, rate, volume and play
state. Use it to reach a Cast or AirPlay receiver, or to let the browser pass
Dolby and DTS sound to a receiver unchanged. The browser and the operating
system decide whether sound is passed through, and a page cannot observe it.
A source with custom request settings, or a receiver that needs another copy,
takes a public HTTPS URL as its argument. If the browser cannot play the file,
XVP continues from the same position and the call rejects. Call it from a
click: Safari does not start a new player without one.

AV1 files can fall back to dav1d even without browser AV1 decoding.

For short elementary H.264, HEVC, MPEG-4 Part 2, MPEG-1/2 video, LOAS,
TrueHD and AMR streams, a missing or bitrate-derived duration triggers a
full packet scan in the software worker. This can read the entire file,
including for a URL. Rust limits the scan to 16 MiB, 120,000 packets and
15 minutes of media. Each packet needs a positive duration and raw video
needs a frame rate from the bitstream. Seeking decodes from the start
without sending preroll to the display. Use a seekable container for
longer recordings or content without timing information.

For a nonfragmented MP4 with one video track, the probe can recover a
presentation timeline longer than its decode timeline. Rust checks the
[composition offsets](https://developer.apple.com/documentation/quicktime-file-format/composition_offset_atom),
sample counts, decode durations, and a single normal-speed edit against
the movie and track durations. It inspects at most 16 existing reads
totalling 2 MiB, with a 1 MiB movie box limit. Missing or conflicting
metadata leaves the demuxer's estimate in place. This check issues no
additional media requests.

For audio files, `probe()` reports `audioOnly: true`, the primary audio codec and
zero width, height and frame rate. Use `player.playback.audioOnly` to hide picture
controls. Seeking, playlists, equalization and repeat work without a picture.
Attached artwork does not count as a video track. Frame stepping and Picture
in Picture are unavailable, and `snapshot()` rejects.

```ts
await player.open(file)
const audio = player.tracks.list.find((track) => track.language === 'fra')
if (audio) await player.tracks.select('audio', audio.index)
if (player.chapters.length > 1) player.seek(player.chapters[1].start)
if (player.subtitles.list.length) player.subtitles.select(player.subtitles.list[0].index)
player.subtitles.setDelay(0.25)
player.subtitles.setStyle({ size: 24, announce: true })
```

`skip(seconds)` accepts negative jumps. `seek(player.duration / 2)` seeks halfway through a file.
Audio changes restart decoding at the current position and retain play or pause intent.
Selecting a separate subtitle track in the file opens an independent reader.
This includes the CC1 channel of QuickTime closed-caption tracks (`c608`) and
the first subtitle page in a DVB teletext track.
For CC1, a seek replays the commands in that track from the start. Other
tracks read up to 15 seconds of preceding data, so a seek can miss an
unusually long cue.

When WebCodecs plays a recording with CEA-608 or CEA-708 in the AVC, HEVC or MPEG-2
video, the subtitle list grows as services show text. Select one by its identifier,
for example `subtitles.selectService('CC1')`. The player reads the captions from
the same video packets, in presentation order. With a service selected, a
seek outside the recent history scans the missing compressed packets for
earlier caption commands. Playback can resume before the scan finishes.
If captions are off, that scan waits until you select a service, even
while paused. A long backward seek may read from the start of the file.
Switching video angles
clears services from the previous angle. Switching to software video decoding
also clears them, since that decoder does not discover services.

For two languages, select a subtitle track or load a subtitle file. Then pass an index
from `subtitles.availableSecond` to `subtitles.selectSecond(index)`. When
`subtitles.canLoadSecond` is true, `subtitles.loadSecond(document)` adds a second
language from a file. You can pair two tracks in a recording, a track and a file
in either order, or two files. For HLS and DASH, pair two subtitle renditions, two
CEA services from the video, or one of each in either order.

The two languages share a delay. The second appears above ordinary dialogue in
smaller type. Its cues have `secondary: true`. Screen readers announce only the
first language. Use `subtitles.selectSecond(null)` to clear the second language,
`subtitles.select(null)` to clear a primary track or `subtitles.load(null)` to
clear a primary file.

Captions take a `size` in pixels, or any CSS length. With `container-type: inline-size` on
an element around the player, `clamp(15px, 2.5cqw, 42px)` lets them grow with it.

### Screen-reader captions

Turn on **Read by screen readers** in the subtitle settings of `<xvp-player>`, or
pass `announce: true` to `subtitles.setStyle`. The polite live region receives
each newly active phrase once per language. When cues overlap, an
unchanged phrase stays in place. It can be announced again after it
expires. Embedded and adaptive text includes a canonical language tag
when available. Sidecars without language metadata inherit the page's
language. Actual speech depends on the browser and assistive technology.

Use `{ hidden: true, announce: true }` to draw your own visuals while
keeping XVP's announcements. Hide that additional visual copy from
assistive technology to avoid duplicate text. Pass `{}` to restore
the visible overlay and disable automatic announcements.

### Image subtitles in files

Select a PGS, DVD or DVB track by index on a managed file. Its worker loads
the software decoder independently of the video decoder. The player places
each image relative to the fitted picture. A later display or clear event
replaces the preceding image. Subtitle delay and hiding affect both the
image and any text sidecar. Plain dialogue moves above images in the lower
half of the viewport when space permits. With two image tracks, the player
moves the second above the first if they would overlap, reducing their size
when needed. Authored WebVTT positions can
still overlap the bitmap. Only text appears in `playback.activeCues` or
screen-reader announcements. Use a transcript or text track for accessibility.

The tested profile is a Matroska file with a 720×480 subtitle canvas.
An event accepts up to 32 rectangles and 8 MiB of decoded data. The queue
holds at most 64 events and 32 MiB. Check `playback.subtitleError` on
unreadable tracks, then select another track or disable it. Missing canvas
dimensions, incomplete state after a seek, palette updates in isolation,
rotated video and disc menus are outside this profile.

### Streaming subtitles

After `open()`, use the same menu for Rust-managed HLS and DASH. Select by
language or label after each new source opens. The index is local to that
source. Text is off by default, including tracks marked `forced`.

```ts
await player.open(url, { protocol: 'dash' })
const track = player.subtitles.preferred(navigator.languages)
if (track) player.subtitles.select(track.index)
```

`preferred()` finds the track that suits a viewer best. It knows that `eng` is `en`, and that
who reads `zh-CN` may not read `zh-TW`. `preferred(languages, true)` finds the one that
everybody should read, such as the words of an alien. The [finished player](xvp-player.md)
shows that one by itself.

- HLS reads clear WebVTT playlists and a subset of [fragmented
  IMSC1](https://developer.apple.com/streaming/hls-authoring-specification-for-apple-devices.html)
  in the master's `SUBTITLES` groups. Use an `EXT-X-MAP` initialization
  section for `stpp` samples, with TTML cues on the media timeline.
  The player follows [WebVTT timestamp maps](https://www.rfc-editor.org/rfc/rfc8216#section-3.5)
  across clock wrap and discontinuities. The audio and video segments
  supply the actual clock. Subtitle playlists may have independent sequence
  numbers. Live playlists need matching presentation edges on first join.
  Use complete segments. Text parts and encrypted text are unsupported.
- HLS [closed-caption groups](https://www.rfc-editor.org/rfc/rfc8216#section-4.3.4.1)
  and DASH `Accessibility` declarations on the video adaptation can advertise
  caption services. Select a `cea608` (CC1–CC4) or `cea708` (SERVICE1–SERVICE63) track by
  index or call `player.subtitles.selectService('SERVICE1')` after opening the stream.
  Read `track.instreamId` in `player.subtitles.list` for the exact advertised ID.
  Use `player.subtitles.selectService(null)` to turn the selection off. A missing
  or ambiguous ID raises a RangeError and preserves the previous selection.
  For duplicate IDs in distinct rendition groups, use `subtitles.select(index)`.
  Rust reads registered GA94 messages from clear AVC or HEVC video
  in mapped fragmented MP4, including compatible TS remux output. The
  player can switch services while paused without another video request.
  The overlay positions CEA-608 text by row and column. CEA-708 appears
  as horizontal dialogue. Broadcast styling, 708 window placement, delay
  effects and multibyte P16 glyphs are outside this subset.

  Extraction requires one video track with fragment-relative offsets,
  one media data box per fragment, at most 2 MiB of initialization data
  and 16 MiB per media append. Unsupported input clears the screen while
  video continues. The player retains up to 8,192 screen changes or 2 MiB
  of text and keeps up to 8,192 caption triples from 128 recent segments
  for seeks. A seek outside that history may miss a caption that started
  before the first fetched segment. A discontinuity resets the decoders.

- DASH supports standalone WebVTT and media-time TTML documents, segmented
  text and single-track fragmented MP4 with `wvtt` or `stpp`. Both DASH and
  HLS can carry IMSC text and embedded PNG images in `stpp`. The MP4 subset
  requires an initialization segment, contiguous sample data and
  fragment-relative addressing. Edit lists and encrypted text are unsupported.
  A live MPD can add a rendition on reload.
- Each selected rendition uses the source's request policy and keeps the current segment,
  at most one segment ahead and one initialization section. Each segment
  plus initialization data is limited to 2 MiB. Switching languages or
  turning text off cancels the old requests. A failed subtitle request
  sets `player.playback.subtitleError`. Video continues and a later valid
  segment can recover. A rolling HLS subtitle playlist backs off after a
  failed refresh and retries. Select the track again to retry immediately.

These controls apply to manifests processed by XVP through Media Source.
The native HLS fallback leaves rendition handling to the browser.
For streams, XVP reads only services advertised in the manifest. For recordings
played through WebCodecs, XVP discovers them during playback.

### External subtitles

For Blu-ray picture subtitles (`.sup`), pass the file bytes to
`player.subtitles.load(await file.arrayBuffer())`. XVP indexes up to 32 MiB and
20,000 display sets, including clears. It unpacks only the current screen.
These images keep their own colors and placement. They also appear in Picture in
Picture when XVP draws the video. A browser's own floating video can show only
the tracks that the browser supports.

For any source, call `subtitles.load(document)` with a text file of up to 2 MiB and
20,000 cues. This track can play alongside embedded or streaming text. XVP reads SRT, WebVTT,
ASS, SSA and TTML, and the older MicroDVD, SubViewer, SAMI, Scenarist (SCC), MPL2, VPlayer,
JacoSub, MPSub, AQTitle, PowerDivX, Phoenix, DVDSubtitle, DKS, RealText and SBV formats.
Pass bytes instead of text when the encoding is unknown. XVP uses the byte order mark, then
tries UTF-8, then the code page of the supplied language or the browser language.
The second argument names the encoding. The third gives the language for decoding
and speech. `loadSecond` accepts the same arguments for text.
Use `subtitles.load(null)` to clear it. Positive delays show subtitles later.
Rust turns supported emphasis into bounded ranges over plain text. The overlay
renders bold, italic, underline, strike-through and speaker colors.
An explicit `color` in `setStyle()` overrides speaker colors. Set `edge` to
`'shadow'` or `'outline'` to help text stand out. The renderer preserves plain
text after the first 64 styled ranges in a cue.

To honor ASS and SSA styles and animation, enable `authored`. To allow the browser
to load fonts from a selected Matroska ASS or SSA track, also enable
`embeddedFonts`. Only enable fonts for trusted media you have permission to
use. Both options default to false in the SDK and persist across sources. The player element enables `authored` by default.

```ts
player.subtitles.setStyle({ authored: true, embeddedFonts: true })
player.subtitles.select(track.index)
// Restore the default style and unregister any attached fonts.
player.subtitles.setStyle({})
```

The overlay reads named styles, primary color, emphasis, size and keypad
alignment. It handles leading `\pos`, `\an`, `\fs`, `\fn`, `\c` and `\1c`
overrides, outlines, shadows and opacity. Movement (`\move`), fades (`\fad` and
`\fade`), style transitions (`\t`), horizontal and vertical scale and rotation
follow the media clock. Karaoke (`\k`, `\K`, `\kf` and `\ko`) fills the syllables
in time with the line. Explicit sign positions remain when
you turn off `authored`. Inspect `playback.activeCues[i].appearance` for the requested
family and whether an attachment matched. The family is untrusted metadata.
The player uses generated CSS names, never downloads a font by name and
keeps sidecars separate from attachments. Missing or rejected fonts use
the host fallback. Track changes and shutdown release registered faces.

The worker accepts a script header up to 256 KiB and at most four single-face
TrueType or OpenType attachments up to 2 MiB each and 4 MiB total. Matching
uses Windows Unicode family records and one face per family. Font collections,
embedded sidecar data, exact script margins, vector drawings and 3D rotations
are outside this subset.

[TTML](https://www.w3.org/TR/ttml2/#timing) supports parallel
media timing on `body`, nested `div`, `p` and `span`. Set `begin`, `end`
or `dur` with `HH:MM:SS` (optional fractional seconds) or an offset in
`h`, `m`, `s` or `ms`. A parent can supply the end time. Use `br` for line
breaks. Inline `tts:fontWeight` and `tts:fontStyle` support bold and italic.
For documents in the TTML namespace, the [media clock](https://www.w3.org/TR/ttml2/#time-expression)
also supports frame and tick offsets (`15f`, `45000t`) and frame clocks
such as `00:00:04:14.1`. The last number is a subframe index. Use
`ttp:frameRate`, `ttp:frameRateMultiplier`, `ttp:subFrameRate` and
`ttp:tickRate` in the TTML parameter namespace. With 30 frames per
second and a multiplier of `1000 1001`, 30 frames take 1.001 seconds.
A declared tick rate overrides the default of one tick per subframe
when a frame rate is explicit, or one tick per second otherwise.

Rate components must be positive 32-bit integers. The combined clock
scale and frame multiplier must fit in 64 bits. Times are bounded at
1,000 hours. The parser rejects DTDs, sequential timing, wall clocks,
drop frame modes and invalid frame indices. An invalid replacement leaves
the current track intact.

Define named styles with `xml:id` on `head/styling/style`. The reader
applies [style references](https://www.w3.org/TR/ttml2/#semantics-style-resolution)
in order and then uses inline properties. Inherited bold and italic can
be reset with `normal`. For `tts:textDecoration`, use `underline`,
`lineThrough`, `noUnderline`, `noLineThrough` or `none`.
The reader accepts at most 256 style definitions, 32 references per
element, 32 levels in a chain and 128 UTF-8 bytes per identifier.
It rejects missing, duplicate and circular style definitions.

For horizontal text, define up to 128 named regions in `head/layout`.
Give each `region` an `xml:id` and set `tts:origin` and `tts:extent` in
percentages, cells, or pixels with a pixel extent on the root, either inline or through named styles. For example, a region
with origin `10% 12%` and extent `70% 20%` starts one tenth of the way
across the fitted video and spans 70% of its width. Select it with
`region` on `body`, `div` or `p`. A nearer selection overrides its parent.

On a region, [display alignment](https://www.w3.org/TR/ttml2/#style-attribute-displayAlign)
supports `before`, `center` and `after`. The renderer anchors the top,
middle or bottom of the measured text block within the requested height.
Set `tts:textAlign` to `start`, `end`, `center`, `left` or `right`.
Paragraph alignment overrides the region default. Collision handling can
move boxes. Missing regions, unsupported units, vertical writing modes and
rectangles outside the picture fall back to ordinary dialogue. Text can
grow beyond the requested height. Fixed clipping, per-span regions, region
timing, padding, animation and overlines remain outside this subset.

For image-only IMSC subtitles, supply a PNG in a timed region as embedded data
or as an MP4 subsample in an `stpp` track. The browser decodes the PNG at
its original size and scales it to the region on the fitted picture. A broken
image does not stop the next one. XVP fetches no images named by a URL.

Timed spans split a paragraph into at most 64 intervals. Each paragraph
allows 16 KiB of text. Limits on XML nodes, nesting, processing work and
expanded text also apply. A silent TTML segment may contain no cues.

WebVTT percentage positions, line anchors, cue sizes and vertical directions
use the fitted picture rectangle. For [numbered lines](https://www.w3.org/TR/webvtt1/#webvtt-cue-line),
`line:0` selects the first line and `line:-1` the last. Offsets follow the
measured line height and writing direction, including vertical columns.
Cues sharing the same anchor, line, direction
and size stack together. Ordinary dialogue stays above the player controls.
When positioned boxes overlap, Rust keeps dialogue and earlier boxes in
place, then moves later boxes to the nearest free line. Vertical writing
moves across columns. If no line fits, the renderer also tries moving
along the line. Crowded pictures can still have partial overlap. Layout
updates during a pause when text wraps or the picture changes size.

The [WebVTT alignment settings](https://www.w3.org/TR/webvtt1/#webvtt-cue-text-alignment)
`left` and `right` stay fixed. `start` and `end` follow text direction.
An explicit `position:50%,center` keeps the box centered independently
of the text inside it.

A WebVTT `REGION` block before the first cue can set width, line count,
viewport and region anchors. When a region fills, `scroll:up` keeps the
newest lines visible without animation. Other regions keep the first lines.
The parser accepts up to 128 regions with IDs up to 128 bytes and limits
each region to 32 lines. `cue.region` exposes the group index, line count
and overflow direction for custom renderers.

The text overlay stays upright when you rotate or zoom the video.

For custom rendering use
`subtitles.setStyle({ hidden: true })` and read `playback.activeCues`. The time interval
includes its start and excludes its end. Use `cue.text.slice(run.start, run.end)`
for each decorated range in `cue.runs`. Coordinates and sizes are fractions
of the picture dimensions before collision handling. Check
`playback.subtitleError` for reader failures.
Replacing the source clears both tracks and resets subtitle delay.

## Selecting tracks

For Rust-managed HLS and DASH, set the policy before the first media request.
The same options work on a queue entry and carry through a reconnect.

```ts
await player.open(url, {
  adaptive: { maxVideoBitrate: 2_000_000, audioLanguage: 'pt-BR', audioDescription: true },
})
```

The cap applies to advertised HLS variant bandwidth or DASH video bitrate in
bits per second. It filters automatic and manual choices. Missing or zero rates
in a ladder are excluded when a cap is set. Opening fails if the ladder has
no eligible rendition. A direct HLS media playlist offers no bitrate choice.
This setting does not cap network throughput or separate audio downloads.
Native HLS cannot enforce these preferences and rejects them.

`audioLanguage` takes one language tag, and case does not matter. XVP looks for a track in this order:

1. The same language and region. A tag without a region matches a track without one.
2. The same language with another region or none, so `pt-AO` can select `pt-PT`.
3. Any track, if none has the language.

Three-letter codes of common languages mean the same as the two-letter ones, in the setting and in
the manifest: `fra`, `fre` and `fr` are all French. A code without such an alias matches only
itself. `track.language` keeps the spelling of the manifest.

If several tracks match equally well, `audioDescription: true` prefers a described mix and `false`
an ordinary one. After that, the default track of the manifest comes first, and then its order.
For a manifest with `en` as the default and `fr`, without `audioDescription`:

| `audioLanguage` | Selected `track.language` |
| --------------- | ------------------------- |
| `fr`            | `fr`                      |
| `fra`           | `fr`                      |
| `eng`           | `en`                      |
| `ja`            | `en`, the default         |

The language and region count more than the description. With `fr-CA` and `audioDescription: true`,
an ordinary `fr-CA` track wins over a described `fr` one. Without `audioLanguage`, or if no track
has the language, a described mix in any language can play. Check `language` and `description` of
the selected track after opening if you need a certain one.

XVP recognizes the [HLS describes-video characteristic](https://developer.apple.com/streaming/hls-authoring-specification-for-apple-devices.html)
and the [DASH description role](https://dashif.org/Ingest/) on audio
adaptation sets. Provide complete mixes. This option cannot combine a
narration-only stream with the primary audio. DASH keeps the role and
language together when periods reorder tracks. The player rejects a
change in that layout. Manual selection overrides the preference until
`tracks.select('audio', null)` restores it.
The human-readable HLS name remains available as `label`.

A track of an HLS stream has `machineGenerated` if its characteristics say that no human
made it (`public.machine-generated`), and `translation` if it is not in the language of the
film (`public.translation`). Subtitles have both as well. The menus of the finished player
add this to the names of the tracks.

After opening an HLS master with Rust scheduling, the video rows can
expose `videoRange` (SDR, PQ or HLG), `variantCodecs` (the base CODECS
list including any declared sound and text), and `supplementalCodecs`
(for example `hvc1.2.4.L30.90/cdm4`). These are
[playlist declarations](https://developer.apple.com/streaming/hls-authoring-specification-for-apple-devices.html).
The player uses the base codec list for admission. A supplemental format
alone cannot disqualify a playable base layer. The fields do not verify
compatibility brands, metadata in the bitstream or active HDR output.
Missing or malformed hints can be absent. At most 16 entries per list
and 2048 bytes per attribute are exposed. A codec identifier is limited to
128 ASCII characters and each exposed brand to four ASCII letters or digits.

After `open()`, read `player.tracks.list` for the current video renditions and
embedded file audio, separate audio playlists or representations. Each entry has a kind, index,
display label, bandwidth and selection state. A multiplexed adaptive track has no
separate audio selector.

```ts
const dutch = player.tracks.list.find((track) => track.kind === 'audio' && track.language === 'nl')
if (dutch) await player.tracks.select('audio', dutch.index)
await player.tracks.select('video', 0)
await player.tracks.select('video', null) // Resume automatic bandwidth selection.
```

Passing `null` for audio restores the preferred language or manifest default. Live changes take effect on the
next aligned download. On-demand changes refill from the current playhead.
Read the list again after a source change or reconnect. A choice survives a
reconnect, and can be made during one.

## In-memory media and custom storage

Pass a `File`, `Blob`, `ArrayBuffer` or `Uint8Array` to `open`, `probe` or a queue
entry. XVP snapshots buffers at adoption and respects the offset and length of
a typed array. Prefer a Blob or a random-access reader for large files.

```ts
import type { RandomAccessSource } from 'xvp-web'

const source: RandomAccessSource = {
  size: file.size,
  async read(offset, count, signal) {
    signal.throwIfAborted()
    const bytes = await file.slice(offset, offset + count).arrayBuffer()
    return new Uint8Array(bytes)
  },
}
await player.open(source)
```

Managed WebCodecs video can queue up to eight compressed packets while
the decoder is busy. Reads pause when the queue reaches 1 MiB. The last
packet may cross that threshold. Audio and decoded pictures are not read
ahead, and neither is a custom reader whose file needs the `reader`
[module](#decoder-modules). For all other files XVP asks a custom reader
for blocks of 256 KiB and keeps the last eight.

Software audio and video decoders start one host read at offset zero
when the first output is requested, while their workers initialize. Each
decoder uses at most 256 KiB for this initial window, even after a seek.

Keep the size and contents stable for the lifetime of the entry. Each read must
return exactly the requested bytes (up to 256 KiB) within 15 seconds. The
player copies the returned view and leaves the backing storage attached.
Audio, video and captions can request different ranges concurrently. Forward
the signal to your storage client to cancel obsolete work on seeks, source
changes or teardown. Streaming protocols require a URL.

## Decode without a display

Use `decodeFile` from a browser page to analyze clear finite media without
mounting a player, creating an audio context or running a playback clock.
The example draws to a canvas owned by the application and measures peak
amplitude on the first audio channel.

```ts
import { decodeFile } from 'xvp-web'

const stop = new AbortController()
const canvas = new OffscreenCanvas(320, 180)
const context = canvas.getContext('2d')!
let peak = 0
const counts = await decodeFile(file, {
  start: 1.25,
  end: 2.25,
  signal: stop.signal,
  onVideo(frame, position) {
    context.drawImage(frame, 0, 0, canvas.width, canvas.height)
    console.log(position)
  },
  onAudio({ planes }) {
    for (const sample of planes[0]!) peak = Math.max(peak, Math.abs(sample))
  },
})
```

Request only tracks the file contains. Supply a picture callback, an audio callback or both. Each
track runs independently in a software worker and waits for its own callback
before pulling more output. Ordering across tracks is unspecified. A failure
or `stop.abort()` cancels both. A callback awaiting external work should
observe the signal too. VideoFrame is borrowed until callback settlement or
cancellation. To keep it, clone it and close the clone when finished.
PCM planes are floating-point views into one block. Copy just the samples
needed for long-term storage.

Use `onPixels` in place of `onVideo` for the software decoder's original
samples. For example, an archive indexer can keep the first picture after
the worker exits. The application owns the bytes and any retained memory.

```ts
import { decodeFile, type DecodedPixels } from 'xvp-web'

let first: DecodedPixels | undefined
await decodeFile(file, {
  end: 0.25,
  onPixels(picture) {
    first ??= picture
  },
})
```

Rows and planes in `picture.data` are contiguous, without padding, scaling,
rotation or browser color conversion. Inspect `format` on each picture.
`rgb24`, `bgr24` and `rgba` are packed in the named order. `rgb555le`
has red in bits 10–14, green in 5–9 and blue in 0–4. Ignore bit 15.
`gbrp10le` has full-size G, B and R planes. `yuv420p`, `yuv420p10le` and
`yuv422p10le` have Y, U and V planes with half-width chroma, also half-height
for 4:2:0. Round fractions up. Ten-bit samples occupy the low bits of
little-endian 16-bit words. The numeric `primaries`, `transfer` and `matrix`
fields preserve the decoder's color codes. An unknown range leaves
`fullRange` undefined. Other layouts and pictures over 32 MiB are rejected.
This copy is for analysis and incurs an allocation for each picture.

The interval includes the start and excludes the end. Video uses frame
presentation timestamps. Audio clips at sample boundaries. Callback times
are relative to the file origin. The frame itself retains its source timestamp
in microseconds, before player transforms, effects and captions. This path
uses browser APIs in a page, including for headless tests. Up to two jobs
can run per SDK instance. Each accepts at most 300 seconds inside the
title and has a five-minute deadline. Use `requests` for the usual file
access policy. No DRM, adaptive manifests or live inputs are supported.
