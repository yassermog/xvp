# Hosting

Put the files on your server, and see how playback goes. `player` comes from [`createPlayer`](../README.md#the-engine-alone).

## Hosting

Use HTTPS or localhost with module workers, WebAssembly SIMD, VideoFrame and
Web Audio support. Adaptive streams use Media Source and the browser's decoders.
The media origin must allow cross-origin requests for all manifests, keys and
media objects. A production Vite build can resolve the worker and WASM URLs
from the module. For static hosting, serve the unpacked package, import
`index.js` directly and keep `assets/` beside it. Serve `.wasm` as
`application/wasm` and `.mjs` as JavaScript. The browser requests the
decoder module only when needed. While a player exists, XVP keeps a few idle
workers ready so that files open quickly. They stop about a second after the
last player is destroyed.

Deploy the whole runtime in a directory named for the build. Change the
page's imports and preloads together, and keep the previous directory available
for open tabs. The JavaScript, workers and WebAssembly must come from the same
build. On WebKit, XVP can use the file reader to pass clear AAC-LC packets to
WebCodecs. Other formats and rejected configurations retain the worker fallback.

A page that opens a player at once can name the files that it needs, so that
the browser does not find them one after the other:

```html
<link rel="modulepreload" href="/xvp/index.js" />
<link rel="preload" href="/xvp/assets/xvp_bg.wasm" as="fetch" crossorigin />
<!-- For files or managed AAC audio on WebKit. -->
<link rel="preload" href="/xvp/assets/files_bg.wasm" as="fetch" crossorigin />
```

Compress all of them, also the WebAssembly. Brotli makes the engine about a
sixth smaller than gzip does. `<xvp-player>` loads both files side by side
without these tags, so it only needs the first one, for its own `player.js`.

With your own controls, call `preload({ files: false })` on focus. On a
cold click, load a public DASH manifest alongside the engine.

```js
const options = { signal, credentials: 'omit', cache: 'no-store', referrerPolicy: 'no-referrer' }
const response = fetch(url, options)
response.catch(() => {}) // XVP handles a failed request once the engine is ready.
const player = await import('/xvp/index.js').then((sdk) => sdk.createPlayer(container))
await Promise.all([player.open(url, { protocol: 'dash', response, signal }), player.play()])
```

A page with a content security policy needs at least these sources:

```http
Content-Security-Policy: default-src 'none'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self'; connect-src 'self' https://media.example.org; media-src blob:; img-src 'self' blob: data:
```

A worker follows the policy that comes with its own file, so send the workers this one or none.
`connect-src` names every server that has media, manifests, keys, licenses or subtitles.
`media-src` needs the media servers as well where the browser itself plays an address: with
`output: 'browser'`, and for HLS in a browser without Media Source. The styles and fonts of your
page come on top.

The package can also come from another origin, such as a CDN, if that server allows cross-origin
requests. A browser starts a worker only from the origin of the page, so XVP then starts a small one
from a `blob:` address, which imports the real one and follows the policy of the page. Name the
server of the package in `script-src`, `worker-src` and `connect-src`, and add `blob:`:

```http
Content-Security-Policy: default-src 'none'; script-src https://cdn.example.org 'wasm-unsafe-eval'; worker-src blob: https://cdn.example.org; connect-src 'self' https://cdn.example.org https://media.example.org; media-src blob:; img-src 'self' blob: data:
```

During managed file playback, a failing track can switch to the next
decoder that supports it at the current position: from WebCodecs to XVP's
own, and from there to FFmpeg. Read
`playback.decoder` again after a stall. An error in FFmpeg's worker gets one
restart shared by both tracks for the file. If a worker with XVP's own decoder
stops, FFmpeg takes over. A read with no worker response or
decoding progress triggers the same policy after 20 seconds. An idle
paused queue has no outstanding read. Restarting a worker consumes no
network retries. If both attempts fail, the player sends an `error` event.
Open a different source then. Recovery can interrupt sound or delay a picture.
If no software decoder can take over, the browser's decoder starts again behind
the damage. The picture or the sound can stop for a moment.

For managed H.264 with limited-range BT.709 matrix and primaries and
[sRGB transfer](https://www.w3.org/TR/webcodecs/#videotransfercharacteristics),
the player checks a synthetic 8×8 color sample once per page. If the
canvas conversion differs by more than five channel levels and software
decoding is available, XVP can select FFmpeg for the video track. Check
`playback.decoder` to see the selected route. This can cost extra startup
time, CPU and memory. The worker converts matching 8-bit 4:2:0 frames up
to 8,388,608 pixels to RGBA (four bytes per pixel). Larger pictures keep
the planar path. Untagged media and HDR do not trigger this probe. Browser
video elements handle their own color conversion.

Before opening a native MP4, ask for **advisory** browser capabilities.
Use the actual codec string and stream characteristics from your catalog.
The following example describes a small Main 10 test stream.

```ts
import { queryVideoOutput } from 'xvp-web'

const hints = await queryVideoOutput({
  type: 'file',
  codec: 'hvc1.2.4.L30.90',
  width: 256,
  height: 96,
  bitrate: 38000,
  framerate: 12,
  colorGamut: 'rec2020',
  transferFunction: 'pq',
  hdrMetadataType: 'smpteSt2086',
})
console.log(hints.container, hints.prediction, hints.video, hints.graphics)
```

Use `queryAudioOutput` independently for a clear audio track. For example,
to check a six-channel stream from a manifest with a spatial presentation,

```ts
import { queryAudioOutput } from 'xvp-web'

const audio = await queryAudioOutput({
  type: 'media-source',
  codec: 'ac-4.02.01.03',
  channels: 6,
  sampleRate: 48000,
  bitrate: 384000,
  spatialRendering: true,
})
console.log(audio.container, audio.prediction)
```

Omit `channels` when the count is unknown. Use an integer count such as 6 for
a 5.1 mix. [Spatial rendering](https://www.w3.org/TR/media-capabilities/#audioconfiguration)
is an optional browser hint. Neither a positive response nor selecting a
[sink](https://www.w3.org/TR/audio-output/) proves bitstream delivery to a
receiver. The managed Web Audio path processes decoded PCM. Browser file
output leaves the original track with the browser. Confirm audible output,
channel layout and receiver mode independently.

`container` is a format hint from the media element, or from Media Source
for `type: 'media-source'`. The optional
[Media Capabilities](https://www.w3.org/TR/media-capabilities/#videoconfiguration)
prediction applies to that browser path. Engines can ignore color or
metadata fields. A positive answer cannot prove that a decoder uses hardware,
preserves metadata, avoids copies or presents in HDR. The
[CSS video and graphics queries](https://www.w3.org/TR/mediaqueries-5/#video-dynamic-range)
describe each display plane independently. Missing values are unknown.
Query again after a display change. No URL, license or media is requested.

Pass an optional AbortSignal as the second argument. A rejected or slow native
prediction leaves the other hints available after at most three seconds of
timer time. Cancellation rejects the caller's promise. Native work retains one
of four slots until it settles. A fifth simultaneous query rejects with
`QuotaExceededError`.

For an SDR rendition of a known HDR file, use
`await player.open(file, { toneMapping: 'sdr' })`.
The same option works on a queue item. This forces software decoding and
requires limited-range 10-bit 4:2:0 tagged BT.2020 non-constant luminance
with PQ or HLG. Other inputs fail. This option cannot be combined with
browser file output or streaming. Omit it for normal decoder selection.

The worker maps each picture to 8-bit sRGB, including previews and reverse
playback. It assumes a 1,000 cd/m² reference display for HLG, uses a fixed
luminance curve and clips colors outside sRGB. It ignores mastering and
dynamic metadata. This can lose highlight detail and change saturated colors.
Budget up to 32 MiB for each output picture plus input and working storage.
Padded dimensions must fit 8,388,608 pixels and 8,192 per side.
Measure throughput on your target devices before enabling this option.

HLS supports conventional VOD and rolling live playlists, including transport
streams and fragmented MP4. Sound and picture can have segments of different
lengths and media sequence numbers of their own. XVP takes a segment that a
playlist marks with `EXT-X-GAP` from another quality. If none has it, the
timeline keeps the missing time and playback jumps over it.
A hole that a recording does not declare is skipped once media on its far
side has loaded.
For fragmented MP4 across an HLS discontinuity, provide the new initialization
segment with `EXT-X-MAP`. A codec change requires browser support for both
types and `SourceBuffer.changeType`. If the browser refuses the switch, the
player reports an error even while paused. Reopening the same representation
cannot resolve a capability refusal. Use `open` with a compatible source.
Support for both types alone does not guarantee frame continuity.

For live and on-demand DASH, keep periods contiguous. A period may end up to
100 milliseconds before or after the start of the next one, which then counts.
A larger difference is an error. Periods without a length are left out.
XVP does not load remote periods, which name another file with `xlink:href`.
An empty one is an error, so put the periods of an ad into the manifest itself.
XVP leaves out tracks with an `EssentialProperty` that it does not know.
If that was the only picture or the only sound of a period, it is an error.
If video rendition
counts vary, XVP first looks for qualities with the same bitrate,
label and codec across all periods. If none match, it maps relative bitrate
ranks within a shared codec family. Each choice reports its maximum bitrate
across periods. Equal-sized ladders retain positional matching. Audio
languages and track counts must remain consistent.
A manifest can have only sound. Without a choice of the viewer, the sound with
the `main` role plays, or else the first in the manifest, in the best
quality up to 160 kbit/s.
Use segment templates, lists or a static SegmentBase with an explicit
index range. Flat and hierarchical sidx indexes are supported. Without an
`Initialization`, the file starts with it, right before the index. A film in one
file looks like `<Representation id="v"><BaseURL>film.mp4</BaseURL><SegmentBase indexRange="832-1239"/></Representation>`.
A child SegmentList can override timing or numbering while inheriting
the full list of URLs. Supplying any SegmentURL children replaces the
entire inherited list. For a live open repeat, supply one address per
complete interval since the start of that repeat, including expired
entries, or advance the timeline and list together. The player trims
both by the same count. Initialization can be reused across refreshes
within one period when the source, media type, offset and range match.
A new period requires fresh initialization even when URLs repeat.

Aligned live and on-demand variants
can switch by measured throughput. XVP builds one ladder from the qualities
this browser can decode. On an HDR display it uses the HDR renditions, and
elsewhere the SDR ones, so a switch never changes the look of the picture. A
rendition that another beats with a better picture for no more data is left
out. After a seek, media around the new position that is still loaded plays
again without a request, except in Safari. There XVP decodes the sound of a
stream itself, so that effects and levels work, and keeps one stretch of it.
Where nothing is loaded, playback begins with the best quality that arrives
within about a second, and a better one follows.
Low-latency HLS supports contiguous fMP4
parts and blocking reloads. On the first switch to another quality, XVP can
ask for its latest published part using `EXT-X-RENDITION-REPORT`. If the
server refuses, XVP retries with the plain playlist. It skips
speculative preload hints. A stale snapshot with fewer parts in the same
media sequence cannot move the blocking request backwards. If a completed
fMP4 segment replaces its parts before the player reaches the boundary,
XVP fetches the parent to recover the missing tail.

A low-latency stream whose parts are MPEG-TS or AES-128 encrypted plays from
its whole segments, at the usual distance from the live edge. That distance is
three segments, or the playlist's `HOLD-BACK` if that is longer.

For this recovery, XVP can retain the latest clear part per track when
its backing allocation is at most 2 MiB. It compares bytes only during
recovery. When a complete, timed CMAF chunk matches that part and a later
chunk follows, only the remainder reaches Media Source. Other layouts use
ordinary browser overlap handling. The WebKit AAC queue trims samples
already scheduled from the parts. A repackaged parent can still disturb
the browser clock. Protected playback requires explicit key configuration.

For [low-latency DASH](https://dashif.org/docs/CR-Low-Latency-Live-r8.pdf),
use a dynamic MPD with a SegmentTemplate, an initialization template and
`availabilityTimeComplete="false"` on each track. With a presentation clock,
`availabilityTimeOffset` can advance the request by up to 30 seconds. Serve
clear, aligned fMP4 audio and video over streaming HTTP. Disable response
buffering at every proxy. XVP can append each complete moof/mdat pair while
the server continues writing the same segment. It waits for the browser to
accept that fragment before reading more from the response. In Safari, the
sound of a segment plays once all of it has arrived.

Each fragment including metadata is limited to 16 MiB. The per-request
timeout covers the whole segment, including the time spent waiting for the
encoder. Each response permits 4,096 top-level boxes and 64 MiB total.
Encoder-paced downloads supply no bandwidth estimate. A failed transfer
stops its paired request. Recovery reopens the presentation to avoid
appending a prefix twice. Range, encrypted and ordinary complete segments
use the full-response path. The local check covers two fragments per track.
Verify live latency separately with synchronized producer and viewer clocks.

On WebKit, clear AAC uses a worker and Web Audio synchronized to the picture.
Sequential fragments reuse a decoder worker for up to 15 seconds of idle
time. Samples become eligible for playback only after the media buffer
accepts the corresponding fragment. Cancellation discards staged samples.
Buffered seeks retain up to 128 MiB of decoded samples, about two minutes of 5.1. The native audio track
takes over if the budget is exceeded or the worker cannot decode the audio.
Protected playback always uses the browser audio pipeline. Test on your target
browsers and devices.

This local development build has not been published to a registry. Preserve
`RUST-NOTICES.txt`, `codec-notice.html` and the accompanying `codecs/` directory, including the
FFmpeg source, license and relinking materials. A bundler may require an
explicit copy step for these distribution files. Complete the project's
distribution review before release.

## SDK compatibility

Interfaces can change before 1.0. Pin the exact archive used by your app.
The `sdkVersion` export identifies the package version, which local builds can share.
Deploy the ES module, workers, WASM and notices together under a versioned path.
Keep the previous path available while older pages remain open.

Use the named exports and TypeScript declarations at the package root.
Worker messages, generated bindings and database layouts can change.

## Playback quality

Call `player.qualityReport()` to take an immutable snapshot for the current
source. It returns `undefined` until the first open. Each replacement,
including a queue advance, starts a new report. Capture it before changing
items if your app needs a history. A switch to managed output keeps the
same report. The final snapshot remains readable after shutdown.

```ts
const report = player.qualityReport()
if (report) {
  const attachment = new Blob([JSON.stringify(report)], { type: 'application/json' })
  // Offer the attachment to the user through your support UI.
}
```

Times are milliseconds relative to opening the source. `readyMs` measures
the wait for the initial paused preview or audio buffer. `startupMs`
measures the first successful play request through the observed playing
state. It excludes time the user spent paused before pressing play.
These values are absent until their respective milestones. A continuous
run of buffering and reconnecting after playing counts as one stall.
Pausing, seeking, switching output or ending playback stops that interval.
`stalledMs` includes the elapsed part of any ongoing stall. Counts for
seeks and stalls survive eviction of older events. The trace holds the
last 128 events and reports how many it discarded.

`playedMs` leaves out pauses and all waiting. `droppedFrames` counts the
pictures that came too late, over every connection and output of the source.
`bandwidth` is the last speed that the player measured in bits per second.
Files leave it undefined, and so do streams that the browser loads itself.

The report contains only counters, elapsed times and fixed event names.
It omits media positions, addresses, headers, keys, messages, captions,
device IDs and metadata. XVP does not upload it. Timing can still reveal
usage patterns. Obtain consent before sharing and avoid appending raw
errors or playback objects. The trace observes transport transitions
sampled by the player. It can miss brief changes between updates and
cannot establish physical presentation, audible output or decoder cost.
