//! Static and sliding live DASH presentations with separate audio, video and text tracks.
//! Addresses and boundaries stay in the integer ticks of each representation.
//! [`Index`] maps them to presentation time, one position at a time.

use super::events::Event;
use super::shape::dash_channels;
use super::{
    MAX_ADDRESSES, MAX_MANIFEST_BYTES, MAX_REFERENCE, MAX_SEGMENTS, MAX_VARIANTS, Resource, Result,
    Segment, Shape, hls::Tiles, refuse_page,
};
use crate::{
    order::sort_by_key,
    time::{Time, Timescale, nanoseconds},
};
use inherited::Inherited;
use roxmltree::{Document, Node, ParsingOptions};
use std::{fmt::Write, sync::Arc, time::Duration};

/// An ordered presentation with a shared playback clock.
pub struct Presentation {
    /// Length, unless the presentation is live.
    pub duration: Option<Time>,
    /// How long to wait before reloading the MPD of a dynamic presentation.
    pub refresh: Option<Duration>,
    /// How long until the same text lists more, where only the clock tells which segments
    /// exist or whether a period has begun.
    pub grows: Option<Time>,
    /// Requested distance from the latest available segment end.
    pub delay: Time,
    /// DVR bounds on the MPD clock, stable across manifest refreshes.
    pub window: Option<LiveWindow>,
    /// Consecutive periods in presentation order.
    pub periods: Vec<Period>,
    /// Address for the next reload, when the server moves the session.
    pub location: Option<String>,
    /// Steering server and the service location to use until it answers.
    pub steering: Option<(String, String)>,
    /// The date at time zero of a live presentation, since 1970.
    pub began: Option<Time>,
}

/// One of several equivalent places to load a representation from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mirror {
    /// The serviceLocation attribute, or the position in the manifest.
    pub name: String,
    /// Successive BaseURL elements, starting at the MPD.
    pub bases: Vec<String>,
}

/// Clock references of a live manifest in order of preference, as the last
/// part of the scheme name and its value. Reading the clock comes before
/// parsing, because it decides which segments exist.
pub fn clocks(manifest: &str) -> Vec<(&str, String)> {
    let attribute = |tag: &str, name: &str| {
        let rest = tag.split_once(name)?.1.trim_start().strip_prefix('=')?;
        let rest = rest.trim_start();
        let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let value = rest[1..].split_once(quote)?.0;
        Some(value.replace("&amp;", "&"))
    };
    manifest
        .split("UTCTiming")
        .skip(1)
        .filter_map(|tag| {
            let tag = tag.split_once('>')?.0;
            let scheme = attribute(tag, "schemeIdUri")?;
            let kind = ["direct", "http-head", "http-xsdate", "http-iso"]
                .into_iter()
                .find(|kind| scheme.contains(&format!("utc:{kind}:")))?;
            Some((kind, attribute(tag, "value")?))
        })
        .take(4)
        .collect()
}

impl Presentation {
    /// Build a stable selection list when successive periods add or remove
    /// qualities. Apply decoder and bitrate constraints before calling this.
    /// Equal-sized ladders retain their existing positional mapping. Prefer
    /// exact common qualities, then use relative ranks on a shared codec.
    pub fn align_video_ladders(&mut self) -> Result<()> {
        let Some((first, rest)) = self.periods.split_first_mut() else {
            return Err("Missing DASH period.");
        };
        if first.video.is_empty() || rest.iter().any(|p| p.video.is_empty()) {
            return Err("No supported DASH video representation.");
        }
        if rest.iter().all(|p| p.video.len() == first.video.len()) {
            return Ok(());
        }
        let matches = |a: &Rendition, b: &Rendition| {
            a.bandwidth == b.bandwidth && a.label == b.label && a.mime == b.mime
        };
        if !first.video.iter().any(|candidate| {
            rest.iter()
                .all(|p| p.video.iter().any(|v| matches(v, candidate)))
        }) {
            return align_disjoint(&mut self.periods);
        }
        // Move matches into a common prefix without cloning segment indexes.
        // Only advance the prefix once every period has a distinct match.
        let mut matched = 0;
        first.video.retain(|candidate| {
            for period in &mut *rest {
                let pending = &mut period.video[matched..];
                let Some(index) = pending.iter().position(|v| matches(v, candidate)) else {
                    return false;
                };
                pending.swap(0, index);
            }
            matched += 1;
            true
        });
        for period in rest {
            period.video.truncate(matched);
        }
        Ok(())
    }
}

// A change of profile/level within a supported codec is allowed at a period
// boundary. A muxed codec declaration must match in full.
fn family(mime: &str) -> (&str, &str) {
    match mime.split_once("; codecs=\"") {
        Some((kind, codec)) if !codec.contains(',') => {
            let codec = codec.trim_end_matches('"');
            (kind, codec.split_once('.').map_or(codec, |(name, _)| name))
        }
        _ => (mime, ""),
    }
}

fn align_disjoint(periods: &mut [Period]) -> Result<()> {
    // Choose the codec with the most distinct ranks available everywhere.
    // The first (cheapest) compatible representation breaks ties.
    let mut best = None;
    let mut width = 0;
    let mut seen = Vec::new();
    for candidate in &periods[0].video {
        let key = family(&candidate.mime);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let count = periods
            .iter()
            .map(|period| {
                period
                    .video
                    .iter()
                    .filter(|v| family(&v.mime) == key)
                    .count()
            })
            .min()
            .unwrap_or(0);
        if count > width {
            best = Some(candidate.mime.clone());
            width = count;
        }
    }
    let mime = best.ok_or("No common DASH video codec across periods.")?;
    let key = family(&mime);
    for period in periods {
        period.video.retain(|v| family(&v.mime) == key);
        let last = period.video.len() - 1;
        // Keep both ends of each ladder. With only one choice, keep the
        // lowest bitrate. No representation or segment table is duplicated.
        for rank in 0..width {
            let index = rank * last / (width - 1).max(1);
            period.video.swap(rank, index);
        }
        period.video.truncate(width);
    }
    Ok(())
}

/// Common audio and video availability on a live presentation clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveWindow {
    /// Oldest seekable presentation time.
    pub start: Time,
    /// End of the newest available media, exclusive.
    pub end: Time,
    /// Suggested join point, allowing for the MPD presentation delay.
    pub join: Time,
}

/// Nobody can join closer to the end of the available media.
const CLOSEST: Time = Time::from_millis(1);

impl LiveWindow {
    /// Override the suggested delay on a fresh join. A target outside
    /// common availability cannot satisfy the requested safety margin.
    pub fn join_behind(self, delay: Time) -> Option<Time> {
        let target = self.end - delay;
        (delay >= CLOSEST && target >= self.start).then_some(target)
    }

    fn from_periods(periods: &[Period], depth: Time, delay: Time) -> Option<Self> {
        let first = periods.first()?;
        let last = periods.last()?;
        fn tracks(p: &Period) -> impl Iterator<Item = &Index> {
            let first = p.video.first().into_iter().chain(p.audio.first());
            first.map(|r| &r.segments)
        }
        let earliest = tracks(first).filter_map(|index| index.start(0)).max();
        let earliest = first.start + earliest.unwrap_or_default().max(Time::ZERO);
        let end = last.start + tracks(last).map(Index::end).min()?;
        let start = earliest.max(end - depth);
        let join = (end - delay.max(CLOSEST)).max(start);
        (start < end).then_some(Self { start, end, join })
    }
}

/// A new period may reset the timestamp and initialization for each track.
pub struct Period {
    /// Absolute boundary from the MPD or next period. An open live period
    /// has no boundary even when the last available segment has an end.
    pub end: Option<Time>,
    /// Start on the MPD presentation clock.
    pub start: Time,
    /// Available video representations.
    pub video: Vec<Rendition>,
    /// Available audio representations. The main ones come first, and otherwise the
    /// order of the manifest says what the service prefers.
    pub audio: Vec<Rendition>,
    /// Optional clear WebVTT and TTML documents in manifest order. A single
    /// document has one segment with an empty path referring to its BaseURL.
    pub text: Vec<Rendition>,
    /// Pictures for a timeline, the smallest first.
    pub images: Vec<Rendition>,
    /// Clear trick-mode video for previews, the smallest first.
    pub trick: Vec<Rendition>,
    /// What the service announces, in order of time.
    pub events: Vec<Event>,
}

/// One DASH representation with an independent media timescale.
pub struct Rendition {
    /// Closed captions carried by this video adaptation set.
    pub(crate) captions: Arc<Vec<super::hls::ClosedCaption>>,
    /// Dynamic range as SDR, PQ or HLG, if declared.
    pub range: Option<&'static str>,
    /// What the manifest declares about size, rate and channels.
    pub shape: Shape,
    /// Opaque adaptation-set identity within this manifest.
    pub group: usize,
    /// Inherited BCP 47 language tag, if supplied.
    pub language: String,
    /// Whether the audio adaptation set is said to describe the picture.
    pub description: bool,
    /// Whether the adaptation set is said to be the main one of its kind.
    pub main: bool,
    /// Language, resolution or representation identifier for human selection.
    pub label: String,
    /// Successive BaseURL elements, starting at the MPD.
    pub bases: Vec<String>,
    /// Every equivalent location including `bases`. Empty with only one.
    pub mirrors: Vec<Mirror>,
    /// MIME type including the codec string for audio and video. Text uses
    /// `text/vtt` or `application/ttml+xml` for documents and `wvtt` or
    /// `stpp` for fragmented MP4 samples.
    pub mime: String,
    /// Advertised bits per second.
    pub bandwidth: u64,
    /// Optional single-file index to read before scheduling the timeline.
    pub index_range: Option<Resource>,
    /// A live SegmentTemplate can deliver multiple complete CMAF fragments
    /// before the enclosing HTTP response ends.
    pub chunked: bool,
    /// Segment timeline. Empty until a declared index range is supplied.
    pub segments: Index,
    /// The layout of an image representation.
    pub tiles: Option<Tiles>,
}

fn child<'a, 'b>(node: Node<'a, 'b>, tag: &str) -> Option<Node<'a, 'b>> {
    node.children().find(|c| c.has_tag_name(tag))
}

/// Longest duration read from a manifest, in nanoseconds. A channel whose
/// availability began in 1970 places its current period more than fifty years in.
const MAX_DURATION: i64 = 100 * 31_536_000 * 1_000_000_000;

/// Read an XML Schema duration such as `PT1H2M3.5S`, `P1D` or
/// `P0Y0M0DT0H3M30S`, in nanoseconds. A year counts 365 days and a month 30, as
/// other players count them. Packagers write those fields only as zero.
fn duration(input: &str) -> Result<i64> {
    const INVALID: &str = "Invalid DASH duration.";
    let text = input.trim().strip_prefix('P').ok_or(INVALID)?;
    let (date, time) = match text.split_once('T') {
        Some((_, "")) => return Err(INVALID),
        Some(parts) => parts,
        None => (text, ""),
    };
    if date.is_empty() && time.is_empty() {
        return Err(INVALID);
    }
    let mut total = 0_i64;
    for (mut text, units) in [
        (date, [('Y', 31_536_000), ('M', 2_592_000), ('D', 86_400)]),
        (time, [('H', 3600), ('M', 60), ('S', 1)]),
    ] {
        for (unit, factor) in units {
            if let Some((amount, rest)) = text.split_once(unit) {
                if amount.is_empty() || !amount.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                    return Err(INVALID);
                }
                total = nanoseconds(amount)
                    .and_then(|n| n.checked_mul(factor)?.checked_add(total))
                    .filter(|n| *n <= MAX_DURATION)
                    .ok_or(INVALID)?;
                text = rest;
            }
        }
        if !text.is_empty() {
            return Err(INVALID);
        }
    }
    Ok(total)
}

/// An XML Schema duration on the presentation timeline.
fn time(input: &str) -> Result<Time> {
    duration(input).map(|n| Timescale::NANOSECONDS.time(n))
}

/// Periods read from one manifest. Server-side ad insertion adds several per
/// break, and periods outside a live window cost only their start time.
const MAX_PERIODS: usize = 256;
const MAX_MIRRORS: usize = 8;

// Leave room for padded u64 values while bounding scans of inherited fields.
const MAX_INTEGER_BYTES: usize = 64;

fn integer(s: &str) -> Result<u64> {
    if s.len() > MAX_INTEGER_BYTES {
        return Err("Invalid DASH integer.");
    }
    s.parse().map_err(|_| "Invalid DASH integer.")
}

fn range(text: &str) -> Result<(u64, u64)> {
    if text.len() > MAX_INTEGER_BYTES * 2 + 1 {
        return Err("Invalid DASH range.");
    }
    let (a, b) = text.split_once('-').ok_or("Invalid DASH range.")?;
    Ok((integer(a)?, integer(b)?))
}

struct Template<'a> {
    id: &'a str,
    bandwidth: u64,
}

impl Template<'_> {
    fn expand(&self, mut text: &str, number: u64, time: u64) -> Result<String> {
        if text.len() > 2 * MAX_REFERENCE {
            return Err("DASH URL too large.");
        }
        let mut path = String::with_capacity(text.len());
        while let Some((prefix, tail)) = text.split_once('$') {
            path.push_str(prefix);
            let (field, rest) = tail.split_once('$').ok_or("Unclosed DASH template.")?;
            match field {
                "" => path.push('$'),
                "RepresentationID" if self.id.len() <= MAX_REFERENCE => path.push_str(self.id),
                "RepresentationID" => return Err("DASH URL too large."),
                _ => {
                    let (name, width) = if let Some((name, fmt)) = field.split_once('%') {
                        let width = fmt
                            .strip_suffix('d')
                            .and_then(|n| n.parse::<usize>().ok())
                            .filter(|n| *n <= 20)
                            .ok_or("Invalid DASH number format.")?;
                        (name, width)
                    } else {
                        (field, 0)
                    };
                    let value = match name {
                        "Number" => number,
                        "Time" => time,
                        "Bandwidth" => self.bandwidth,
                        _ => return Err("Unknown DASH template variable."),
                    };
                    write!(path, "{value:0width$}").map_err(|_| "Invalid template.")?;
                }
            }
            if path.len() > MAX_REFERENCE {
                return Err("DASH URL too large.");
            }
            text = rest;
        }
        path.push_str(text);
        Ok(path)
    }
}

// Keep repeated intervals as runs. A four-hour presentation with a constant
// segment duration needs one entry per representation and no URL table.
#[derive(Clone, Debug)]
struct Run {
    index: usize,
    tick: u64,
    duration: u64,
}

#[derive(Clone, Debug, Default)]
struct Timeline {
    runs: Vec<Run>,
    len: usize,
    skipped: u64,
}

impl Timeline {
    fn push(&mut self, tick: u64, d: u64, count: u64, budget: usize) -> Result<u64> {
        if count > (budget - self.len) as u64 {
            return Err(TOO_MANY);
        }
        if count > 0 {
            self.runs.push(Run {
                index: self.len,
                tick,
                duration: d,
            });
            self.len += count as usize;
        }
        end_tick(tick, d, count)
    }
    /// First tick of an interval, and of what follows it.
    fn interval(&self, index: usize) -> (u64, u64) {
        let run = &self.runs[self.runs.partition_point(|r| r.index <= index) - 1];
        let tick = run.tick + (index - run.index) as u64 * run.duration;
        (tick, tick + run.duration)
    }
}

fn end_tick(tick: u64, d: u64, count: u64) -> Result<u64> {
    d.checked_mul(count)
        .and_then(|n| tick.checked_add(n))
        .ok_or("DASH timeline overflow.")
}

/// Compact, immutable segment addressing for one MPD snapshot.
#[derive(Clone, Debug)]
pub struct Index {
    /// Media time at the start of the period, the presentationTimeOffset.
    pub offset: Time,
    /// Where the period ends, if that is known.
    until: Time,
    timing: Timeline,
    first: u64,
    scale: Timescale,
    init: Option<Arc<Resource>>,
    media: String,
    id: String,
    bandwidth: u64,
    list: Vec<Resource>,
}

impl Index {
    /// Number of available segments.
    pub fn len(&self) -> usize {
        self.timing.len
    }
    /// Whether there are no available segments.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn time(&self, tick: u64) -> Time {
        self.scale.time(tick) - self.offset
    }
    /// When a segment starts and ends, without expanding the media URL.
    fn interval(&self, i: usize) -> Option<(Time, Time)> {
        (i < self.len()).then(|| {
            let (start, end) = self.timing.interval(i);
            let (start, end) = (self.time(start), self.time(end));
            // The last segment can be longer than what is left of the period.
            (start, end.min(self.until).max(start + Time::from_millis(1)))
        })
    }
    /// When a segment ends.
    pub fn finish(&self, i: usize) -> Option<Time> {
        self.interval(i).map(|(_, end)| end)
    }
    /// Look up a presentation timestamp without expanding the media URL.
    pub fn start(&self, i: usize) -> Option<Time> {
        self.interval(i).map(|(start, _)| start)
    }
    /// A refresh can introduce a period whose first fragment overlaps the
    /// previous period's padded AAC tail. Only skip a fragment that is
    /// completely covered on this period's clock. Avoid allocating its URL.
    pub fn covered(&self, index: usize, edge: Time) -> bool {
        // Fine clocks round the same moment to different ticks.
        const ROUNDING: Time = Time::from_micros(1);
        self.interval(index)
            .is_some_and(|(_, end)| end <= edge + ROUNDING)
    }

    /// Map a fragment to another timeline. Match both edges in presentation
    /// time, never segment numbers, which may differ across representations.
    pub fn aligned(&self, index: usize, candidate: &Self) -> Option<usize> {
        const TOLERANCE: Time = Time::from_millis(1);
        let (start, end) = self.interval(index)?;
        if !self.end().is_near(candidate.end(), TOLERANCE) {
            return None;
        }
        let (mut lo, mut hi) = (0, candidate.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if candidate.start(mid)? < start - TOLERANCE {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let (first, last) = candidate.interval(lo)?;
        (first.is_near(start, TOLERANCE) && last.is_near(end, TOLERANCE)).then_some(lo)
    }

    /// End of the last available interval.
    pub fn end(&self) -> Time {
        let last = self.len().checked_sub(1).and_then(|i| self.interval(i));
        last.map_or(Time::ZERO, |(_, end)| end)
    }
    /// Refuse a clock that runs past the end of [`Time`].
    fn check(&self) -> Result<()> {
        let last = self.timing.interval(self.len() - 1).1;
        (self.offset < Time::MAX && self.scale.covers(last))
            .then_some(())
            .ok_or("DASH timeline overflow.")
    }

    /// Expand only the requested segment, with checked bounds and URL size.
    pub fn get(&self, i: usize) -> Result<Segment> {
        let (start, end) = self.interval(i).ok_or("Invalid DASH segment index.")?;
        let (tick, _) = self.timing.interval(i);
        let number = self.first + i as u64;
        let media = if let Some(resource) = self.list.get(i) {
            resource.clone()
        } else {
            let template = Template {
                id: &self.id,
                bandwidth: self.bandwidth,
            };
            Resource::new(&template.expand(&self.media, number, tick)?, None)?
        };
        Ok(Segment {
            media,
            number,
            init: self.init.clone(),
            start,
            duration: end - start,
            epoch: 0,
            part: None,
            encryption: None,
            init_encryption: None,
        })
    }
}

#[derive(Clone, Copy)]
struct Window {
    duration: Option<Time>,
    live: bool,
    /// How much of it counts where the clock tells which segments exist.
    depth: Time,
    period_limit: Option<Time>,
}

impl Window {
    /// How many of the newest segments count where only the clock tells of them. None in
    /// a period that is over for longer.
    fn kept(&self, scale: Timescale, d: u64) -> u64 {
        if self.depth < Time::ZERO {
            return 0;
        }
        let depth = u64::try_from(scale.ceil(self.depth)).unwrap_or(0);
        depth.div_ceil(d).clamp(1, MAX_SEGMENTS as u64)
    }
}

fn timeline(
    node: Node,
    limit: u64,
    window: Window,
    scale: Timescale,
    budget: &mut Budget,
) -> Result<Timeline> {
    let mut result = Timeline::default();
    let mut start = 0_u64;
    let mut previous = 0;
    let mut entries = node.children().filter(|n| n.has_tag_name("S")).peekable();
    while let Some(entry) = entries.next() {
        // A repeated entry takes no more memory than a single one. All of them count, even
        // if the quality turns out to be unreadable, because reading them took as long.
        budget.charge(size_of::<Run>())?;
        if let Some(t) = entry.attribute("t") {
            let value = integer(t)?;
            // Packagers round each entry, so one can start a few ticks early.
            // Its address needs the time exactly as written.
            if start.saturating_sub(value) > previous / 8 {
                return Err("Overlapping DASH intervals.");
            }
            start = value;
        }
        let d = integer(entry.attribute("d").ok_or("Missing DASH interval.")?)?;
        if d == 0 {
            return Err("Empty DASH interval.");
        }
        let count = match entry.attribute("r") {
            None => 1,
            Some("-1") if window.live && entries.peek().is_none() => {
                let count = limit.checked_sub(start).ok_or("Missing DASH live clock.")? / d;
                if result.len == 0 {
                    result.skipped = count.saturating_sub(window.kept(scale, d));
                    start = end_tick(start, d, result.skipped)?;
                }
                count - result.skipped
            }
            Some("-1") => {
                let until = entries
                    .peek()
                    .and_then(|n| n.attribute("t"))
                    .map(integer)
                    .transpose()?
                    .unwrap_or(limit);
                until
                    .checked_sub(start)
                    .ok_or("Invalid DASH repeat.")?
                    .div_ceil(d)
            }
            Some(v) => integer(v)?.checked_add(1).ok_or("Invalid DASH repeat.")?,
        };
        start = result.push(start, d, count, MAX_SEGMENTS)?;
        previous = d;
    }
    Ok(result)
}

#[derive(Clone, Copy)]
struct Budget {
    addresses: usize,
    bytes: usize,
}

impl Budget {
    fn list(&mut self, count: usize) -> Result<()> {
        self.addresses = self.addresses.checked_sub(count).ok_or(TOO_MANY)?;
        Ok(())
    }
    fn charge(&mut self, bytes: usize) -> Result<()> {
        self.bytes = self.bytes.checked_sub(bytes).ok_or(TOO_LARGE)?;
        Ok(())
    }
}

/// The value of an essential or supplemental property, by the end of its name.
fn property<'a>(set: Node<'a, '_>, scheme: &str) -> Option<&'a str> {
    set.children()
        .filter(|n| n.has_tag_name("EssentialProperty") || n.has_tag_name("SupplementalProperty"))
        .find(|n| {
            n.attribute("schemeIdUri")
                .is_some_and(|v| v.ends_with(scheme))
        })
        .map(|n| n.attribute("value").unwrap_or_default())
}

/// Whether XVP knows the scheme of every essential property of an element (DASH-IF IOP 3.3.4).
/// `purpose` is the one that is known only for this kind of track.
fn is_understood(node: Node, purpose: Option<&str>) -> bool {
    const COLOURS: [&str; 3] = [
        "cicp:ColourPrimaries",
        "cicp:TransferCharacteristics",
        "cicp:MatrixCoefficients",
    ];
    node.children()
        .filter(|n| n.has_tag_name("EssentialProperty"))
        .all(|n| {
            let scheme = n.attribute("schemeIdUri").unwrap_or_default();
            let mut known = COLOURS.into_iter().chain(purpose);
            known.any(|known| scheme.ends_with(known))
        })
}

/// The DASH-IF property for several pictures in one image, as columns x rows.
fn tiles(rep: Node, set: Node) -> Option<Tiles> {
    let value = [rep, set]
        .iter()
        .flat_map(Node::children)
        .find_map(|node| {
            let scheme = node.attribute("schemeIdUri")?;
            let known =
                scheme.starts_with("http://dashif.org/") && scheme.ends_with("thumbnail_tile");
            known.then(|| node.attribute("value"))?
        })?;
    let (columns, rows) = value.split_once('x')?;
    let side = |v: &str| v.trim().parse().ok().filter(|v| (1..=64).contains(v));
    Some(Tiles {
        columns: side(columns)?,
        rows: side(rows)?,
        duration: None,
    })
}

fn rendition<'a, 'input>(
    rep: Node<'a, 'input>,
    window: Window,
    budget: &mut Budget,
    text_mime: Option<&str>,
    shared: &mut Inherited<'a, 'input>,
    grows: &mut Option<Time>,
) -> Result<Option<Rendition>> {
    let levels: Vec<_> = rep.ancestors().filter(Node::is_element).collect();
    let inherited = |key: &str| levels.iter().find_map(|n| n.attribute(key));
    let group = rep
        .parent_element()
        .ok_or("Missing adaptation set.")?
        .id()
        .get_usize();
    let language: String = inherited("lang").unwrap_or("").chars().take(128).collect();
    budget.charge(language.len())?;
    let bandwidth = integer(inherited("bandwidth").unwrap_or("0"))?;
    let mime = if let Some(mime) = text_mime {
        mime.to_owned()
    } else {
        let codec = inherited("codecs").ok_or("Missing DASH codec.")?;
        if codec.len() > 256 || codec.contains('"') {
            return Err("Invalid DASH codec.");
        }
        let mime = inherited("mimeType").unwrap_or_else(|| {
            if inherited("contentType") == Some("audio") {
                "audio/mp4"
            } else {
                "video/mp4"
            }
        });
        if mime.len() > 128 || mime.contains(['"', '\r', '\n']) {
            return Err("Invalid DASH MIME type.");
        }
        format!("{mime}; codecs=\"{codec}\"")
    };
    let label = if text_mime.is_some() {
        text::label(rep, &language, shared)
    } else if let Some(height) = inherited("height") {
        format!("{}p", integer(height)?)
    } else if let Some(language) = inherited("lang") {
        language.chars().take(128).collect()
    } else {
        rep.attribute("id")
            .unwrap_or("")
            .chars()
            .take(128)
            .collect()
    };
    let mut bases = Vec::new();
    let mut choice = None;
    let mut incomplete = false;
    let mut base_lead = Some(0);
    let add_lead = |total: Option<i64>, value: &str| {
        let lead = nanoseconds(value).filter(|&n| n >= 0)?;
        total?.checked_add(lead).filter(|&n| n <= 30_000_000_000)
    };
    for level in levels.iter().rev() {
        let Some(node) = shared.child(*level, "BaseURL") else {
            continue;
        };
        let Some(base) = shared.trimmed(node) else {
            if text_mime.is_some() {
                return Err("Missing text BaseURL.");
            }
            continue;
        };
        if base.len() > MAX_REFERENCE {
            return Err("DASH BaseURL too long.");
        }
        if text_mime.is_some() && (base.is_empty() || base.chars().any(char::is_control)) {
            return Err("Invalid text BaseURL.");
        }
        budget.charge(base.len())?;
        // Only the first address at each level contributes to the common live clock.
        if window.live && text_mime.is_none() {
            incomplete |= matches!(
                node.attribute("availabilityTimeComplete"),
                Some("false" | "0")
            );
            if let Some(value) = node.attribute("availabilityTimeOffset") {
                base_lead = add_lead(base_lead, value);
            }
        }
        if choice.is_none() {
            // Optional tracks can share a long run of comments between URLs.
            let scans = if text_mime.is_some() {
                MAX_VARIANTS
            } else {
                usize::MAX
            };
            let more = node
                .next_siblings()
                .take(scans)
                .take_while(|n| !n.is_element() || n.has_tag_name("BaseURL"))
                .filter(|n| n.has_tag_name("BaseURL") && n.text().is_some());
            let all: Vec<_> = more.take(MAX_MIRRORS).collect();
            if all.len() > 1 {
                choice = Some((bases.len(), all));
            }
        }
        bases.push(base.to_owned());
    }
    let mut mirrors = Vec::new();
    if let Some((at, all)) = choice {
        for (index, node) in all.into_iter().enumerate() {
            let base = shared.trimmed(node).unwrap_or_default();
            if text_mime.is_some() {
                if base.is_empty()
                    || base.len() > MAX_REFERENCE
                    || base.chars().any(char::is_control)
                {
                    continue;
                }
                // A mirror retains the entire inherited chain and its service name.
                let extra = node.attribute("serviceLocation").map_or(0, str::len);
                let bytes = bases.iter().map(String::len).sum::<usize>() - bases[at].len();
                if budget.charge(bytes + base.len() + extra).is_err() {
                    break;
                }
            } else {
                budget.charge(base.len())?;
            }
            let mut bases = bases.clone();
            bases[at] = base.into();
            mirrors.push(Mirror {
                name: node
                    .attribute("serviceLocation")
                    .map_or_else(|| index.to_string(), str::to_owned),
                bases,
            });
        }
    }
    let nodes: Vec<_> = levels
        .iter()
        .filter_map(|&n| {
            shared
                .child(n, "SegmentTemplate")
                .or_else(|| shared.child(n, "SegmentList"))
                .or_else(|| shared.child(n, "SegmentBase"))
        })
        .collect();
    let local_file = text_mime.is_some() && text::local_file(rep, &bases, shared);
    let has_base = !bases.is_empty();
    let made = |index_range, chunked, segments| Rendition {
        captions: Arc::default(),
        range: None,
        shape: Shape::default(),
        description: false,
        main: false,
        group,
        language,
        label,
        bases,
        mirrors,
        mime,
        bandwidth,
        index_range,
        tiles: None,
        chunked,
        segments,
    };
    if let Some(format) = text_mime
        && text::standalone(format, &nodes, local_file, shared)?
    {
        return Ok(Some(made(None, false, text::document(window, budget)?)));
    }
    let attr = |key: &str| nodes.iter().find_map(|n| n.attribute(key));
    let scale = u32::try_from(integer(attr("timescale").unwrap_or("1"))?)
        .ok()
        .and_then(Timescale::new)
        .ok_or("Invalid DASH timescale.")?;
    let origin = integer(attr("presentationTimeOffset").unwrap_or("0"))?;
    let offset = scale.time(origin);
    let whole = window.duration.filter(|_| !window.live);
    let until = window.period_limit.or(whole).unwrap_or(Time::MAX);
    let first = integer(attr("startNumber").unwrap_or("1"))?;
    let chunked = window.live
        && text_mime.is_none()
        && nodes
            .first()
            .is_some_and(|node| node.has_tag_name("SegmentTemplate"))
        && (incomplete || matches!(attr("availabilityTimeComplete"), Some("false" | "0")))
        && attr("initialization").is_some();
    // Offset is a request lead, not permission to seek into the future.
    // Never synthesize a segment beyond an explicit period boundary.
    let mut available = window.duration.unwrap_or_default();
    if chunked && window.duration.is_some() {
        let lead = add_lead(base_lead, attr("availabilityTimeOffset").unwrap_or("0"))
            .ok_or("Unsupported DASH availability offset.")?;
        available += Timescale::NANOSECONDS.time(lead);
        available = available.min(window.period_limit.unwrap_or(Time::MAX));
    }
    let span = if window.live {
        scale.floor(available)
    } else {
        // Packagers round the length up, to a millisecond at best. What is left
        // of it after the last whole segment is then not another segment.
        scale.ceil(available - Time::from_millis(1)).max(1)
    };
    let span = u64::try_from(span).unwrap_or(0);
    let limit = origin.checked_add(span).ok_or("DASH timeline overflow.")?;
    let template = Template {
        id: rep.attribute("id").unwrap_or(""),
        bandwidth,
    };
    let init = if let Some(path) = attr("initialization") {
        Some(Resource::new(&template.expand(path, first, 0)?, None)?)
    } else if let Some(n) = nodes
        .iter()
        .find_map(|&n| shared.child(n, "Initialization"))
    {
        let path = n
            .attribute("sourceURL")
            .or_else(|| n.attribute("range").map(|_| "#"))
            .ok_or("Missing DASH initialization.")?;
        Some(Resource::new(
            path,
            n.attribute("range").map(range).transpose()?,
        )?)
    } else {
        None
    }
    .map(Arc::new);
    // A file of its own is one attribute away from working, so say that first.
    let file_here = levels
        .split_last()
        .is_some_and(|(_, below)| below.iter().any(|n| shared.child(*n, "BaseURL").is_some()));
    let Some(list) = nodes.first() else {
        return Err(if file_here {
            NEEDS_INDEX
        } else {
            "DASH requires SegmentTemplate or SegmentList."
        });
    };
    // A fragment-only reference resolves to the current BaseURL including
    // its query. It is stripped by the host before transfer.
    if list.has_tag_name("SegmentBase") {
        if window.live || !has_base {
            return Err("SegmentBase requires a static media BaseURL.");
        }
        let (a, b) = range(attr("indexRange").ok_or(NEEDS_INDEX)?)?;
        let index_range = Resource::new("#", Some((a, b)))?;
        // The setup of such a file is what comes before its index.
        let init = match init {
            None if a > 0 => Some(Arc::new(Resource::new("#", Some((0, a - 1)))?)),
            init => init,
        };
        if b - a >= 1024 * 1024 || init.is_none() {
            return Err("Invalid DASH index or initialization.");
        }
        budget.charge((b - a + 1) as usize)?;
        let segments = Index {
            offset,
            until,
            timing: Timeline::default(),
            first: 1,
            scale,
            init,
            media: String::new(),
            id: String::new(),
            bandwidth,
            list: Vec::new(),
        };
        return Ok(Some(made(Some(index_range), false, segments)));
    }
    let line = nodes
        .iter()
        .find_map(|&n| shared.child(n, "SegmentTimeline"));
    if text_mime.is_some()
        && let Some(line) = line
    {
        shared.text_timeline(line)?;
    }
    // SegmentURL children are inherited as one list. A local list can
    // override timing or numbering without replacing the media addresses.
    let source = if list.has_tag_name("SegmentList") {
        nodes
            .iter()
            .copied()
            .take_while(|n| n.has_tag_name("SegmentList"))
            .find(|&n| shared.child(n, "SegmentURL").is_some())
            .ok_or("Missing DASH segment list.")?
    } else {
        *list
    };
    let addresses = shared.addresses(source, source.parent_element() != Some(rep))?;
    if text_mime.is_some() && addresses.needs_file && !local_file {
        return Err("Missing DASH text range source.");
    }
    budget.charge(addresses.bytes)?;
    let urls = &addresses.urls;
    // The end and the length of the last segment, if the clock alone tells of the next one.
    let mut open = None;
    let timing = if let Some(line) = line {
        let timing = timeline(line, limit, window, scale, budget)?;
        let last = line.children().rfind(|n| n.has_tag_name("S"));
        let repeats = last.is_some_and(|n| n.attribute("r") == Some("-1"));
        if let Some(run) = timing.runs.last().filter(|_| repeats) {
            let count = (timing.len - run.index) as u64;
            open = Some((run.tick + run.duration * count, run.duration));
        }
        timing
    } else {
        let d = integer(attr("duration").ok_or("Missing DASH segment duration.")?)?;
        if d == 0 {
            return Err("Invalid DASH segment duration.");
        }
        budget.charge(size_of::<Run>())?;
        let mut line = Timeline::default();
        let count = if !urls.is_empty() {
            urls.len() as u64
        } else if window.live {
            let complete = span / d;
            line.skipped = complete.saturating_sub(window.kept(scale, d));
            complete - line.skipped
        } else {
            span.div_ceil(d)
        };
        let end = line.push(end_tick(origin, d, line.skipped)?, d, count, MAX_SEGMENTS)?;
        open = Some((end, d));
        line
    };
    if let Some((end, d)) = open.filter(|_| window.live && urls.is_empty())
        && window.duration.is_some()
    {
        let next = scale.time(end_tick(end, d, 1)?) - offset;
        if next <= until {
            sooner(grows, next - available);
        }
    }
    // A new live period may be announced before its first complete fragment.
    if timing.len == 0 && window.live && window.duration.is_some() && urls.is_empty() {
        return Ok(None);
    }
    // The live clock can trim an open repeat. Require a complete list
    // before applying the same offset to the addresses and start number.
    let expired = urls.len().saturating_sub(timing.len);
    if timing.len == 0
        || (!urls.is_empty() && (urls.len() < timing.len || expired as u64 != timing.skipped))
    {
        return Err("Inconsistent DASH segment list.");
    }
    budget.list(urls.len())?;
    let mut list = addresses.into_owned().urls;
    list.drain(..expired);
    let first = first
        .checked_add(timing.skipped)
        .ok_or("DASH segment number overflow.")?;
    first
        .checked_add((timing.len - 1) as u64)
        .ok_or("DASH segment number overflow.")?;
    let media = attr("media").unwrap_or("");
    budget.charge(media.len() + template.id.len())?;
    let segments = Index {
        offset,
        until,
        timing,
        first,
        scale,
        init,
        media: media.into(),
        id: template.id.into(),
        bandwidth,
        list,
    };
    // The final number and time have the widest decimal expansions.
    segments.get(segments.len() - 1)?;
    segments.check()?;
    Ok(Some(made(None, chunked, segments)))
}

/// Keep the shorter one of two waits.
fn sooner(wait: &mut Option<Time>, other: Time) {
    *wait = Some(wait.map_or(other, |wait| wait.min(other)));
}

/// These limits are for the manifest as a whole, and not for one quality.
const TOO_LARGE: &str = "DASH manifest too large.";
const TOO_MANY: &str = "Too many DASH segments.";
/// A file alone, or a SegmentBase without its index range, is one attribute short.
const NEEDS_INDEX: &str =
    "DASH requires SegmentTemplate, SegmentList or a SegmentBase with indexRange.";

/// Why a manifest is refused without a key system.
pub(crate) const PROTECTED: &str = "Protected DASH requires a configured key system.";
/// Why a manifest is refused that leaves the tracks of a period to another file.
pub(crate) const REMOTE: &str = "DASH with periods on another server is not supported.";
/// Why a manifest is refused whose only picture or sound asks for something unknown.
pub(crate) const UNKNOWN: &str = "DASH with an unknown essential property is not supported.";

fn document(input: &str) -> Result<Document<'_>> {
    let options = ParsingOptions {
        // A film with a timeline per track has several nodes per segment.
        nodes_limit: 500_000,
        ..Default::default()
    };
    Document::parse_with_options(input, options).map_err(|_| "Malformed DASH XML.")
}

/// Whether a manifest describes a live presentation, even one that cannot be
/// played. Reads it from the start, so ask only to explain a failure.
pub(crate) fn is_live(manifest: &str) -> bool {
    document(manifest).is_ok_and(|d| d.root_element().attribute("type") == Some("dynamic"))
}

/// Resolve the age of an availabilityStartTime using the host UTC clock.
/// Explicit timelines need no clock unless the final repeat is open-ended.
/// Set `has_keys` only after a host key system has been attached.
pub fn parse_at(
    input: &str,
    has_keys: bool,
    age: impl FnOnce(&str) -> Option<Time>,
) -> Result<Presentation> {
    if input.len() > MAX_MANIFEST_BYTES {
        return Err(TOO_LARGE);
    }
    refuse_page(input)?;
    // Whatever is no HLS playlist comes here, such as an error as JSON.
    let start = input.trim_start_matches('\u{feff}').trim_start();
    if !start.starts_with('<') {
        return Err("The address does not lead to a stream.");
    }
    let doc = document(input)?;
    let root = doc.root_element();
    if !root.has_tag_name("MPD") {
        return Err("Missing MPD.");
    }
    let live = match root.attribute("type").unwrap_or("static") {
        "static" => false,
        "dynamic" => true,
        _ => return Err("Unknown DASH presentation type."),
    };
    let mut periods = root
        .children()
        .filter(|n| n.has_tag_name("Period"))
        // An ad service that has no ad leaves an empty one behind.
        .filter(|n| n.attribute("duration").map(time) != Some(Ok(Time::ZERO)))
        .peekable();
    let declared = |key: &str| root.attribute(key).map(time).transpose();
    let mut budget = Budget {
        addresses: MAX_ADDRESSES,
        bytes: 8 * 1024 * 1024,
    };
    let mut shared = Inherited::default();
    let mut presentation = Presentation {
        duration: None,
        grows: None,
        delay: declared("suggestedPresentationDelay")?.unwrap_or(Time::from_millis(6000)),
        refresh: root
            .attribute("minimumUpdatePeriod")
            .map(duration)
            .transpose()?
            .filter(|n| *n != 0) // Zero leaves the time to the player.
            .or(Some(2_000_000_000))
            .filter(|_| live)
            .map(|n| Duration::from_nanos(n.clamp(250_000_000, 30_000_000_000).cast_unsigned())),
        periods: Vec::new(),
        window: None,
        began: root
            .attribute("availabilityStartTime")
            .filter(|_| live)
            .and_then(super::hls::date),
        location: child(root, "Location")
            .and_then(|n| n.text())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty() && v.len() <= MAX_REFERENCE),
        steering: child(root, "ContentSteering").and_then(|n| {
            Some((
                n.text()?.trim().to_owned(),
                n.attribute("defaultServiceLocation")
                    .unwrap_or_default()
                    .to_owned(),
            ))
        }),
    };
    // A declared latency target is more specific than the suggested delay.
    if let Some(target) = child(root, "ServiceDescription")
        .and_then(|n| child(n, "Latency"))
        .and_then(|n| n.attribute("target"))
        .and_then(nanoseconds) // Milliseconds, read a thousand times too long.
        .map(|n| n / 1000)
        .filter(|n| (500_000_000..=60_000_000_000).contains(n))
    {
        presentation.delay = Timescale::NANOSECONDS.time(target);
    }
    let elapsed = root.attribute("availabilityStartTime").and_then(age);
    let total = declared("mediaPresentationDuration")?;
    // A live presentation that states its end is over once that has passed.
    let over = live
        && total.is_some_and(|end| match elapsed {
            Some(now) => now >= end,
            None => root.attribute("minimumUpdatePeriod").is_none(),
        });
    if over {
        presentation.refresh = None;
        presentation.duration = total;
    }
    // A service that does not state how far a viewer can go back keeps everything. It
    // lists that, or else only the clock counts it. Then an hour has to do, because
    // some count from 1970 and keep much less.
    let stated = declared("timeShiftBufferDepth")?;
    let depth = stated.unwrap_or(Time::MAX);
    let counted = stated.unwrap_or(Time::from_millis(3_600_000));
    let mut boundary = None;
    let mut count = 0;
    let mut nodes = Vec::new();
    let mut text_periods = Vec::new();
    let mut trick_periods = Vec::new();
    let mut grows = None;
    'period: while let Some(period) = periods.next() {
        count += 1;
        if count > MAX_PERIODS {
            return Err("Too many DASH periods.");
        }
        let start = period
            .attribute("start")
            .map(time)
            .transpose()?
            .or(boundary)
            .unwrap_or_default();
        // Each text is rounded on its own.
        const ROUNDING: Time = Time::from_millis(1);
        /// How far a period can end from where the next one starts.
        const SEAM: Time = Time::from_millis(100);
        // The first one can start later than zero: a show that ended loses what expired.
        if boundary.is_some_and(|expected: Time| !expected.is_near(start, ROUNDING)) {
            return Err("Noncontiguous DASH periods.");
        }
        let until = match periods.peek() {
            Some(next) => next.attribute("start").map(time).transpose()?,
            None => total.filter(|end| !live || *end > start),
        };
        let declared = period
            .attribute("duration")
            .map(time)
            .transpose()?
            .map(|d| d + start);
        let follows = periods.peek().is_some();
        let before = boundary;
        // The tools behind a film and its ads round in their own ways, so the next one tells
        // where this one ends.
        boundary = until.filter(|_| follows).or(declared).or(until);
        let rounding = if follows { SEAM } else { ROUNDING };
        if boundary.is_some_and(|end| end < start)
            || declared
                .zip(until)
                .is_some_and(|(a, b)| !a.is_near(b, rounding))
        {
            return Err("Inconsistent DASH period duration.");
        }
        if boundary == Some(start) {
            boundary = before;
            continue;
        }
        if boundary.is_none() && (!live || periods.peek().is_some()) {
            return Err("Missing DASH duration.");
        }
        // Nothing of it lies in the gap before the next one.
        let ends = declared.filter(|end| boundary.is_none_or(|next| *end < next));
        let ends = ends.or(boundary);
        let mut span = ends.map(|end| end - start);
        let mut retained = counted;
        if live {
            if let Some(now) = elapsed {
                if start >= now {
                    sooner(&mut grows, start - now);
                    continue;
                }
                if boundary.is_some_and(|end| end <= now - depth) {
                    continue;
                }
                let end = ends.unwrap_or(now).min(now);
                span = Some(end - start);
                // The DVR depth applies to the presentation, not to each period.
                retained = counted - (now - end);
            }
        } else {
            presentation.duration = Some(boundary.ok_or("Missing DASH duration.")?);
        }
        let window = Window {
            duration: span,
            live,
            depth: retained,
            period_limit: ends.map(|end| end - start),
        };
        let mut current = Period {
            end: boundary,
            start,
            video: Vec::new(),
            audio: Vec::new(),
            text: Vec::new(),
            images: Vec::new(),
            trick: Vec::new(),
            events: Vec::new(),
        };
        let mut trick = Vec::new();
        let mut has_text = false;
        // Why a picture or a sound is left out.
        let mut unread = [Vec::new(), Vec::new()];
        let mut ignored = [false; 2];
        for set in period
            .children()
            .filter(|n| n.has_tag_name("AdaptationSet"))
        {
            // Key frames for scrubbing. They cannot play as a film.
            if property(set, "trickmode").is_some() {
                if is_understood(set, Some("trickmode"))
                    && trick.len() < MAX_VARIANTS
                    && let Some(ids) = property(set, "http://dashif.org/guidelines/trickmode")
                {
                    trick.push((set, ids));
                }
                continue;
            }
            // H.273 transfer characteristics.
            let range = match property(set, "cicp:TransferCharacteristics") {
                Some("16") => Some("PQ"),
                Some("18") => Some("HLG"),
                Some("1" | "6" | "13" | "14" | "15") => Some("SDR"),
                _ => None,
            };
            let description = set.children().any(|node| {
                let named = node.has_tag_name("Role") || node.has_tag_name("Accessibility");
                let scheme = node.attribute("schemeIdUri");
                let purpose = (scheme, node.attribute("value"));
                // The second one is how broadcasters say it.
                named
                    && matches!(
                        purpose,
                        (Some("urn:mpeg:dash:role:2011"), Some("description"))
                            | (Some("urn:tva:metadata:cs:AudioPurposeCS:2007"), Some("1"))
                    )
            });
            let main = set.children().any(|node| {
                node.has_tag_name("Role")
                    && node.attribute("schemeIdUri") == Some("urn:mpeg:dash:role:2011")
                    && node.attribute("value") == Some("main")
            });
            let services = Arc::new(text::closed_captions(set));
            let plays = is_understood(set, None);
            // Without its grid, a preview would show all of its pictures at once.
            let previews = |node| {
                is_understood(node, None)
                    || is_understood(node, Some("thumbnail_tile")) && tiles(node, node).is_some()
            };
            let set_previews = previews(set);
            for rep in set.children().filter(|n| n.has_tag_name("Representation")) {
                let kind = ["contentType", "mimeType"]
                    .iter()
                    .find_map(|key| rep.attribute(*key).or_else(|| set.attribute(*key)))
                    .unwrap_or("");
                let mut has = |name| rep.ancestors().any(|n| shared.child(n, name).is_some());
                let locked = !has_keys && has("ContentProtection");
                let is_image = kind == "image" || kind.starts_with("image/");
                let understood = if is_image {
                    set_previews && previews(rep)
                } else {
                    plays && is_understood(rep, None)
                };
                let (target, unread, ignored) = match kind {
                    _ if kind == "video" || kind.starts_with("video/") => {
                        (&mut current.video, &mut unread[0], &mut ignored[0])
                    }
                    _ if kind == "audio" || kind.starts_with("audio/") => {
                        (&mut current.audio, &mut unread[1], &mut ignored[1])
                    }
                    _ if locked || !understood => continue,
                    _ if is_image => {
                        // Previews are optional. Ignore a damaged description.
                        let (shared, grows) = (&mut shared, &mut grows);
                        let image = rendition(rep, window, &mut budget, Some(kind), shared, grows);
                        if let Ok(Some(mut image)) = image
                            && current.images.len() < MAX_VARIANTS
                        {
                            image.tiles = tiles(rep, set);
                            current.images.push(image);
                        }
                        continue;
                    }
                    _ => {
                        has_text = has_text || text::is_text(rep, set);
                        continue;
                    }
                };
                if !understood {
                    *ignored = true;
                    continue;
                }
                // A longer ladder plays from the representations listed first.
                if target.len() + unread.len() >= MAX_VARIANTS {
                    continue;
                }
                let level = if locked {
                    Err(PROTECTED)
                } else if rep.ancestors().any(|n| n.attribute("codecs").is_some()) {
                    rendition(rep, window, &mut budget, None, &mut shared, &mut grows)
                } else {
                    // Without a codec it cannot be checked against the device. Play the others.
                    continue;
                };
                let mut level = match level {
                    Ok(Some(level)) => level,
                    Ok(None) => continue 'period,
                    Err(reason @ (TOO_LARGE | TOO_MANY)) => return Err(reason),
                    // Services add qualities for newer devices. Play the others here, too.
                    Err(reason) => {
                        unread.push(reason);
                        continue;
                    }
                };
                let is_sound = kind == "audio" || kind.starts_with("audio/");
                if is_sound {
                    level.label = text::label(rep, &level.language, &mut shared);
                } else {
                    level.captions = Arc::clone(&services);
                }
                level.description = description && is_sound;
                level.main = main;
                level.range = range;
                level.shape = Shape::dash(|key| rep.attribute(key).or_else(|| set.attribute(key)));
                level.shape.channels = [rep, set]
                    .iter()
                    .flat_map(|node| node.children())
                    .filter(|node| node.has_tag_name("AudioChannelConfiguration"))
                    .find_map(|node| {
                        dash_channels(node.attribute("schemeIdUri")?, node.attribute("value")?)
                    });
                target.push(level);
            }
        }
        // Nobody wants a film without its sound, or without its picture.
        let played = [&current.video, &current.audio];
        for ((played, unread), ignored) in played.into_iter().zip(unread).zip(ignored) {
            let reason = unread.first().copied().or(ignored.then_some(UNKNOWN));
            if let Some(reason) = reason.filter(|_| played.is_empty()) {
                return Err(reason);
            }
        }
        if current.video.is_empty() && current.audio.is_empty() {
            if period.has_attribute(("http://www.w3.org/1999/xlink", "href")) {
                return Err(REMOTE);
            }
            return Err("No playable DASH representation.");
        }
        sort_by_key(&mut current.video, |r| r.bandwidth);
        sort_by_key(&mut current.audio, |r| u64::from(!r.main));
        sort_by_key(&mut current.images, |r| r.bandwidth);
        if has_text {
            text_periods.push((presentation.periods.len(), period, window));
        }
        if !trick.is_empty() && current.images.is_empty() {
            trick_periods.push((presentation.periods.len(), trick, window));
        }
        presentation.periods.push(current);
        nodes.push(period);
    }
    if presentation.periods.is_empty() {
        return Err("Missing DASH period.");
    }
    if live {
        let mut window = LiveWindow::from_periods(&presentation.periods, depth, presentation.delay)
            .ok_or("Empty DASH live window.")?;
        if let Some(now) = elapsed
            && presentation
                .periods
                .last()
                .is_some_and(|p| p.video.iter().chain(&p.audio).any(|r| r.chunked))
            && now < window.end
        {
            if now <= window.start {
                return Err("No published DASH chunks.");
            }
            window.end = now;
            window.join = (now - presentation.delay.max(CLOSEST)).max(window.start);
        }
        presentation.window = Some(window);
    }
    // Reserve the shared limits for all required tracks first, including
    // later periods. Optional text can use only the remaining budget.
    for (index, node, window) in text_periods {
        let (shared, grows) = (&mut shared, &mut grows);
        let found = text::discover(node, window, &mut budget, shared, grows);
        presentation.periods[index].text = found;
    }
    // A broken preview must not take the budget of a later recording.
    for (index, sets, window) in trick_periods {
        let period = &mut presentation.periods[index];
        let videos = period
            .video
            .iter()
            .filter_map(|r| doc.get_node(r.group.into())?.attribute("id"));
        let trick = &mut period.trick;
        for (set, ids) in sets {
            if !ids
                .split_ascii_whitespace()
                .any(|id| videos.clone().any(|v| v == id))
            {
                continue;
            }
            for rep in set.children().filter(|n| n.has_tag_name("Representation")) {
                if trick.len() >= MAX_VARIANTS {
                    break;
                }
                if !is_understood(rep, Some("trickmode"))
                    || rep
                        .ancestors()
                        .any(|n| shared.child(n, "ContentProtection").is_some())
                {
                    continue;
                }
                let video = rendition(rep, window, &mut budget, None, &mut shared, &mut None);
                if let Ok(Some(video)) = video
                    && video.mime.starts_with("video/")
                    && video
                        .segments
                        .get(0)
                        .is_ok_and(|s| s.init.is_some() && !s.media.path.is_empty())
                {
                    trick.push(video);
                }
            }
        }
        sort_by_key(trick, |r| r.bandwidth);
    }
    events::fill(&mut presentation.periods, &nodes, live);
    presentation.grows = grows.filter(|_| presentation.refresh.is_some());
    Ok(presentation)
}

mod events;
mod inherited;
mod sidx;
mod text;
mod write;
pub use sidx::{IndexBudget, IndexReader, IndexStep};

#[cfg(test)]
mod tests;
