//! Play against a simulated host that enforces every rule of the interface.

mod choice;
mod extras;
mod live;
mod offline;
mod pace;
mod rate;
mod routes;
mod text;

use super::*;
use crate::{captions::Cue, memory::Memory, time::Timescale};
use live::Live;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

const SEGMENT: i64 = 2_000;
const LENGTH: i64 = 20_000;
/// The media clocks do not start at zero, as in most recordings.
const ORIGIN: i64 = 10_000;
const STEP: u64 = 10;
/// Where everything is on each server.
const ROOT: &str = ".test/film/";
/// What the clock of the device shows at the start, in seconds since 1970.
const DATE: i64 = 1_700_000_000;

fn ms(milliseconds: i64) -> Time {
    Time::from_millis(milliseconds)
}

fn wait(milliseconds: u64) -> Duration {
    Duration::from_millis(milliseconds)
}

/// Every quality counts time on a clock of its own.
fn manifest() -> &'static str {
    static TEXT: LazyLock<String> = LazyLock::new(|| {
        let set = |kind: &str, items: &[(&str, &str, u32, i64)]| {
            let items = items.iter().map(|(id, codecs, bandwidth, scale)| {
                let height = id.strip_prefix('v').map_or(String::new(), |height| {
                    format!(r#"width="{height}" height="{height}""#)
                });
                let (duration, offset) = (scale * SEGMENT / 1000, scale * ORIGIN / 1000);
                format!(
                    r#"<Representation id="{id}" codecs="{codecs}" bandwidth="{bandwidth}" {height}>
                <SegmentTemplate timescale="{scale}" duration="{duration}"
                presentationTimeOffset="{offset}" initialization="$RepresentationID$/setup"
                media="$RepresentationID$/$Number$"/></Representation>"#
                )
            });
            let items: String = items.collect();
            format!(r#"<AdaptationSet mimeType="{kind}/mp4">{items}</AdaptationSet>"#)
        };
        let video = [
            ("v1080", "avc1.640028", 4_000_000, 30_000),
            ("v360", "avc1.4d401e", 400_000, 12_800),
            ("v720", "avc1.64001f", 1_500_000, 90_000),
            ("v2160", "hvc1.1.6.L150", 9_000_000, 90_000),
        ];
        let audio = [("sound", "mp4a.40.2", 128_000, 48_000)];
        let (video, audio) = (set("video", &video), set("audio", &audio));
        format!(
            r#"<MPD type="static" mediaPresentationDuration="PT20S">
        <Period>{video}{audio}</Period></MPD>"#
        )
    });
    &TEXT
}

/// How far the sound of the HLS film starts behind its picture.
const LAG: i64 = 20;

/// The same film as HLS with an ad of two segments after the fourth. The ad has
/// a clock of its own, and the film goes on where it stopped.
fn master() -> &'static str {
    static TEXT: LazyLock<String> = LazyLock::new(|| {
        let variant = |id: &str, codec: &str, bandwidth: u32| {
            let height = &id[1..];
            format!(
                "#EXT-X-STREAM-INF:BANDWIDTH={bandwidth},CODECS=\"{codec},mp4a.40.2\",\
             RESOLUTION={height}x{height},AUDIO=\"a\"\n{id}/list\n"
            )
        };
        let variants: String = [
            ("v1080", "avc1.640028", 4_000_000),
            ("v360", "avc1.4d401e", 400_000),
            ("v2160", "hvc1.1.6.L150", 9_000_000),
            ("v720", "avc1.64001f", 1_500_000),
        ]
        .map(|(id, codec, bandwidth)| variant(id, codec, bandwidth))
        .concat();
        format!(
            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"English\",DEFAULT=YES,\
         URI=\"sound/list\"\n{variants}"
        )
    });
    &TEXT
}

/// The segments of one HLS quality. A transport stream has no setups.
fn playlist(folder: &str, setups: bool) -> String {
    playlist_with(folder, setups, SEGMENT, |_| "")
}

/// The same with segments of another length, and with more lines before some.
fn playlist_with(
    folder: &str,
    setups: bool,
    length: i64,
    extra: impl Fn(i64) -> &'static str,
) -> String {
    let mut text = "#EXTM3U\n#EXT-X-TARGETDURATION:3\n".to_owned();
    let mut last = None;
    for (number, piece) in (1..).zip(pieces(master(), length)) {
        if last.is_some_and(|last| last != piece.stretch) {
            text += "#EXT-X-DISCONTINUITY\n";
        }
        if setups && last != Some(piece.stretch) {
            text += &format!("#EXT-X-MAP:URI=\"{folder}setup\"\n");
        }
        last = Some(piece.stretch);
        let seconds = piece.length as f64 / 1000.0;
        text += &format!("{}#EXTINF:{seconds:?},\n{folder}{number}\n", extra(number));
    }
    text + "#EXT-X-ENDLIST\n"
}

/// A playlist that says a little too much about every segment.
fn rounded(text: &str, by: i64) -> String {
    if by == 0 {
        return text.to_owned();
    }
    let line = |line: &str| match line.strip_prefix("#EXTINF:") {
        Some(seconds) => {
            let seconds: f64 = seconds.trim_end_matches(',').parse().unwrap();
            format!("#EXTINF:{:.3},\n", seconds + by as f64 / 1000.0)
        }
        None => format!("{line}\n"),
    };
    text.lines().map(line).collect()
}

/// The film as one file for each quality, with an index inside. Its setup takes
/// 100 bytes, the index what it needs, and every segment 1000 bytes.
fn files() -> &'static str {
    static TEXT: LazyLock<String> = LazyLock::new(|| {
        let set = |kind: &str, items: &[(&str, &str, u32)]| {
            let items = items.iter().map(|(id, codecs, bandwidth)| {
                format!(
                    r#"<Representation id="{id}" codecs="{codecs}" bandwidth="{bandwidth}">
                <BaseURL>{id}/file</BaseURL>
                <SegmentBase timescale="1000" presentationTimeOffset="{ORIGIN}"
                indexRange="100-{}"><Initialization range="0-99"/></SegmentBase>
                </Representation>"#,
                    MEDIA - 1
                )
            });
            let items: String = items.collect();
            format!(r#"<AdaptationSet mimeType="{kind}/mp4">{items}</AdaptationSet>"#)
        };
        let video = [
            ("v1080", "avc1.640028", 4_000_000),
            ("v360", "avc1.4d401e", 400_000),
            ("v720", "avc1.64001f", 1_500_000),
        ];
        let (video, audio) = (
            set("video", &video),
            set("audio", &[("sound", "mp4a.40.2", 128_000)]),
        );
        format!(
            r#"<MPD type="static" mediaPresentationDuration="PT20S">
        <Period>{video}{audio}</Period></MPD>"#
        )
    });
    &TEXT
}

/// Where the segments of such a file start.
const MEDIA: u64 = 100 + 32 + 12 * (LENGTH / SEGMENT) as u64;

fn index() -> Vec<u8> {
    let count = (LENGTH / SEGMENT) as u32;
    let name = u32::from_be_bytes(*b"sidx");
    let head = [32 + 12 * count, name, 0, 1, 1000, ORIGIN as u32, 0, count];
    let entries = (0..count).flat_map(|_| [1000, SEGMENT as u32, 0]);
    head.into_iter()
        .chain(entries)
        .flat_map(u32::to_be_bytes)
        .collect()
}

/// What a range of such a file holds.
fn part_of(folder: &str, first: u64) -> String {
    match first {
        0 => format!("{folder}/setup"),
        100 => format!("{folder}/index"),
        _ => format!("{folder}/{}", (first - MEDIA) / 1000 + 1),
    }
}

/// A segment: when it starts on the clock of its recording, how long it takes and
/// which stretch it belongs to.
#[derive(Clone, Copy)]
struct Piece {
    start: i64,
    length: i64,
    stretch: usize,
}

/// How long a film is, in milliseconds.
fn length_of(source: &str) -> i64 {
    if source.contains("PT60S") {
        rate::LONG
    } else {
        LENGTH
    }
}

/// The film in segments of one length. Every stretch that was recorded in one go
/// starts with a segment of its own, so the one before can be shorter.
fn pieces(source: &str, length: i64) -> impl Iterator<Item = Piece> {
    let halves = source.matches("<Period").count() == 2;
    let stretches: &[(i64, i64)] = match (source.starts_with("#EXTM3U"), halves) {
        (true, _) => &[(1_000_000, 8_000), (0, 4_000), (1_008_000, 8_000)],
        (_, true) => &[(ORIGIN, LENGTH / 2)],
        _ if length_of(source) > LENGTH => &[(ORIGIN, rate::LONG)],
        _ => &[(ORIGIN, LENGTH)],
    };
    let stretches = stretches.iter().enumerate();
    stretches.flat_map(move |(stretch, &(clock, all))| {
        let starts = (0..all).step_by(length as usize);
        starts.map(move |at| Piece {
            start: clock + at,
            length: length.min(all - at),
            stretch,
        })
    })
}

/// A DASH film whose sound comes in segments of another length.
fn uneven(source: &str, sound: i64) -> String {
    let usual = format!("duration=\"{}\"", 48 * SEGMENT);
    source.replace(&usual, &format!("duration=\"{}\"", 48 * sound))
}

/// Whether a path is a segment. Their names are numbers.
fn is_segment(path: &str) -> bool {
    let name = path.split('?').next().unwrap_or_default();
    name.ends_with(|c: char| c.is_ascii_digit())
}

/// The quality and the number of a segment, or of a part of it.
fn segment_of(path: &str) -> (&str, i64) {
    let (quality, name) = path.split_once('/').unwrap();
    let number = name.split(['.', '?']).next().unwrap();
    (quality, number.parse().unwrap())
}

/// How a download goes: bits per millisecond, or a failure.
type Network = dyn FnMut(&str, u32) -> Result<u64, Failure>;

struct Transfer {
    id: RequestId,
    began: u64,
    /// When the server begins to answer.
    answered: u64,
    /// When the host tells that a segment has begun to arrive.
    starts: Option<u64>,
    ends: u64,
    result: Result<u32, Failure>,
}

impl Transfer {
    fn took(&self, now: u64) -> Took {
        Took {
            all: wait(now - self.began),
            wait: wait(self.answered.min(now) - self.began),
        }
    }
}

/// What a server answers at a moment instead of what was asked for.
type Trouble = dyn FnMut(&str, &str, u64) -> Option<Failure>;

struct Host {
    engine: Engine,
    trouble: Box<Trouble>,
    /// The server of every request, and of every segment that arrived.
    servers: HashMap<RequestId, String>,
    served: Vec<String>,
    /// The servers that the manifest of a live service names.
    mirrors: &'static [&'static str],
    /// What a steering service answers, one after the other.
    steering: Vec<&'static str>,
    /// When it was asked, and with which parameters.
    asked: Vec<(u64, String)>,
    /// A server whose live lists stop at a moment.
    stuck: Option<(&'static str, u64)>,
    source: Cow<'static, str>,
    /// The length of the segments that carry the pictures, and of those with the sound.
    length: i64,
    sound: i64,
    live: Option<Live>,
    /// What the clock of the device shows at the start.
    date: i64,
    now: u64,
    network: Box<Network>,
    /// Milliseconds until a server begins to answer.
    latency: u64,
    /// Whether something on the way hands over a segment only once it has all of it.
    lumps: bool,
    /// Whether no server says how large a segment is.
    vague: bool,
    decodes: fn(&str) -> bool,
    answers: Vec<bool>,
    transfers: Vec<Transfer>,
    /// The path of everything requested and not dropped, and whether it is here.
    kept: HashMap<RequestId, (String, bool)>,
    tries: HashMap<String, u32>,
    /// What was asked for in spite of every cache.
    fresh: Vec<String>,
    last: u32,
    /// Whether the output takes media while it arrives.
    early: bool,
    /// Whether the output can show again what it had before a seek.
    keeps: bool,
    /// How many milliseconds a playlist adds to every segment.
    rounds: i64,
    /// How many requests were for something that is not there.
    missed: u32,
    /// The requests for timeline pictures.
    asides: Vec<RequestId>,
    /// The moment that the viewer points at.
    pointed: Option<Time>,
    /// The media and the view of every picture for the timeline.
    pointers: Vec<Option<(String, View)>>,
    /// Every whole segment that the output has of each track.
    stock: Vec<(Track, Time, Time)>,
    /// Media that the output has a part of, and what it will have at the end.
    arriving: HashMap<RequestId, (Track, Time)>,
    /// What the output holds of each track, and whether that is all.
    output: HashMap<Track, (Time, bool)>,
    /// The qualities that were open when the engine decided on a segment, which can
    /// arrive in another one.
    open: HashMap<(Track, String), Vec<usize>>,
    /// The shift of each recording.
    recordings: HashMap<u64, Time>,
    /// When the clock of a transport stream starts over.
    turns: Option<Time>,
    /// Whether no segment says when it starts.
    timeless: bool,
    subtitles: Vec<Subtitle>,
    /// Every stretch of subtitles that the engine gave.
    cues: Vec<(Time, Time, Option<Vec<Cue>>)>,
    /// What the output lacks between the media that it holds.
    holes: Vec<(Track, Time, Time)>,
    /// How far the output gets, until something changes.
    ahead: Option<Time>,
    /// Every hole that there ever was because nobody has what belongs there.
    missing: Vec<(Track, Time, Time)>,
    /// Texts that the server has as well.
    files: HashMap<String, String>,
    /// Segments that the playlist of a quality declares missing.
    gaps: fn(&str, i64) -> bool,
    /// Segments that nobody can use although their quality lists them.
    lacks: fn(&str, i64) -> bool,
    /// Whether the sound plays on where only the picture has a hole. No picture
    /// from behind it appears then until the engine goes there.
    drags: bool,
    /// Where the last seek went.
    came: Time,
    /// Since when no picture appears although there is one.
    frozen: Option<u64>,
    /// How often it tells its position, in milliseconds. One that is not told at once
    /// comes together with the news that nothing is left.
    reports: u64,
    /// Whether every HLS segment is encrypted.
    locked: bool,
    /// What a disk holds, if there is no network.
    disk: Option<Box<offline::Disk>>,
    /// Which segments have headers for themselves and those behind them. All do if this
    /// says nothing.
    heads: Option<fn(&str, i64) -> bool>,
    /// The segments whose headers the host knows.
    known: HashSet<String>,
    /// What arrived without its headers.
    headless: Vec<(RequestId, Event<'static>)>,
    /// The segments that were asked for because of their headers.
    sources: Vec<RequestId>,
    /// Where the output shows each live segment, and what it should show there.
    shown: HashMap<i64, Time>,
    timeline: (Time, Time, bool),
    position: Time,
    /// How fast the output plays.
    rate: f64,
    running: bool,
    /// The output stops when it holds less than this.
    reserve: Time,
    status: Vec<Status>,
    played: Vec<String>,
    error: Option<Error>,
    /// When the media of a segment began to arrive, or all of it had.
    arrivals: Vec<(Duration, Event<'static>)>,
    /// A second engine that hears the same, and what it says.
    twin: Option<(Engine, Vec<Command>)>,
    commands: Vec<Command>,
    /// Whether to print them.
    show: bool,
}

impl Host {
    fn new(network: impl FnMut(&str, u32) -> Result<u64, Failure> + 'static) -> Self {
        Self {
            engine: Engine::default(),
            trouble: Box::new(|_, _, _| None),
            servers: HashMap::new(),
            served: Vec::new(),
            mirrors: &[],
            steering: Vec::new(),
            asked: Vec::new(),
            stuck: None,
            source: manifest().into(),
            length: SEGMENT,
            sound: SEGMENT,
            live: None,
            date: DATE,
            now: 0,
            network: Box::new(network),
            latency: 20,
            lumps: false,
            vague: false,
            decodes: |mime| !mime.contains("hvc1"),
            answers: Vec::new(),
            transfers: Vec::new(),
            kept: HashMap::new(),
            tries: HashMap::new(),
            fresh: Vec::new(),
            last: 0,
            early: false,
            keeps: false,
            asides: Vec::new(),
            pointed: None,
            pointers: Vec::new(),
            stock: Vec::new(),
            arriving: HashMap::new(),
            output: HashMap::new(),
            open: HashMap::new(),
            recordings: HashMap::new(),
            turns: None,
            timeless: false,
            subtitles: Vec::new(),
            cues: Vec::new(),
            holes: Vec::new(),
            ahead: None,
            missing: Vec::new(),
            files: HashMap::new(),
            gaps: |_, _| false,
            lacks: |_, _| false,
            drags: false,
            came: Time::ZERO,
            frozen: None,
            reports: STEP,
            locked: false,
            disk: None,
            heads: None,
            known: HashSet::new(),
            headless: Vec::new(),
            sources: Vec::new(),
            shown: HashMap::new(),
            rounds: 0,
            missed: 0,
            timeline: (Time::ZERO, Time::ZERO, false),
            position: Time::ZERO,
            rate: 1.0,
            running: false,
            reserve: Time::ZERO,
            status: vec![Status::Loading],
            played: Vec::new(),
            error: None,
            arrivals: Vec::new(),
            twin: None,
            commands: Vec::new(),
            show: false,
        }
    }

    fn send(&mut self, event: Event<'_>) {
        let now = wait(self.now);
        match event {
            Event::Started { id, start } => {
                self.arrivals.push((now, Event::Started { id, start }));
            }
            Event::Stored {
                id,
                bytes,
                took,
                start: start @ Some(_),
            } => {
                let stored = Event::Stored {
                    id,
                    bytes,
                    took,
                    start,
                };
                self.arrivals.push((now, stored));
            }
            _ => (),
        }
        if let Some((twin, commands)) = &mut self.twin {
            twin.handle(event.clone(), now);
            commands.extend(std::iter::from_fn(|| twin.poll()));
        }
        self.engine.handle(event, now);
        while let Some(command) = self.engine.poll() {
            assert_eq!(self.error, None, "nothing follows a failure");
            if self.show {
                println!("{} {:?} {command:?}", self.now, self.position);
            }
            self.commands.push(command.clone());
            self.obey(command);
        }
    }

    fn obey(&mut self, command: Command) {
        self.ahead = None;
        match command {
            Command::Fetch {
                id,
                from,
                purpose,
                patience,
                fresh,
            } => {
                assert!(id.get() > self.last, "a request number was used twice");
                self.last = id.get();
                let address = from.path.strip_prefix("https://");
                let (server, path) = address.unwrap().split_once(ROOT).unwrap();
                self.servers.insert(id, server.to_owned());
                let path = match (&self.disk, from.range) {
                    (Some(disk), _) => disk(&from, &mut self.files),
                    (None, Some((first, _))) => part_of(path.split_once('/').unwrap().0, first),
                    (None, None) => path.to_owned(),
                };
                let segment = matches!(purpose, Purpose::Segment { .. });
                if purpose == Purpose::Preview {
                    self.asides.push(id);
                } else {
                    let setup = matches!(purpose, Purpose::Setup { .. });
                    let source = setup && is_segment(&path);
                    assert!(source || segment == is_segment(&path));
                    assert!(!source || self.heads.is_some());
                    if source {
                        self.sources.push(id);
                    }
                }
                if let Purpose::Setup {
                    lock: Some(lock), ..
                } = purpose
                {
                    assert!(self.kept[&lock.key].1, "the key has yet to arrive");
                }
                if let Purpose::Segment { lock, track, .. } = purpose {
                    let lane = self.engine.lanes.iter().find(|lane| lane.track == track);
                    let (_, number) = path.split_once('/').unwrap();
                    // Another attempt is no new choice.
                    let choice = self.open.entry((track, number.to_owned()));
                    choice.or_insert_with(|| lane.unwrap().chooses_from(wait(self.now)));
                    assert_eq!(lock.is_some(), self.locked);
                    if let Some(Lock { key, iv }) = lock {
                        assert!(self.kept[&key].1, "the key has yet to arrive");
                        // Playlists count from zero.
                        let number: u128 = number.parse().unwrap();
                        assert_eq!(u128::from_be_bytes(iv), number - 1);
                    }
                }
                let missing =
                    segment && self.live.as_ref().is_some_and(|l| !l.has(&path, self.now));
                if fresh {
                    self.fresh.push(path.clone());
                }
                let attempt = self.tries.entry(path.clone()).or_default();
                *attempt += 1;
                let rate = (self.network)(&path, *attempt);
                let trouble = (self.trouble)(server, &path, self.now);
                let rate = trouble.map_or(rate, Err);
                let bandwidth = match path.split('/').next() {
                    Some("v360") => 400,
                    Some("v720") => 1_500,
                    Some("v1080") => 4_000,
                    _ => 128,
                };
                let bits = if !segment {
                    8_000
                } else {
                    // Nothing is there behind the end of a show.
                    bandwidth * self.segment(&path).1.max(0) as u64
                };
                let rate = if missing {
                    self.missed += 1;
                    Err(Failure::Status(404))
                } else {
                    rate
                };
                let held = self.live.as_ref().map_or(0, |l| l.holds(&path, self.now));
                let begins = self.now + held + self.latency;
                let lump = self.lumps && segment && rate.is_ok();
                let gathers = rate.map_or(0, |rate| bits / rate);
                self.transfers.push(Transfer {
                    id,
                    began: self.now,
                    answered: begins + if lump { gathers } else { 0 },
                    // One that is missing has no beginning. Others can break off.
                    starts: (self.early && segment && !missing).then_some(begins),
                    ends: match rate {
                        Ok(rate) => begins + 20 + bits / rate,
                        Err(Failure::Timeout) => {
                            let usual = Duration::from_secs(15);
                            begins + patience.unwrap_or(usual).as_millis() as u64
                        }
                        Err(_) => begins + 20,
                    },
                    result: rate.map(|_| (bits / 8) as u32),
                });
                self.kept.insert(id, (path, false));
            }
            Command::Cancel(id) => {
                assert!(
                    self.kept.remove(&id).is_some(),
                    "there is nothing to cancel"
                );
                self.transfers.retain(|t| t.id != id);
                self.headless.retain(|(waiting, _)| *waiting != id);
                self.arriving.remove(&id);
            }
            Command::Inspect(formats) => {
                self.answers = formats.iter().map(|f| (self.decodes)(f)).collect();
                // Request 0 stands for the answer, which takes a moment.
                self.transfers.push(Transfer {
                    id: RequestId::from_host(0),
                    began: self.now,
                    answered: self.now,
                    starts: None,
                    ends: self.now + 5,
                    result: Ok(0),
                });
            }
            Command::Timeline {
                start,
                end,
                live,
                distance,
            } => {
                assert!(!live || distance > Time::ZERO);
                if self.live.is_none() {
                    let length = length_of(&self.source);
                    let length = ms(length + self.rounds * length / SEGMENT);
                    assert_eq!((start, end, live), (Time::ZERO, length, false));
                }
                self.timeline = (start, end, live);
            }
            Command::Announce { video, audio } => {
                assert!(video.is_sorted_by_key(|q| q.bandwidth));
                for (track, qualities) in [(Track::Video, video), (Track::Audio, audio)] {
                    let plays = |q: &Quality| q.mime.is_empty() || (self.decodes)(&q.mime);
                    assert!(qualities.iter().all(plays));
                    if !qualities.is_empty() {
                        self.output.entry(track).or_default();
                    }
                }
            }
            Command::Append {
                track,
                setup,
                media,
                recording,
                shift,
                from,
                span,
            } => {
                let setup = setup.map(|setup| {
                    let (setup, there) = self.kept[&setup].clone();
                    assert!(there, "the setup has yet to arrive");
                    setup
                });
                let (path, there) = self.kept[&media].clone();
                let begun = |t: &Transfer| t.id == media && self.early && t.starts.is_none();
                let begun = self.transfers.iter().any(begun);
                assert!(there || begun, "the media has yet to arrive");
                let (quality, _) = path.split_once('/').unwrap();
                let expected = format!("{quality}/setup");
                let source = |setup: &String| self.heads.is_some() && setup.starts_with(quality);
                let setup = setup.filter(|setup| !source(setup));
                assert_eq!(setup.unwrap_or(expected.clone()), expected);
                assert!(self.has_headers(&path), "{path} lacks its headers");
                let (start, length) = self.segment(&path);
                let (start, length) = (start + shift, ms(length));
                if let Some(live) = &self.live {
                    live.check(&path, start, &mut self.shown);
                }
                assert!(!self.output[&track].1, "media after the end");
                // The output can have kept more, with holes that nobody can fill.
                let mut edge = self.output[&track].0;
                while let Some(from) = self.later(track, edge).filter(|from| *from < start) {
                    let known = |hole: &&(Track, Time, Time)| {
                        hole.0 == track && hole.1 <= edge + self.short() && hole.2 == from
                    };
                    // Nobody notices a hole that is this short.
                    let known = from <= edge + list::HOLE
                        || self.missing.iter().any(|hole| known(&hole))
                        || self.nobody_has(track, &path, edge, from);
                    assert!(known, "nothing fills {edge:?} to {from:?}");
                    self.holes.push((track, edge, from));
                    edge = self.reach(track, from);
                }
                self.output.get_mut(&track).unwrap().0 = edge;
                // A recording has one clock, and so one shift.
                let known = *self.recordings.entry(recording).or_insert(shift);
                let turned = self.turns.is_some() && (shift - known) == clock::turn();
                let kept = turned || self.timeless || known == shift;
                assert!(kept, "the clock of a recording moved");
                // The sound of a recording can start a moment behind it.
                let lag = if track == Track::Audio { LAG } else { 0 };
                // A list is wrong by this much about the end of one segment.
                let slack = ms(self.rounds + 1);
                // Sound that placed a recording took its own start for the picture's.
                let by_sound = (shift + ms(LAG)).as_seconds();
                let by_sound = (by_sound - by_sound.round()).abs() < 0.001;
                let joint = slack + ms(if by_sound { LAG } else { 0 });
                let exact = span.0.is_near(start, ms(lag + 1));
                assert!(exact, "{path} lies at {start:?}, not {span:?}");
                assert!(span.1 > span.0, "{path} takes no time");
                let first = edge == self.position && start <= edge + self.short() + ms(lag);
                let hole = self.live.is_none() && start > edge + ms(lag + 1);
                // The same segment can come once more at a lower quality.
                let again = self.holes.last() == Some(&(track, edge, start));
                if hole && !again {
                    // Nobody notices a hole that is this short.
                    let short = start <= edge + list::HOLE;
                    let known = short || self.nobody_has(track, &path, edge, start);
                    assert!(known, "another quality fills {edge:?} to {start:?}");
                    self.holes.push((track, edge, start));
                    self.missing.push((track, edge, start));
                }
                // A seek can need just the end of a segment before what is left.
                let fills = from == self.position && start <= from && start + length > from;
                // The parts of a finished segment vanish. All of it comes again.
                let of_track = |p: &&String| p.starts_with('v') == path.starts_with('v');
                let last = self.played.iter().rfind(of_track);
                let name = path.rsplit('/').next().unwrap();
                let whole = last.is_some_and(|p| p.contains(&format!("/{name}.")));
                assert!(
                    (first && from <= edge) || fills || from.is_near(edge, ms(lag) + slack),
                    "the engine counts {from:?}, not {edge:?}"
                );
                assert!(
                    first || hole || fills || start.is_near(edge, joint) || (whole && start < edge),
                    "{path} starts at {start:?}, not {edge:?}"
                );
                // Nobody waits for what comes before the place they went to.
                let useless = first && start + length + self.short() < edge;
                // Captions inside the picture need a run-up.
                let captions = self.source.contains("CLOSED-CAPTIONS");
                let useless = useless && self.live.is_none() && !captions;
                assert!(!useless, "{path} from {start:?} is not needed at {edge:?}");
                // This one can come again if it turns out to be damaged.
                let again = path.split_once('/').unwrap().1.to_owned();
                self.open.retain(|(of, n), _| *of != track || *n == again);
                if there {
                    self.kept.remove(&media);
                    self.played.push(path);
                    self.stock.push((track, start, start + length));
                    let edge = self.reach(track, start + length);
                    self.output.get_mut(&track).unwrap().0 = edge;
                } else {
                    let twice = self.arriving.insert(media, (track, start + length));
                    assert_eq!(twice, None, "the output has this already");
                }
            }
            Command::Flush { to, keep } => {
                assert!(!self.running, "the clock ran during a flush");
                // The lists of a live show can still turn out to lie elsewhere.
                assert!(keep.is_none() || !self.timeline.2, "live media stays");
                if keep.is_none() {
                    self.recordings.clear();
                }
                let left = self.transfers.iter().map(|t| t.id);
                let left = left.filter(|id| !self.asides.contains(id));
                let mut left = left.map(|id| &self.kept[&id].0);
                assert!(
                    keep.is_some() || left.all(|path| !is_segment(path)),
                    "a download outlived its use"
                );
                (self.position, self.came) = (to, to);
                self.frozen = None;
                self.holes.clear();
                // What is on its way can still be of use.
                let coming: Vec<_> = self.transfers.iter().map(|t| t.id).collect();
                let coming: Vec<_> = coming.iter().filter_map(|id| self.kept.get(id)).collect();
                self.open.retain(|(track, number), _| {
                    coming.iter().any(|(path, _)| {
                        let same = path.split_once('/').is_some_and(|(_, n)| n == number);
                        same && path.starts_with('v') == (*track == Track::Video)
                    })
                });
                // What lies across the ends of the stretch goes as well.
                self.stock.retain(|(_, from, until)| {
                    keep.is_some_and(|(start, end)| start <= *from && *until <= end)
                });
                let tracks: Vec<_> = self.output.keys().copied().collect();
                for track in tracks {
                    let edge = self.reach(track, to);
                    self.output.insert(track, (edge, false));
                }
                if self.stock.is_empty() {
                    self.shown.clear();
                }
            }
            Command::Replace { track, from } => {
                assert!(!self.running, "the clock ran without a track");
                assert!(from.is_near(self.position, ms(100)), "that is elsewhere");
                let of_track = |path: &str| (track == Track::Video) == path.starts_with('v');
                let left = self.transfers.iter().map(|t| t.id);
                let left = left.filter(|id| !self.asides.contains(id));
                let mut left = left.filter_map(|id| self.kept.get(&id));
                assert!(
                    left.all(|(path, _)| !is_segment(path) || !of_track(path)),
                    "a download outlived its use"
                );
                self.holes.retain(|(other, ..)| *other != track);
                self.open.retain(|(of, _), _| *of != track);
                self.stock.retain(|(other, ..)| *other != track);
                self.position = from;
                self.output.insert(track, (from, false));
            }
            Command::Date(_)
            | Command::Range { .. }
            | Command::Message(_)
            | Command::SessionData(_)
            | Command::Licence(_) => (),
            Command::Release(until) => {
                let is_scarce = self.engine.preferences.memory.is_some();
                let needed = if is_scarce { ms(3_000) } else { ms(25_000) };
                assert!(until <= self.position - needed, "a seek needs that");
                assert!(self.output.values().any(|(_, ended)| !ended));
                self.stock.retain(|(_, from, to)| {
                    if is_scarce {
                        *to > until
                    } else {
                        *from >= until
                    }
                });
            }
            Command::Preview(picture) => {
                let at = self.pointed.take().expect("nobody asked");
                let picture = picture.map(|Picture { media, view }| {
                    let (path, there) = self.kept[&media].clone();
                    assert!(there, "the picture has yet to arrive");
                    if let View::Frame { setup, .. } = view {
                        assert!(setup.is_none_or(|setup| self.kept[&setup].1));
                    }
                    extras::check(self, &path, view, at);
                    (path, view)
                });
                self.pointers.push(picture);
            }
            Command::Subtitles(list) => self.subtitles = list,
            Command::Cues {
                from, until, cues, ..
            } => self.cues.push((from, until, cues)),
            Command::Skip(to) => {
                let near = |next: Time| to.is_near(next, self.short());
                let next = [self.reserve, list::HOLE].map(|least| self.beyond(least));
                // Or it wakes a picture that stayed behind.
                let wakes = self.drags && to == self.position;
                assert!(
                    wakes || next.into_iter().flatten().any(near),
                    "not {to:?} but {next:?}"
                );
                self.frozen = None;
                self.position = to;
            }
            Command::Run => {
                assert!(!std::mem::replace(&mut self.running, true));
            }
            Command::Hold => {
                assert!(std::mem::replace(&mut self.running, false));
            }
            Command::End(track) => {
                let mut edge = self.output[&track].0;
                while let Some(from) = self.later(track, edge) {
                    edge = self.reach(track, from);
                }
                let quality = [("v360", Track::Video), ("sound", Track::Audio)];
                let quality = quality.iter().find(|(_, of)| *of == track).unwrap().0;
                let length = length_of(&self.source);
                if self.live.is_none() && !(self.lacks)(quality, length / SEGMENT) {
                    assert!(edge.is_near(ms(length), ms(LAG + self.rounds * length / SEGMENT)));
                }
                self.output.insert(track, (edge, true));
                // A browser takes no other length after the end.
                let over = self.output.values().all(|(_, ended)| *ended);
                assert!(!(over && self.timeline.2), "it ends while it is live");
            }
            Command::Status(status) => {
                assert_ne!(self.status.last(), Some(&status));
                self.status.push(status);
            }
            Command::Fail(error) => self.error = Some(error),
        }
    }

    /// Whether nothing between two times could be loaded when the engine decided
    /// to go on with this segment.
    fn nobody_has(&self, track: Track, path: &str, from: Time, to: Time) -> bool {
        let (_, number) = path.split_once('/').unwrap();
        let Some(open) = self.open.get(&(track, number.to_owned())) else {
            return false;
        };
        let (qualities, lag): (&[&str], _) = match track {
            Track::Video => (&["v360", "v720", "v1080"], 0),
            Track::Audio => (&["sound"], LAG),
        };
        let first = (from.as_seconds() / 2.0 + 0.001).floor() as i64 + 1;
        let within = |n: &i64| ms((n - 1) * SEGMENT + lag) < to;
        // After a seek the sound starts with the picture, which can still be on
        // its way.
        let picture = if track == Track::Audio {
            self.picture_starts(from)
        } else {
            None
        };
        (first..).take_while(within).all(|number| {
            let shared = picture.is_some_and(|at| ms(number * SEGMENT) <= at + list::HOLE);
            let lacks = |at: &usize| {
                let quality = qualities[*at];
                (self.gaps)(quality, number) || (self.lacks)(quality, number)
            };
            shared || open.iter().all(lacks)
        })
    }

    /// Where the picture starts, if that is behind the place where the viewer went.
    fn picture_starts(&self, from: Time) -> Option<Time> {
        let mut holes = self.holes.iter();
        let hole = holes.find(|hole| (hole.0, hole.1) == (Track::Video, from));
        let coming = || {
            let started = self.output.get(&Track::Video)?.0 > from;
            let chosen = self.open.keys().filter(|(track, _)| *track == Track::Video);
            let chosen = chosen.filter_map(|(_, number)| {
                let start = ms((number.parse::<i64>().ok()? - 1) * SEGMENT);
                let path = format!("/{number}");
                let skips = self.nobody_has(Track::Video, &path, from, start);
                skips.then_some(start)
            });
            chosen.max().filter(|_| !started)
        };
        hole.map(|hole| hole.2).or_else(coming)
    }

    /// Everything that the output could show again.
    fn held(&self) -> Vec<Held> {
        let held = |&(track, from, until): &(Track, Time, Time)| Held { track, from, until };
        self.stock.iter().map(held).collect()
    }

    /// Up to where the output can play a track without anything new.
    fn reach(&self, track: Track, from: Time) -> Time {
        let mut edge = from;
        while let Some((_, _, until)) = self.stock.iter().find(|(of, start, until)| {
            *of == track && *start <= edge + self.short() && *until > edge
        }) {
            edge = *until;
        }
        edge
    }

    /// No output stops for a hole this short.
    fn short(&self) -> Time {
        // A live service can have dropped what came a moment before, and rounded
        // lengths add up where one recording follows another.
        if self.live.is_some() || self.rounds > 0 {
            list::HOLE
        } else {
            ms(LAG + 1)
        }
    }

    /// Where the output has a track again after a time.
    fn later(&self, track: Track, after: Time) -> Option<Time> {
        let pieces = self.stock.iter().filter(|piece| piece.0 == track);
        let starts = pieces.map(|piece| piece.1);
        starts.filter(|start| *start > after + self.short()).min()
    }

    /// Whether a picture begins on the way to a time, behind a hole. Playback can
    /// start a moment before one.
    fn leaves_hole(&self, to: Time) -> bool {
        let pictures = || self.stock.iter().filter(|piece| piece.0 == Track::Video);
        let begins = pictures().find(|piece| self.position < piece.1 && piece.1 <= to);
        begins.is_some_and(|&(_, start, _)| {
            let hole = start - self.short().max(lane::BLINK);
            self.came < hole && !pictures().any(|piece| piece.1 < start && piece.2 >= hole)
        })
    }

    /// How far the output gets from a time. A track that is over does not hold up
    /// the others.
    fn held_until(&self, from: Time) -> Time {
        let mut last = from;
        let mut least = None;
        for (&track, &(_, ended)) in &self.output {
            let edge = self.reach(track, from);
            last = last.max(edge);
            if !ended || self.later(track, edge).is_some() {
                let drags = self.drags && track == Track::Video;
                if !drags || self.later(track, edge).is_none() {
                    least = Some(least.unwrap_or(edge).min(edge));
                }
            }
        }
        least.unwrap_or(last)
    }

    /// Where the output could go on for a while if it has nothing at its position.
    fn beyond(&self, least: Time) -> Option<Time> {
        let starts = self.stock.iter().map(|piece| piece.1);
        let plays = |at: &Time| {
            self.output.iter().all(|(&track, &(_, ended))| {
                let edge = self.reach(track, *at);
                edge > *at + least || (ended && self.later(track, edge).is_none())
            })
        };
        let after = starts.filter(|start| *start > self.position);
        after.filter(plays).min()
    }

    /// Let ten milliseconds pass.
    fn step(&mut self) {
        self.now += STEP;
        if self.running {
            let held = self.ahead.unwrap_or_else(|| self.held_until(self.position));
            self.ahead = (!self.drags).then_some(held);
            if self.position + self.reserve >= held {
                let next = self.beyond(self.reserve);
                self.send(Event::Position(self.position));
                // Browsers tell both in the same moment.
                if self.running || self.reports > STEP {
                    self.send(Event::Starved { next });
                }
            } else {
                let passed = STEP as f64 / 1000.0 * self.rate;
                let next = (self.position + Time::from_seconds(passed).unwrap()).min(held);
                if self.drags && self.leaves_hole(next) {
                    self.frozen = Some(self.now);
                }
                self.position = next;
                if self.now.is_multiple_of(self.reports) {
                    self.send(Event::Position(self.position));
                }
                let patience = self.reports.max(250);
                let frozen = self.frozen.is_some_and(|since| self.now > since + patience);
                assert!(!frozen, "the picture stays frozen behind a hole");
            }
        }
        let slow = |t: &&Transfer| t.ends > self.now && (self.now - t.began).is_multiple_of(250);
        let slow: Vec<_> = self.transfers.iter().filter(slow).collect();
        let reports: Vec<_> = slow
            .into_iter()
            .filter_map(|t| {
                let total = t.result.ok()?;
                let flows = self.now.saturating_sub(t.answered);
                let bytes = u64::from(total) * flows / (t.ends - t.answered).max(1);
                Some((t.id, bytes as u32, total, t.took(self.now)))
            })
            .filter(|report| self.kept.contains_key(&report.0))
            .collect();
        for (id, bytes, total, took) in reports {
            self.send(Event::Progress {
                id,
                bytes,
                total: (!self.vague).then_some(total),
                took,
            });
        }
        let begins = |t: &mut Transfer| {
            let due = t.starts.take_if(|at| *at <= self.now);
            due.map(|_| t.id)
        };
        let begun: Vec<_> = self.transfers.iter_mut().filter_map(begins).collect();
        for id in begun {
            if let Some((path, _)) = self.kept.get(&id) {
                let start = self.starts(path);
                self.send(Event::Started { id, start });
            }
        }
        while let Some(at) = self.transfers.iter().position(|t| t.ends <= self.now) {
            let transfer = self.transfers.remove(at);
            let took = transfer.took(self.now);
            let Transfer { id, result, .. } = transfer;
            if id.get() == 0 {
                let answers = self.answers.clone();
                self.send(Event::Inspected(&answers));
                continue;
            }
            match result {
                Ok(_) if self.is_text(&id) => {
                    let (path, _) = self.kept.remove(&id).unwrap();
                    let server = self.servers[&id].clone();
                    let stuck = self.stuck.filter(|(name, _)| *name == server);
                    let time = stuck.map_or(self.now, |(_, at)| at.min(self.now));
                    let quality = path.split('/').next().unwrap();
                    let extra = |number| match ((self.gaps)(quality, number), self.locked) {
                        (true, _) => "#EXT-X-GAP\n",
                        (_, true) if number == 1 => "#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n",
                        _ => "",
                    };
                    let body = match &mut self.live {
                        _ if self.files.contains_key(&path) => self.files[&path].clone().into(),
                        _ if server == "steer" => {
                            self.asked.push((self.now, path.clone()));
                            let last = self.steering.len() - 1;
                            self.steering[(self.asked.len() - 1).min(last)].into()
                        }
                        Some(live) => {
                            let text = rounded(&live.text(&path, time), self.rounds);
                            if path == "film" && !self.mirrors.is_empty() {
                                let text = routes::on(&text, self.mirrors);
                                let steers = !self.steering.is_empty();
                                let first = self.mirrors[0];
                                let steered = steers.then(|| routes::steered(&text, first));
                                steered.unwrap_or(text).into_bytes()
                            } else {
                                text.into_bytes()
                            }
                        }
                        None if path == "film" => self.source.as_bytes().to_owned(),
                        None if path.ends_with("index") => index(),
                        None => {
                            let length = if quality == "sound" {
                                self.sound
                            } else {
                                SEGMENT
                            };
                            let text = playlist_with("", true, length, extra);
                            rounded(&text, self.rounds).into_bytes()
                        }
                    };
                    let single = self.live.is_some_and(|live| live.single);
                    let path = if single { "v360/list" } else { path.as_str() };
                    self.send(Event::Body {
                        id,
                        body: &body,
                        address: &format!("https://{server}{ROOT}{path}"),
                    });
                }
                Ok(bytes) => {
                    let (path, there) = self.kept.get_mut(&id).unwrap();
                    *there = true;
                    let path = path.clone();
                    let start = is_segment(&path).then(|| self.starts(&path)).flatten();
                    if is_segment(&path) {
                        self.served.push(format!("{}:{path}", self.servers[&id]));
                    }
                    if let Some((track, edge)) = self.arriving.remove(&id) {
                        let length = ms(self.segment(&path).1);
                        self.stock.push((track, edge - length, edge));
                        self.ahead = None;
                        let edge = self.reach(track, edge);
                        self.output.get_mut(&track).unwrap().0 = edge;
                        self.kept.remove(&id);
                        self.played.push(path.clone());
                    }
                    let stored = Event::Stored {
                        id,
                        bytes,
                        took,
                        start,
                    };
                    self.take(id, &path, stored);
                }
                Err(Failure::Damaged) if self.is_text(&id) => {
                    self.kept.remove(&id);
                    let body = b"<!doctype html><title>Sign in</title>";
                    let address = "https://login.test/";
                    self.send(Event::Body { id, body, address });
                }
                Err(failure) => {
                    self.kept.remove(&id);
                    self.arriving.remove(&id);
                    self.send(Event::Failed { id, failure });
                }
            }
        }
        if self
            .engine
            .deadline()
            .is_some_and(|at| at <= wait(self.now))
        {
            self.send(Event::Tick);
        }
    }

    /// Tell that something is here, or that it needs headers from elsewhere.
    fn take(&mut self, id: RequestId, path: &str, stored: Event<'static>) {
        if self.heads.is_none() || !is_segment(path) || self.asides.contains(&id) {
            return self.send(stored);
        }
        let (quality, number) = segment_of(path);
        if self.heads.is_some_and(|has| has(quality, number)) {
            self.known.insert(path.to_owned());
        }
        if !self.sources.contains(&id) {
            if self.has_headers(path) {
                return self.send(stored);
            }
            self.headless.push((id, stored));
            return self.send(Event::Headless { id });
        }
        self.send(stored);
        for (id, stored) in std::mem::take(&mut self.headless) {
            let path = &self.kept[&id].0;
            if self.has_headers(path) {
                self.send(stored);
                continue;
            }
            // Another track has a source of its own.
            let again = segment_of(path).0 == quality;
            self.headless.push((id, stored));
            if again {
                self.send(Event::Headless { id });
            }
        }
    }

    /// Whether the host had the headers of a segment, in it or before it.
    fn has_headers(&self, path: &str) -> bool {
        if self.heads.is_none() {
            return true;
        }
        let (quality, number) = segment_of(path);
        let mut known = self.known.iter().map(|path| segment_of(path));
        known.any(|(of, at)| of == quality && at <= number)
    }

    /// When a segment starts on its own clock, if it says so.
    fn starts(&self, path: &str) -> Option<Time> {
        (!self.timeless).then(|| self.segment(path).0)
    }

    /// The same, and how many milliseconds it takes.
    fn segment(&self, path: &str) -> (Time, i64) {
        if let Some(live) = &self.live {
            return live.recorded(path);
        }
        let (quality, number) = path.split_once('/').unwrap();
        let number: usize = number.parse().unwrap();
        let (length, lag) = match quality {
            "sound" => (self.sound, LAG),
            _ => (self.length, 0),
        };
        let lag = if self.source.starts_with("#EXTM3U") {
            lag
        } else {
            0
        };
        let piece = pieces(&self.source, length).nth(number - 1).unwrap();
        if self.timeless {
            return (Time::ZERO, piece.length);
        }
        let start = ms(piece.start + lag);
        let turned = self.turns.is_some_and(|at| start >= at);
        let turn = if turned { clock::turn() } else { Time::ZERO };
        (start - turn, piece.length)
    }

    fn is_text(&self, id: &RequestId) -> bool {
        let (path, _) = &self.kept[id];
        !path.ends_with("setup") && !path.ends_with("key") && !is_segment(path)
    }

    fn open(&mut self) {
        self.send(Event::Open {
            address: "https://media.test/film/film",
            date: Timescale::SECONDS.time(self.date),
        });
    }

    /// Watch faster or slower from now on.
    fn watch_at(&mut self, rate: f64) {
        self.rate = rate;
        self.send(Event::Rate(rate));
    }

    /// Point at a moment of the timeline.
    fn point(&mut self, at: Option<Time>) {
        self.pointed = at;
        self.send(Event::Preview(at));
    }

    /// Go somewhere else with what an output that keeps its media still has.
    fn seek(&mut self, to: Time) {
        let held = if self.keeps { self.held() } else { Vec::new() };
        self.send(Event::Seek { to, held: &held });
    }

    fn over(&self) -> bool {
        self.error.is_some() || self.status.last() == Some(&Status::Ended)
    }

    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        while !done(self) {
            self.step();
            assert!(self.now < 300_000, "stuck in {:?}", self.status);
        }
    }

    /// Open the source, play it and wait for the end.
    fn play(&mut self) {
        self.open();
        self.send(Event::Play);
        self.until(Self::over);
    }

    fn pictures(&self) -> Vec<&str> {
        let all = self.played.iter().map(String::as_str);
        all.filter(|path| path.starts_with('v')).collect()
    }
}

#[test]
fn a_film_plays_to_its_end_at_the_best_quality_that_the_device_decodes() {
    let mut host = Host::new(|_, _| Ok(20_000));
    host.play();
    assert_eq!(host.error, None);
    let expected = [
        Status::Loading,
        Status::Buffering,
        Status::Playing,
        Status::Ended,
    ];
    assert_eq!(host.status, expected);
    let pictures = host.pictures();
    assert_eq!(pictures.len(), 10);
    assert_eq!(pictures[0], "v360/1");
    assert_eq!(pictures[9], "v1080/10");
}

#[test]
fn a_stream_loads_no_further_ahead_than_there_is_memory_for() {
    // The best quality costs this much for each second.
    const SECOND: u64 = (4_000_000 + 128_000) / 8;
    let furthest = |memory: Option<u64>, rate: f64| {
        let mut host = Host::new(|_, _| Ok(20_000));
        host.send(Event::Prefer(Preferences {
            memory: memory.map(Memory::new),
            ..Preferences::default()
        }));
        host.open();
        host.watch_at(rate);
        host.send(Event::Play);
        let mut most = Time::ZERO;
        while !host.over() {
            host.step();
            most = most.max(host.reach(Track::Video, host.position) - host.position);
        }
        assert_eq!(host.error, None);
        let waits = host.status.iter().filter(|s| **s == Status::Buffering);
        assert_eq!(waits.count(), 1, "{memory:?} {rate}");
        most
    };
    let usual = furthest(None, 1.);
    assert!(usual >= ms(15_000), "{usual:?}");
    assert_eq!(furthest(Some(100 * SECOND), 1.), usual);
    // A quarter is for what was seen. The last segment can reach a little further.
    let less = furthest(Some(12 * SECOND), 1.);
    assert!(less >= ms(8_900) && less <= ms(11_000), "{less:?}");
    // Playback needs some seconds in any case, and more of them for who watches faster.
    let least = furthest(Some(0), 1.);
    assert!(least >= ms(4_900) && least <= ms(7_000), "{least:?}");
    let fast = furthest(Some(0), 2.);
    assert!(fast >= ms(9_900) && fast <= ms(12_000), "{fast:?}");
}

#[test]
fn quality_follows_the_connection_without_a_gap() {
    let mut host = Host::new(|path, _| {
        let slow = ["/5", "/6", "/7"].iter().any(|n| path.ends_with(n));
        Ok(if slow { 900 } else { 8_000 })
    });
    host.play();
    let pictures = host.pictures();
    let heights = pictures
        .iter()
        .map(|p| p.split_once('/').unwrap().0[1..].parse());
    let heights: Vec<u32> = heights.map(Result::unwrap).collect();
    assert!(heights[..5].contains(&1080), "{heights:?}");
    assert!(heights[6..9].iter().any(|&h| h < 1080), "{heights:?}");
}

#[test]
fn the_same_events_always_give_the_same_commands() {
    let mut host = Host::new(|path, attempt| match (path, attempt) {
        ("v360/2" | "sound/4", 1) => Err(Failure::Lost),
        _ => Ok(3_000),
    });
    host.twin = Some((Engine::default(), Vec::new()));
    host.open();
    host.send(Event::Play);
    host.until(|h| h.position >= ms(5_000));
    host.seek(ms(13_300));
    host.until(Host::over);

    let (_, commands) = host.twin.unwrap();
    assert!(commands.len() > 30);
    assert_eq!(commands, host.commands);
}

#[test]
fn an_engine_can_move_between_the_threads_of_a_host() {
    fn movable<T: Send>() {}
    movable::<Engine>();
    movable::<Command>();
}

#[test]
fn a_seek_drops_what_is_on_its_way_and_starts_where_the_viewer_wants() {
    let mut host = Host::new(|_, _| Ok(3_000));
    host.open();
    host.send(Event::Play);
    host.until(|h| h.position >= ms(3_000));
    let before = host.played.len();
    host.seek(ms(13_300));
    assert_eq!((host.position, host.running), (ms(13_300), false));
    host.until(Host::over);
    assert!(
        host.played[before..]
            .iter()
            .all(|path| { path.split_once('/').unwrap().1.parse::<u32>().unwrap() >= 7 })
    );
    assert_eq!(host.error, None);

    // A position chosen before anything is known is where playback starts.
    let mut host = Host::new(|_, _| Ok(20_000));
    host.seek(ms(9_000));
    host.play();
    assert_eq!(host.pictures()[0], "v360/5");
}

#[test]
fn an_output_can_take_a_segment_before_all_of_it_is_here() {
    for source in [manifest(), master()] {
        let mut host = Host::new(|path, attempt| match (path, attempt) {
            // It breaks off after its first bytes.
            ("sound/3" | "sound/6", 1) => Err(Failure::Lost),
            _ => Ok(3_000),
        });
        (host.source, host.early) = (source.into(), true);
        host.play();
        assert_eq!(host.error, None);
        assert_eq!(host.pictures().len(), 10);
        let append = |c: &&Command| matches!(c, Command::Append { .. });
        let appends = host.commands.iter().filter(append).count();
        assert_eq!(appends, 20 + 2, "each of the two is given once more");
        // The picture is under way long before its download ends.
        let began = |(_, event): &&(Duration, Event)| matches!(event, Event::Started { .. });
        let stored = |(_, event): &&(Duration, Event)| matches!(event, Event::Stored { .. });
        let first = |of: fn(&&(Duration, Event)) -> bool| host.arrivals.iter().find(of).unwrap().0;
        assert!(first(began) < first(stored));
    }
}

#[test]
fn a_paused_viewer_gets_a_picture_but_no_clock() {
    let mut host = Host::new(|_, _| Ok(20_000));
    host.open();
    host.until(|h| h.status.last() == Some(&Status::Paused));
    for _ in 0..500 {
        host.step();
    }
    assert_eq!((host.position, host.running), (Time::ZERO, false));
    assert_eq!(host.engine.deadline(), None, "nothing is left to wait for");
    host.send(Event::Play);
    assert!(host.running);
    host.send(Event::Pause);
    assert_eq!(host.status.last(), Some(&Status::Paused));
    host.seek(ms(7_000));
    assert_eq!(host.status.last(), Some(&Status::Loading));
    host.until(|h| h.status.last() == Some(&Status::Paused));
    host.seek(ms(LENGTH * 9));
    assert_eq!(host.position, ms(LENGTH));
}

#[test]
fn a_brief_failure_is_tried_again_and_a_lasting_one_is_named() {
    let mut host = Host::new(|path, attempt| match (path, attempt) {
        ("film", 1) => Err(Failure::Timeout),
        ("v360/setup" | "sound/3", 1..=3) => Err(Failure::Status(503)),
        _ => Ok(8_000),
    });
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.pictures().len(), 10);

    for (failure, tries, error, code) in [
        (Failure::Lost, 6, Error::Network, "network"),
        (Failure::Timeout, 6, Error::Timeout, "timeout"),
        (Failure::Status(500), 6, Error::Http(500), "http"),
        (Failure::Status(404), 1, Error::Http(404), "http"),
        (Failure::Damaged, 3, Failure::Damaged.into(), "media"),
    ] {
        for broken in ["film", "sound/setup", "v360/1"] {
            let elsewhere = failure.is_missing() || failure == Failure::Damaged;
            if elsewhere && broken == "v360/1" {
                continue; // Another quality has it.
            }
            let mut host = Host::new(move |path, _| {
                if path == broken {
                    Err(failure)
                } else {
                    Ok(8_000)
                }
            });
            host.play();
            if failure == Failure::Damaged && broken == "film" {
                // The reader knows better what is wrong with it.
                assert!(matches!(host.error, Some(Error::Media(_))));
            } else {
                assert_eq!(host.error, Some(error.clone()), "{broken}");
            }
            assert_eq!(host.tries[broken], tries);
            assert_eq!(host.status.last(), Some(&Status::Failed));
            assert_eq!(error.code(), code);
        }
    }
}

/// A film on a server that is down between two moments. The connection is slow, so
/// that a part of the film is not loaded by then.
fn down(failure: Failure, from: u64, until: u64) -> Host {
    let mut host = Host::new(|_, _| Ok(1_200));
    let away = move |now| (from..until).contains(&now);
    host.trouble = Box::new(move |_, _, now| away(now).then_some(failure));
    host
}

#[test]
fn what_is_loaded_plays_to_its_end_while_the_server_is_down() {
    for failure in [Failure::Lost, Failure::Status(503)] {
        // Longer than all the planned attempts take.
        let mut host = down(failure, 6_000, 14_000);
        host.play();
        assert_eq!((host.error.clone(), host.pictures().len()), (None, 10));
        assert!(!host.status[2..].contains(&Status::Buffering));
    }
    let left = |host: &Host| host.held_until(host.position) - host.position;
    for failure in [Failure::Lost, Failure::Timeout, Failure::Status(503)] {
        let mut host = down(failure, 6_000, u64::MAX);
        host.play();
        assert_eq!(host.error, Some(failure.into()));
        assert!(left(&host) < ms(100), "{failure:?} {:?}", left(&host));
        // Nobody asks without a pause.
        assert!(host.tries.values().all(|tries| *tries < 15));
    }
    // Who denies access means it.
    let mut host = down(Failure::Status(403), 6_000, u64::MAX);
    host.play();
    assert_eq!(host.error, Some(Error::Http(403)));
    assert!(left(&host) > ms(2_000));
}

#[test]
fn a_server_that_comes_back_slowly_in_the_last_moment_is_waited_for() {
    let mut host = down(Failure::Lost, 6_000, 16_500);
    host.network = Box::new(|_, attempt| Ok(if attempt > 1 { 300 } else { 1_200 }));
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.pictures().len(), 10);
    assert!(host.status[3..].contains(&Status::Buffering));
}

#[test]
fn the_clock_stops_as_early_as_the_output_needs() {
    let left = |host: &Host| host.held_until(host.position) - host.position;
    for (reserve, stays) in [(None, 50), (Some(400), 400)] {
        let mut host = Host::new(|path, _| Ok(if path.ends_with("/5") { 100 } else { 8_000 }));
        if let Some(reserve) = reserve {
            host.engine.set_reserve(ms(reserve));
        }
        host.open();
        host.send(Event::Play);
        host.until(|host| host.running);
        host.until(|host| !host.running);
        assert!(left(&host).is_near(ms(stays), ms(20)), "{:?}", left(&host));
        // And it is worth it to begin again.
        host.until(|host| host.running);
        assert!(left(&host) >= ms(2_000));
    }
}

#[test]
fn who_waits_hears_that_the_server_is_down() {
    // The clock stops with something left, because the output needs it.
    let mut host = down(Failure::Lost, 6_000, u64::MAX);
    host.engine.set_reserve(ms(400));
    host.play();
    assert_eq!(host.error, Some(Error::Network));
    let left = host.held_until(host.position) - host.position;
    assert!(left.is_near(ms(400), ms(20)), "{left:?}");
    assert!(host.tries.values().all(|tries| *tries < 15));
    // The server is back for a moment, but what it gives is not enough to go on.
    let mut host = down(Failure::Lost, 6_000, u64::MAX);
    host.trouble = Box::new(|path, _, now| {
        let is_back = (16_000..17_000).contains(&now) && path.ends_with("/6");
        (now >= 6_000 && !is_back).then_some(Failure::Lost)
    });
    host.network = Box::new(|_, attempt| Ok(if attempt > 1 { 300 } else { 1_200 }));
    host.play();
    assert_eq!(host.error, Some(Error::Network));
    let tries: Vec<_> = host.tries.values().collect();
    assert!(tries.iter().all(|tries| **tries < 20), "{:?}", host.tries);
}

#[test]
fn a_viewer_who_pauses_keeps_what_is_loaded_from_a_server_that_is_down() {
    let mut host = down(Failure::Lost, 6_000, 200_000);
    host.open();
    host.send(Event::Play);
    host.until(|host| host.now > 5_000);
    host.send(Event::Pause);
    host.until(|host| host.now > 30_000);
    let count = |host: &Host| host.tries.values().sum::<u32>();
    let tries = count(&host);
    host.until(|host| host.now > 190_000);
    assert_eq!((host.error.clone(), count(&host)), (None, tries));
    assert_eq!(host.engine.deadline(), None, "nothing is left to wait for");
    // The next play goes on at once, and so do the downloads.
    host.send(Event::Play);
    assert!(host.running && count(&host) > tries);
    host.until(Host::over);
    assert_eq!(host.error, None);
    assert_eq!(host.pictures().len(), 10);
}

#[test]
fn nobody_asks_for_ever_while_a_viewer_with_little_media_pauses() {
    let mut host = down(Failure::Lost, 6_000, u64::MAX);
    host.open();
    host.send(Event::Play);
    let left = |host: &Host| host.held_until(host.position) - host.position;
    host.until(|host| host.now > 6_000 && left(host) < ms(1_500));
    host.send(Event::Pause);
    host.until(|host| host.error.is_some() || host.now > 120_000);
    assert_eq!(host.error, Some(Error::Network));
    assert!(host.now < 60_000);
}

#[test]
fn a_paused_viewer_who_goes_on_asks_a_server_that_was_down_again() {
    for source in [manifest(), master()] {
        let mut host = down(Failure::Lost, 6_000, 40_000);
        host.source = source.into();
        host.keeps = true;
        host.open();
        host.send(Event::Play);
        host.until(|host| host.now > 5_000);
        host.send(Event::Pause);
        host.until(|host| host.now > 45_000);
        // Right behind what is loaded.
        let to = host.held_until(host.position) + ms(500);
        host.seek(to);
        host.until(|host| host.now > 60_000);
        assert_eq!(host.error, None);
        assert!(host.held_until(to) > to, "there is a picture to show");
    }
}

#[test]
fn a_page_that_is_not_the_media_is_asked_for_again_without_a_cache() {
    for source in [manifest(), master(), files()] {
        let broken: &[&str] = match source {
            _ if source == files() => &["film", "v360/index", "sound/index", "v360/1"],
            _ if source == master() => &["film", "v360/list", "sound/list", "v360/1", "sound/1"],
            _ => &["film", "v360/setup", "sound/setup", "v360/1", "sound/1"],
        };
        for name in broken.iter().copied() {
            let mut host = Host::new(move |path, attempt| {
                let page = path == name && attempt < 3;
                if page {
                    Err(Failure::Damaged)
                } else {
                    Ok(8_000)
                }
            });
            host.source = source.into();
            host.play();
            assert_eq!(host.error, None, "{name}");
            assert_eq!(host.pictures().len(), 10, "{name}");
            assert_eq!(host.fresh, [name; 2]);
        }
    }
}

#[test]
fn a_device_without_a_decoder_says_which_one_is_missing() {
    let mut host = Host::new(|_, _| Ok(8_000));
    host.decodes = |mime| !mime.contains("mp4a");
    host.play();
    let format = r#"audio/mp4; codecs="mp4a.40.2""#.to_owned();
    let error = Error::Unsupported(Missing::Decoder(vec![format.clone()]));
    assert_eq!(host.error, Some(error.clone()));
    assert_eq!(
        error.to_string(),
        format!("This device cannot decode {format}.")
    );
    assert!(host.played.is_empty());
}

#[test]
fn smooth_streaming_media_still_says_how_to_read_it() {
    let text = r#"<SmoothStreamingMedia MajorVersion="2" Duration="40000000">
        <StreamIndex Type="video" Url="QualityLevels({bitrate})/Fragments(video={start time})">
        <QualityLevel Bitrate="900000" FourCC="H264" MaxWidth="1280" MaxHeight="720"
        CodecPrivateData="000000016764001FACD940500000000168EBE3CB22C0"/>
        <c t="0" d="20000000" r="2"/></StreamIndex></SmoothStreamingMedia>"#;
    let text = crate::adaptive::smooth::manifest(text.as_bytes().to_vec()).unwrap();
    let mut engine = Engine::default();
    let (address, date) = ("https://a.test/film.ism/Manifest", Time::ZERO);
    let id = RequestId::from_host(1);
    engine.handle(Event::Open { address, date }, Duration::ZERO);
    let body = text.as_bytes();
    engine.handle(Event::Body { id, body, address }, Duration::ZERO);
    engine.handle(Event::Inspected(&[true]), Duration::ZERO);
    let media = std::iter::from_fn(|| engine.poll()).filter_map(|command| match command {
        Command::Fetch {
            from,
            purpose: Purpose::Setup { .. } | Purpose::Segment { .. },
            ..
        } => Some(from.path),
        _ => None,
    });
    let media: Vec<_> = media.collect();
    assert!(media[0].starts_with("data:video/mp4;base64,"));
    let first = "https://a.test/film.ism/QualityLevels(900000)/Fragments(video=0)#smooth=0";
    assert_eq!(media[1..], [first]);
}

#[test]
fn a_page_instead_of_a_manifest_is_refused() {
    let page = "The address leads to a web page.";
    let other = "The address does not lead to a stream.";
    for (source, reason) in [
        ("<html>Sign in</html>", page),
        ("\u{feff}\n<!DOCTYPE HTML><title>Sign in<br>", page),
        ("<?xml version=\"1.0\"?>\n<!DOCTYPE html><html/>", page),
        ("{\"error\":\"Not in your country\"}", other),
        ("", other),
        ("<html", page),
        ("<html\nlang=\"en\">Sign in</html>", page),
        ("<MPD><Period></MPD>", "Malformed DASH XML."),
        // A manifest can name its namespace like a page.
        (
            "<html:MPD xmlns:html=\"a\"><html:Period></html:MPD>",
            "Malformed DASH XML.",
        ),
    ] {
        let mut host = Host::new(|_, _| Ok(8_000));
        host.source = source.into();
        host.play();
        assert_eq!(host.error, Some(Error::Media(reason)), "{source}");
    }
    // Nor may a stream reach for files of the device.
    let mut host = Host::new(|_, _| Ok(8_000));
    host.source = "#EXTM3U\n#EXTINF:2,\nfile:///etc/passwd\n#EXT-X-ENDLIST".into();
    host.play();
    assert_eq!(host.error, Some(Error::Media("Invalid media address.")));
}

#[test]
fn an_output_that_stops_early_still_reaches_the_end_and_can_play_again() {
    let mut host = Host::new(|_, _| Ok(20_000));
    host.reserve = ms(30);
    host.play();
    assert_eq!(host.status.last(), Some(&Status::Ended));
    host.send(Event::Play);
    assert_eq!(host.position, Time::ZERO);
    host.until(Host::over);
    assert_eq!(host.pictures().len(), 20);
}

#[test]
fn answers_that_nobody_waits_for_change_nothing() {
    let mut host = Host::new(|_, _| Ok(8_000));
    host.open();
    host.until(|h| h.status.last() == Some(&Status::Paused) && h.transfers.is_empty());
    let before = host.commands.len();
    for id in [0, 1, 2, u32::MAX].map(RequestId::from_host) {
        host.send(Event::Stored {
            id,
            bytes: 1,
            took: Took {
                all: wait(1),
                wait: wait(0),
            },
            start: None,
        });
        host.send(Event::Failed {
            id,
            failure: Failure::Status(404),
        });
        let (body, address) = ("".as_bytes(), "");
        host.send(Event::Body { id, body, address });
        host.send(Event::Inspected(&[]));
        host.open();
    }
    assert_eq!(host.commands.len(), before);
}

/// Simulate random sessions. Ask for more than usual in `XVP_SESSIONS`, or for one
/// of them and everything it does in `XVP_SHOW`.
fn simulate(usual: u64, session: fn(u64) -> Host) {
    const THREADS: u64 = 4;
    let number = |name| std::env::var(name).ok()?.parse::<u64>().ok();
    if let Some(seed) = number("XVP_SHOW") {
        session(seed);
        return;
    }
    let last = number("XVP_SESSIONS").unwrap_or(usual);
    let fails = |seed: &u64| std::panic::catch_unwind(|| session(*seed)).is_err();
    let failed: Vec<_> = std::thread::scope(|scope| {
        let some = |first| (first..=last).step_by(THREADS as usize);
        let run = |first| scope.spawn(move || some(first).filter(fails).take(3).collect());
        let threads: Vec<_> = (1..=THREADS).map(run).collect();
        let found = threads.into_iter().map(|thread| thread.join().unwrap());
        found.flat_map(|seeds: Vec<u64>| seeds).collect()
    });
    assert!(failed.is_empty(), "these sessions failed: {failed:?}");
}

/// Whether to print what one random session does.
fn shows(seed: u64) -> bool {
    std::env::var("XVP_SHOW").is_ok_and(|text| text == seed.to_string())
}

/// Numbers below a limit that look random and are the same in every run.
fn random(seed: u64) -> impl FnMut(u64) -> u64 + Clone {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    move |below| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % below
    }
}

/// A viewer who seeks and pauses at random on a connection that fails at random.
fn session(seed: u64) -> Host {
    let mut random = random(seed);
    let mut luck = random.clone();
    let source = [manifest(), halves(), master(), files(), master()][seed as usize % 5];
    let subtitled = source == master() && seed.is_multiple_of(3);
    let lacks = |quality: &str, number: i64| match number {
        2 => quality == "v1080",
        4 | 10 => quality != "sound",
        6 => quality == "v360" || quality == "v720",
        7 => quality == "sound",
        _ => false,
    };
    let lacking = seed % 5 > 2 && (seed / 5).is_multiple_of(2);
    let lost = [Failure::Status(404), Failure::Damaged][seed as usize / 10 % 2];
    let mut host = Host::new(move |path, attempt| {
        let known = numbered(path).filter(|_| lacking);
        match luck(8) {
            _ if known.is_some_and(|(quality, number)| lacks(quality, number)) => Err(lost),
            0 if attempt % 4 != 0 => Err(Failure::Lost),
            1 if attempt % 4 == 1 => Err(Failure::Damaged),
            _ => Ok(300 + luck(12_000)),
        }
    });
    host.source = source.into();
    host.drags = seed.is_multiple_of(3);
    host.reports = if seed.is_multiple_of(2) { 250 } else { STEP };
    if seed % 5 < 3 {
        host.sound = [SEGMENT, 1_200, 3_000][seed as usize / 5 % 3];
        host.source = uneven(source, host.sound).into();
    }
    if subtitled {
        text::subtitle(&mut host);
    }
    host.reserve = ms(random(60) as i64);
    host.early = seed % 4 < 2;
    host.keeps = seed % 7 < 4;
    host.show = shows(seed);
    if lacking {
        host.lacks = lacks;
    } else if seed % 5 == 4 {
        host.gaps = |quality, number| match number {
            3 | 6 => true,
            8 => quality == "sound",
            9 => quality != "v720" && quality != "sound",
            _ => false,
        };
        host.locked = seed.is_multiple_of(2);
    }
    if source == master() && seed.is_multiple_of(4) {
        host.heads = Some(
            [
                |quality: &str, number: i64| quality == "sound" || matches!(number, 1 | 5 | 7),
                |quality: &str, number: i64| quality == "v360" || number % 3 == 1,
                |_: &str, number: i64| number == 1,
            ][seed as usize / 4 % 3],
        );
        // Nobody knows from its beginning that it lacks them.
        host.early = false;
    }
    host.open();
    for round in 0..12 {
        for _ in 0..random(300) {
            host.step();
        }
        if seed % 8 == 3 && round % 4 == 1 {
            host.watch_at([2.0, 0.5, 4.0][round / 4]);
        }
        match random(6) {
            0 => host.send(Event::Pause),
            1 | 2 => host.seek(ms(random(LENGTH as u64 + 1_000) as i64)),
            3 => {
                let at = ms(random(LENGTH as u64) as i64);
                host.point((random(5) > 0).then_some(at));
            }
            _ => host.send(Event::Play),
        }
        if random(4) == 0 {
            let track = [Track::Video, Track::Audio][random(2) as usize];
            let quality = (random(3) > 0).then(|| random(3) as usize);
            // A host tells the position before a choice.
            host.send(Event::Position(host.position));
            host.send(Event::Select { track, quality });
        }
        if subtitled && random(3) == 0 {
            host.send(Event::Subtitle {
                track: (random(4) > 0).then_some(0),
                delay: ms(random(6_000) as i64 - 3_000),
            });
        }
    }
    host.seek(ms(random(LENGTH as u64) as i64));
    host.send(Event::Play);
    host.until(Host::over);
    assert_eq!(host.error, None, "seed {seed}");
    if subtitled {
        text::check(&host);
    }
    host
}

/// A number that sums up everything the engine asked for in one of all the random
/// sessions. The same session gives the same number on every platform.
#[cfg(feature = "lab")]
pub fn decisions(number: u64) -> u64 {
    let seed = number / 3 + 1;
    let host = match number % 3 {
        0 => session(seed),
        1 => live::session(seed),
        _ => routes::session(seed),
    };
    let mut sum = 0xcbf2_9ce4_8422_2325_u64;
    for command in &host.commands {
        for byte in format!("{command:?}").bytes() {
            sum = (sum ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    sum
}

#[test]
fn random_sessions_keep_every_rule_and_finish() {
    simulate(300, session);
}

#[test]
fn a_segment_that_would_arrive_too_late_is_given_up_before_playback_stops() {
    let mut host = Host::new(|path, _| {
        let slow = ["/5", "/6", "/7"].iter().any(|n| path.ends_with(n));
        Ok(if slow { 900 } else { 8_000 })
    });
    host.play();
    let expected = [
        Status::Loading,
        Status::Buffering,
        Status::Playing,
        Status::Ended,
    ];
    assert_eq!(host.status, expected, "playback never stops");
    let given_up = |c: &Command| matches!(c, Command::Cancel(_));
    assert!(host.commands.iter().any(given_up));
    assert_eq!(host.pictures().len(), 10);
}

#[test]
fn sound_in_segments_of_another_length_stays_with_the_picture() {
    for source in [manifest(), halves(), master()] {
        for sound in [1_200, 3_000, 7_000] {
            let mut host = Host::new(|_, _| Ok(6_000));
            host.source = uneven(source, sound).into();
            host.sound = sound;
            host.open();
            host.send(Event::Play);
            for to in [15_000, 7_900, 11_999, 100] {
                host.until(|h| h.running);
                host.seek(ms(to));
            }
            host.until(Host::over);
            assert_eq!(host.error, None, "{sound}");
        }
    }
}

/// The same film in two halves. Each starts its clock and its numbers again.
fn halves() -> &'static str {
    static TEXT: LazyLock<String> = LazyLock::new(|| {
        let (head, rest) = manifest().split_once("<Period>").unwrap();
        let (period, _) = rest.split_once("</Period>").unwrap();
        let first = format!(r#"<Period duration="PT10S">{period}</Period>"#);
        format!("{head}{first}<Period>{period}</Period></MPD>")
    });
    &TEXT
}

#[test]
fn a_film_in_several_periods_plays_across_the_joins() {
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = halves().into();
    host.play();
    assert_eq!(host.error, None);
    let pictures = host.pictures();
    let numbers = pictures.iter().map(|p| p.split_once('/').unwrap().1);
    let expected = ["1", "2", "3", "4", "5"];
    assert!(numbers.eq(expected.iter().chain(&expected).copied()));

    let mut host = Host::new(|_, _| Ok(3_000));
    host.source = halves().into();
    host.open();
    host.send(Event::Play);
    for to in [12_500, 9_999, 10_000, 1_000] {
        host.until(|h| h.running);
        host.seek(ms(to));
    }
    host.until(Host::over);
    assert_eq!(host.error, None);
}

#[test]
fn a_period_without_the_sound_is_refused_by_name() {
    let (head, tail) = halves()
        .rsplit_once(r#"<AdaptationSet mimeType="audio/mp4">"#)
        .unwrap();
    let tail = tail.split_once("</AdaptationSet>").unwrap().1;
    let mut host = Host::new(|_, _| Ok(8_000));
    host.source = format!("{head}{tail}").into();
    host.play();
    let expected = missing("DASH whose tracks change on the way");
    assert_eq!(host.error, Some(expected));
}

#[test]
fn an_ad_follows_the_film_although_the_lists_round_their_times() {
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = master().into();
    host.rounds = 3;
    host.open();
    host.send(Event::Play);
    // Here the list says where the ad lies, and later the film before it does.
    for to in [9_000, 5_000] {
        host.seek(ms(to));
        host.until(|h| h.running);
    }
    host.until(Host::over);
    assert_eq!(host.error, None);
}

#[test]
fn an_hls_film_with_an_ad_plays_as_one_timeline() {
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = master().into();
    host.play();
    assert_eq!(host.error, None);
    let pictures = host.pictures();
    let numbers = pictures.iter().map(|p| p.split_once('/').unwrap().1);
    assert!(numbers.eq((1..=10).map(|n| n.to_string())));
    assert_eq!((pictures[0], pictures[9]), ("v360/1", "v1080/10"));
    assert_eq!(host.tries.get("v2160/list"), None, "nothing plays that");
    assert_eq!(host.tries["v1080/list"], 1, "a playlist is read once");

    for slow in ["sound", "v360"] {
        let mut host = Host::new(move |path, _| {
            let slow = path.starts_with(slow);
            Ok(if slow { 300 } else { 6_000 })
        });
        host.source = master().into();
        host.open();
        host.send(Event::Play);
        for to in [9_000, 11_999, 12_000, 3_000, 8_000, 7_999] {
            host.until(|h| h.running);
            host.seek(ms(to));
        }
        host.until(Host::over);
        assert_eq!(host.error, None);
    }
}

#[test]
fn a_transport_stream_plays_from_its_playlist_alone() {
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = playlist("v360/", false).into();
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.pictures().len(), 10);
}

#[test]
fn a_segment_without_its_headers_gets_them_from_the_first_one() {
    let first: fn(&str, i64) -> bool = |quality, number| quality == "sound" || number == 1;
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = playlist("v360/", false).into();
    host.heads = Some(first);
    host.locked = true;
    host.source = host.source.replacen("#EXTINF", KEYED, 1).into();
    host.seek(ms(13_300));
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.pictures()[0], "v360/7");
    assert_eq!((host.tries["v360/1"], host.tries["v360/7"]), (1, 1));
    // From now on the host knows them.
    host.seek(ms(4_500));
    host.until(Host::over);
    assert_eq!(host.error, None);
    assert_eq!(host.tries["v360/1"], 1);

    // Every quality has headers of its own, and a connection can break.
    let mut host = Host::new(|path, attempt| match (path, attempt) {
        ("v360/1" | "v1080/1", 1) => Err(Failure::Lost),
        _ => Ok(20_000),
    });
    host.source = master().into();
    host.heads = Some(first);
    host.seek(ms(6_500));
    host.play();
    assert_eq!(host.error, None);
    let pictures = host.pictures();
    assert_eq!(pictures.len(), 7, "{pictures:?}");
    assert!(pictures.contains(&"v1080/10"), "{pictures:?}");
    let sources = ["v360/1", "v1080/1"].map(|path| host.tries[path]);
    assert_eq!(sources, [2, 2]);
    // Another recording has its own, and only this one has none.
    let source = host.commands.iter().find_map(|command| match command {
        Command::Fetch {
            from,
            purpose: Purpose::Setup { quality: 2, .. },
            ..
        } if !from.path.ends_with("setup") => Some(&from.path[..]),
        _ => None,
    });
    assert_eq!(source, Some("https://media.test/film/v1080/7"));
}

#[test]
fn a_segment_near_by_can_have_the_headers_if_the_first_one_is_refused() {
    // Some servers say this about a file that is gone.
    for failure in [Failure::Status(403), Failure::Refused] {
        let mut host = Host::new(move |path, _| match path {
            "v360/1" => Err(failure),
            _ => Ok(20_000),
        });
        host.source = playlist("v360/", false).into();
        host.heads = Some(|_, number| matches!(number, 1 | 5));
        host.seek(ms(13_300));
        host.play();
        assert_eq!(host.error, None);
        assert_eq!(host.pictures(), ["v360/7", "v360/8", "v360/9", "v360/10"]);
        assert_eq!((host.tries["v360/1"], host.tries["v360/6"]), (1, 1));
    }
}

/// The first segment and all behind it are encrypted.
const KEYED: &str = "#EXT-X-KEY:METHOD=AES-128,URI=\"v360/key\"\n#EXTINF";

#[test]
fn a_segment_whose_headers_nobody_has_is_left_out() {
    // They come again in the middle.
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = playlist("v360/", false).into();
    host.heads = Some(|_, number| number == 6);
    host.lacks = |_, number| number < 6;
    host.seek(ms(6_500));
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.pictures()[0], "v360/6");
    assert_eq!(host.tries["v360/1"], 1, "one look is enough");

    // One that is not there is as good as none, and nobody has any.
    for answer in [Ok(20_000), Err(Failure::Status(404)), Err(Failure::Damaged)] {
        let source = move |path: &str, _| {
            if path.ends_with("/1") {
                answer
            } else {
                Ok(20_000)
            }
        };
        let mut host = Host::new(source);
        host.source = playlist("v360/", false).into();
        host.heads = Some(|_, _| false);
        host.lacks = |_, _| true;
        host.seek(ms(6_500));
        host.play();
        assert!(host.error.is_some(), "{answer:?}");
        assert!(host.pictures().is_empty());
        // One look at each segment is enough.
        let most = if answer == Err(Failure::Damaged) {
            3
        } else {
            1
        };
        assert!(
            host.tries.values().all(|tries| *tries <= most),
            "{:?}",
            host.tries
        );
    }
}

#[test]
fn the_clock_of_a_transport_stream_can_start_over() {
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = playlist("v360/", false).into();
    host.turns = Some(ms(1_005_000));
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.pictures().len(), 10);
    // Back to before that, and behind it again.
    host.seek(ms(1_000));
    host.until(|h| h.position > ms(8_000));
    host.seek(ms(17_000));
    host.until(Host::over);
    assert_eq!(host.error, None);
}

#[test]
fn media_without_a_time_lies_where_the_list_says() {
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = playlist("v360/", false).into();
    (host.timeless, host.early) = (true, true);
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.pictures().len(), 10);
    host.seek(ms(9_000));
    host.until(Host::over);
    assert_eq!((host.error, host.position), (None, ms(20_000)));
}

#[test]
fn a_source_can_name_its_start_but_the_viewer_has_the_last_word() {
    for (hint, first) in [("4.5", "v360/3"), ("-5", "v360/8")] {
        let mut host = Host::new(|_, _| Ok(20_000));
        let start = format!("#EXTM3U\n#EXT-X-START:TIME-OFFSET={hint}\n");
        host.source = master().replace("#EXTM3U\n", &start).into();
        let source = host.source.clone();
        host.play();
        assert_eq!(host.pictures()[0], first);

        let mut host = Host::new(|_, _| Ok(20_000));
        host.source = source;
        host.seek(Time::ZERO);
        host.play();
        assert_eq!(host.pictures()[0], "v360/1");
    }
}

#[test]
fn a_quality_without_a_playlist_is_left_alone() {
    let mut host = Host::new(|path, _| match path {
        "v1080/list" => Err(Failure::Status(404)),
        _ => Ok(20_000),
    });
    host.source = master().into();
    host.play();
    assert_eq!(host.error, None);
    let pictures = host.pictures();
    assert!(pictures.iter().all(|p| !p.starts_with("v1080")));
    let tries = host.tries["v1080/list"];
    assert!((1..=5).contains(&tries), "asked {tries} times in 20 s");
    assert_eq!(pictures[9], "v720/10");
}

#[test]
fn a_film_starts_although_its_cheapest_qualities_have_no_playlist() {
    for (missing, failure) in [
        (&["v360/list"][..], Failure::Status(404)),
        (&["v360/list", "v720/list"], Failure::Status(404)),
        (&["v360/list"], Failure::Status(500)),
        (&["v360/list"], Failure::Damaged),
    ] {
        let mut host = Host::new(move |path, _| match missing.contains(&path) {
            true => Err(failure),
            false => Ok(20_000),
        });
        host.source = master().into();
        host.play();
        assert_eq!(host.error, None, "{missing:?} {failure:?}");
        assert_eq!(host.pictures().len(), 10);
    }
    // Once nothing is left to try, the viewer hears about it.
    for failure in [Failure::Status(404), Failure::Timeout] {
        let mut host = Host::new(move |path, _| match path.starts_with('v') {
            true => Err(failure),
            false => Ok(20_000),
        });
        host.source = master().into();
        host.open();
        host.until(|host| host.error.is_some());
    }
}

#[test]
fn encrypted_segments_wait_for_their_key_which_is_asked_for_once() {
    for key_fails in [false, true] {
        let mut host = Host::new(move |path, attempt| match (path, attempt) {
            ("v360/key" | "sound/key", 1) if key_fails => Err(Failure::Lost),
            _ => Ok(20_000),
        });
        host.source = master().into();
        host.locked = true;
        host.play();
        assert_eq!(host.error, None);
        assert_eq!(host.pictures().len(), 10);
        let tries = 1 + u32::from(key_fails);
        assert_eq!(
            (host.tries["v360/key"], host.tries["sound/key"]),
            (tries, tries)
        );
        assert_eq!(host.tries["v1080/key"], 1);
    }
    let mut host = Host::new(|path, _| match path {
        "sound/key" => Err(Failure::Status(403)),
        _ => Ok(20_000),
    });
    host.source = master().into();
    host.locked = true;
    host.play();
    assert_eq!(host.error, Some(Error::Http(403)));
    assert_eq!(host.tries.get("sound/1"), None, "nobody could decrypt it");
}

/// A film that is encrypted with one key for everything, on a distant server.
fn distant(
    master: String,
    network: impl FnMut(&str, u32) -> Result<u64, Failure> + 'static,
) -> Host {
    let mut host = Host::new(network);
    (host.source, host.locked, host.latency) = (master.into(), true, 200);
    let key = |number| match number {
        1 => "#EXT-X-KEY:METHOD=AES-128,URI=\"../key\"\n",
        _ => "",
    };
    for folder in ["v360", "v720", "v1080", "sound"] {
        let list = playlist_with("", true, SEGMENT, key);
        host.files.insert(format!("{folder}/list"), list);
    }
    host
}

/// The master with some more lines.
fn master_with(lines: &str) -> String {
    let first = "#EXT-X-MEDIA";
    master().replacen(first, &format!("{lines}{first}"), 1)
}

#[test]
fn a_key_that_the_master_names_costs_no_time() {
    const KEY: &str = "#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"key\"\n";
    let begin = |lines: &str, fails: bool| {
        let mut host = distant(master_with(lines), move |path, attempt| match path {
            "key" if fails && attempt == 1 => Err(Failure::Lost),
            _ => Ok(20_000),
        });
        host.open();
        host.send(Event::Play);
        host.until(|host| host.status.last() == Some(&Status::Playing));
        let began = host.now;
        host.until(Host::over);
        assert_eq!((&host.error, host.pictures().len()), (&None, 10));
        (began, host.tries["key"])
    };
    let (without, tries) = begin("", false);
    assert_eq!(tries, 2);
    let (with, tries) = begin(KEY, false);
    // The tracks share it.
    assert_eq!(tries, 1);
    assert!(with + 200 <= without, "{with} {without}");
    // Each asks for itself if that did not work.
    assert_eq!(begin(KEY, true).1, 3);
    // The viewer hardly needs so many.
    let more = ["a", "b", "key"].map(|name| KEY.replace("\"key", &format!("\"{name}")));
    assert_eq!(begin(&more.concat(), false), (without, 2));
}

#[test]
fn a_seek_does_not_cancel_a_key_that_every_track_waits_for() {
    let key = "#EXT-X-SESSION-KEY:METHOD=AES-128,URI=\"key\"\n";
    let slow = |path: &str| path == "key";
    let mut host = distant(master_with(key), move |path, _| {
        Ok(if slow(path) { 8 } else { 20_000 })
    });
    host.open();
    host.send(Event::Play);
    let is_ready = |command: &Command| matches!(command, Command::Announce { .. });
    host.until(|host| host.commands.iter().any(is_ready));
    host.step();
    host.seek(ms(10_000));
    let mut kept = host.kept.values();
    assert!(kept.any(|(path, here)| path == "key" && !here));
    host.until(Host::over);
    assert_eq!((&host.error, host.tries["key"]), (&None, 1));
}

#[test]
fn a_master_tells_of_the_stream_and_of_its_licences_at_once() {
    let licence = |system: u8, id: u8| {
        let mut data = b"\0\0\0\x21pssh\0\0\0\0".to_vec();
        data.extend([system; 16]);
        data.extend([0, 0, 0, 1, id]);
        data
    };
    let lines = [licence(1, 1), licence(2, 1), licence(2, 2)].map(|data| {
        format!(
            "#EXT-X-SESSION-KEY:METHOD=SAMPLE-AES-CTR,KEYFORMAT=\"urn:uuid:x\",\
             URI=\"data:text/plain;base64,{}\"\n",
            crate::base64::encode(&data)
        )
    });
    let data = "#EXT-X-SESSION-DATA:DATA-ID=\"com.a.title\",VALUE=\"Night\",LANGUAGE=\"en\"\n\
                #EXT-X-SESSION-DATA:DATA-ID=\"com.a.cast\",URI=\"../cast.json\"\n";
    for licences in [false, true] {
        let mut host = Host::new(|_, _| Ok(20_000));
        host.source = master_with(&(lines.concat() + data)).into();
        host.send(Event::Prefer(Preferences {
            licences,
            ..Preferences::default()
        }));
        host.open();
        // Nothing but the master is here.
        host.until(|host| !host.commands.is_empty() && host.now > 0 && !host.tries.is_empty());
        host.until(|host| host.tries.len() > 1);
        assert!(
            !host
                .commands
                .iter()
                .any(|c| matches!(c, Command::Announce { .. }))
        );
        let told: Vec<_> = host
            .commands
            .iter()
            .filter_map(|command| match command {
                Command::SessionData(data) => Some(data),
                _ => None,
            })
            .collect();
        let [data] = told[..] else { panic!("{told:?}") };
        assert_eq!((&*data[0].value, &*data[0].language), ("Night", "en"));
        let file = data[1].file.as_ref().unwrap();
        assert_eq!(file.address, "https://media.test/cast.json");
        assert!(!host.tries.keys().any(|path| path.contains("cast")));
        // The second system has two, and the viewer may need only one of them.
        let asked = host.commands.iter().filter_map(|command| match command {
            Command::Licence(data) => Some(data.clone()),
            _ => None,
        });
        let expected = licences.then(|| licence(1, 1));
        assert!(asked.eq(expected));
    }
}

#[test]
fn a_missing_segment_comes_from_another_quality_or_is_skipped() {
    // Another quality has it.
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = master().into();
    host.gaps = |quality, number| quality == "v1080" && number == 6;
    host.play();
    assert_eq!(host.error, None);
    let pictures = host.pictures();
    assert_eq!((pictures.len(), pictures[5]), (10, "v720/6"));
    assert!(!host.commands.iter().any(|c| matches!(c, Command::Skip(_))));

    // Nobody has it. The sound lacks more than the picture.
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = master().into();
    host.gaps = |quality, number| number == 3 || (quality == "sound" && number == 4);
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.pictures().len(), 9);
    let skips = host.commands.iter().filter_map(|c| match c {
        Command::Skip(to) => Some(*to),
        _ => None,
    });
    assert_eq!(skips.collect::<Vec<_>>(), [ms(8_000 + LAG)]);
    let asked = |path: &str| host.tries.contains_key(path);
    assert!(!asked("v360/3") && !asked("v720/3") && !asked("sound/4"));

    // A seek finds the quality that has it.
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = master().into();
    host.gaps = |quality, number| quality == "v360" && number == 9;
    host.open();
    host.until(|h| h.status.last() == Some(&Status::Paused));
    let before = host.played.len();
    host.seek(ms(17_000));
    host.until(|h| h.played.len() > before);
    assert_eq!(host.position, ms(17_000));
    host.send(Event::Play);
    host.until(Host::over);
    let shown = host.played[before..].iter().find(|p| p.starts_with('v'));
    assert!(
        shown.unwrap().ends_with("/9"),
        "{shown:?} shows nothing there"
    );

    // A seek into the hole goes to its end at once.
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = master().into();
    host.gaps = |_, number| number == 3;
    host.open();
    host.until(|h| h.status.last() == Some(&Status::Paused));
    host.seek(ms(4_900));
    assert_eq!(host.position, ms(6_000));
}

#[test]
fn an_index_inside_a_file_is_read_only_for_a_quality_that_plays() {
    let mut host = Host::new(|path, attempt| match (path, attempt) {
        ("sound/index", 1) => Err(Failure::Timeout),
        _ => Ok(20_000),
    });
    host.source = files().into();
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.pictures().len(), 10);
    assert_eq!(
        (host.pictures()[0], host.pictures()[9]),
        ("v360/1", "v1080/10")
    );
    assert_eq!(
        (host.tries["v360/index"], host.tries["v1080/index"]),
        (1, 1)
    );
    assert_eq!(host.tries.get("v720/index"), None);
}

/// A DASH manifest without its first set of tracks, the pictures.
fn unseen(text: &str) -> String {
    let (head, rest) = text.split_once("<AdaptationSet").unwrap();
    let (_, tail) = rest.split_once("</AdaptationSet>").unwrap();
    format!("{head}{tail}")
}

#[test]
fn a_dash_film_without_pictures_plays_and_has_none_to_show_beside_the_timeline() {
    for source in [manifest(), files()] {
        let mut host = Host::new(|_, _| Ok(20_000));
        host.source = unseen(source).into();
        host.open();
        host.until(|h| h.status.last() == Some(&Status::Paused));
        host.point(Some(ms(9_000)));
        assert_eq!(host.commands.last(), Some(&Command::Preview(None)));
        host.play();
        assert_eq!(host.error, None);
        assert!(host.pictures().is_empty());
        assert_eq!(host.played.len(), 10);
    }
}

#[test]
fn a_file_that_names_only_its_index_has_its_setup_before_that() {
    let named = r#"><Initialization range="0-99"/></SegmentBase>"#;
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = files().replace(named, "/>").into();
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.pictures().len(), 10);
    assert_eq!(host.tries["v360/setup"], 1);
}

#[test]
fn a_quality_of_the_sound_stays_the_same_in_every_period() {
    let (head, rest) = halves().split_once("<Period duration").unwrap();
    let (first, second) = rest.split_once("</Period>").unwrap();
    let with = |text: &str, order: [&str; 3]| {
        let (head, tail) = text.split_once(r#"<Representation id="sound""#).unwrap();
        let (one, tail) = tail.split_once("</Representation>").unwrap();
        let all = order.map(|id| {
            let rate = match id {
                "low" => "64000",
                "good" => "127000",
                _ => "192000",
            };
            let one = one.replace("128000", rate);
            format!(r#"<Representation id="{id}"{one}</Representation>"#)
        });
        format!("{head}{}{tail}", all.concat())
    };
    let first = with(first, ["low", "good", "rich"]);
    let second = with(second, ["rich", "low", "good"]);
    for quality in [0, 1, 2] {
        let mut host = Host::new(|_, _| Ok(20_000));
        host.source = format!("{head}<Period duration{first}</Period>{second}").into();
        host.open();
        host.until(|h| h.status.last() == Some(&Status::Paused));
        let track = Track::Audio;
        let from = host.played.len();
        let expected = ["good", "low", "rich"][quality];
        let quality = Some(quality);
        host.send(Event::Select { track, quality });
        host.play();
        assert_eq!(host.error, None);
        let mut sound = host.played[from..].iter().filter(|p| !p.starts_with('v'));
        assert!(sound.all(|path| path.starts_with(expected)), "{expected}");
        assert!(host.played.last().unwrap().ends_with("/5"));
    }
}

#[test]
fn protected_media_plays_only_where_the_host_can_get_a_licence() {
    let locked = r#"<ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011"/>"#;
    let source = manifest().replace("<Repres", &format!("{locked}<Repres"));
    let source: &str = source.leak();
    for licences in [false, true] {
        let mut host = Host::new(|_, _| Ok(8_000));
        host.source = source.into();
        host.send(Event::Prefer(Preferences {
            licences,
            ..Preferences::default()
        }));
        host.play();
        let error = (!licences).then(|| missing("encrypted DASH"));
        assert_eq!(host.error, error);
    }
}

#[test]
fn protected_hls_is_unsupported_and_a_broken_playlist_is_not() {
    let widevine = "#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"data:text/plain;base64,AAAA\",\
        KEYFORMAT=\"urn:uuid:edef8ba9-79d6-4ace-a3c8-27dcd51d21ed\"\n";
    let nothing = "#EXT-X-KEY:URI=\"key\"\n";
    let broken = Error::Media("Missing HLS encryption method.");
    for (key, error) in [(widevine, missing("encrypted HLS")), (nothing, broken)] {
        // The key stands in the only playlist, or in those behind the first one.
        for single in [true, false] {
            let mut host = Host::new(|_, _| Ok(8_000));
            let list = |folder: &str| {
                playlist(folder, false).replacen("#EXTINF", &format!("{key}#EXTINF"), 1)
            };
            if single {
                host.source = list("v360/").into();
            } else {
                host.source = master().into();
                for folder in ["v360", "v720", "v1080", "v2160"] {
                    host.files.insert(format!("{folder}/list"), list(""));
                }
            }
            host.play();
            assert_eq!(host.error, Some(error.clone()), "{single}");
            assert!(host.played.is_empty());
        }
    }
}

#[test]
fn a_film_with_an_ad_on_another_server_is_refused_by_name() {
    let ad = r#"<Period xmlns:xlink="http://www.w3.org/1999/xlink" duration="PT8S"
        xlink:href="https://ads.example.com/ad.xml" xlink:actuate="onLoad"/>"#;
    let mut host = Host::new(|_, _| Ok(8_000));
    host.source = manifest()
        .replacen("<Period>", &format!("{ad}<Period>"), 1)
        .into();
    host.play();
    let expected = missing("DASH with periods on another server");
    assert_eq!(host.error, Some(expected));
}

#[test]
fn a_film_that_asks_for_something_unknown_is_refused_by_name() {
    let unknown = r#"<EssentialProperty schemeIdUri="urn:example:must-understand"/>"#;
    let mut host = Host::new(|_, _| Ok(8_000));
    host.source = manifest()
        .replace("<Repres", &format!("{unknown}<Repres"))
        .into();
    host.play();
    let expected = missing("DASH with an unknown essential property");
    assert_eq!(host.error, Some(expected));
}

/// The quality and the number of a segment.
fn numbered(path: &str) -> Option<(&str, i64)> {
    let (quality, number) = path.split_once('/')?;
    Some((quality, number.parse().ok()?))
}

/// A server that has everything except what `lacks` says.
fn without(lacks: fn(&str, i64) -> bool, failure: Failure) -> Host {
    let mut host = Host::new(move |path, _| match numbered(path) {
        Some((quality, number)) if lacks(quality, number) => Err(failure),
        _ => Ok(20_000),
    });
    host.lacks = lacks;
    host
}

#[test]
fn a_film_goes_on_behind_what_nobody_can_use() {
    let skips = |host: &Host| {
        let skips = host.commands.iter().filter_map(|c| match c {
            Command::Skip(to) => Some(*to),
            _ => None,
        });
        skips.collect::<Vec<_>>()
    };
    for source in [manifest(), master()] {
        for failure in [Failure::Status(404), Failure::Damaged] {
            for drags in [false, true] {
                // The picture lacks one segment, and the sound another one.
                let mut host = without(
                    |quality, number| match quality {
                        "sound" => number == 8,
                        _ => number == 4,
                    },
                    failure,
                );
                (host.source, host.drags) = (source.into(), drags);
                host.play();
                assert_eq!(host.error, None);
                assert_eq!(host.pictures().len(), 9);
                assert!(!host.pictures().iter().any(|path| path.ends_with("/4")));
                assert_eq!(skips(&host).len(), 2, "{:?}", skips(&host));
                // Nothing is asked for in vain once more.
                let tries = |path: &str| host.tries.get(path).copied().unwrap_or(0);
                let most = if failure == Failure::Damaged { 6 } else { 1 };
                let vain = (tries("v720/4"), tries("sound/8"));
                assert!(vain.0 <= most && vain.1 <= most, "{failure:?}: {vain:?}");
                let before = host.tries.clone();
                host.seek(ms(6_500));
                assert_eq!(host.position, ms(8_000), "there is nothing before that");
                host.until(|h| h.pictures().last().is_some_and(|p| p.ends_with("/6")));
                assert_eq!(host.tries.get("v720/4"), before.get("v720/4"));
            }
        }
    }
}

#[test]
fn a_film_ends_where_nothing_more_can_be_used() {
    for source in [manifest(), master()] {
        for failure in [Failure::Status(404), Failure::Damaged] {
            let mut host = without(|_, number| number > 3, failure);
            host.source = source.into();
            host.play();
            assert_eq!(host.error, Some(failure.into()));
            // It plays what there is, and does not try the rest of the film.
            let last = host.tries.keys().filter_map(|path| path.split_once('/'));
            let last = last
                .filter_map(|(_, number)| number.parse::<i64>().ok())
                .max();
            assert!(last.unwrap() < 9, "{last:?}");
        }
    }
}

#[test]
fn what_the_output_refused_before_is_left_out() {
    let avoid = |paths: &[&str]| {
        let mut host = Host::new(|_, _| Ok(20_000));
        host.play();
        let fetched = |path: &str| {
            host.commands.iter().find_map(|command| match command {
                Command::Fetch { from, .. } if from.path.ends_with(path) => Some(from.clone()),
                _ => None,
            })
        };
        let known = fetched("v720/6").or_else(|| fetched("v1080/6")).unwrap();
        let mut host = Host::new(|_, _| Ok(20_000));
        for path in paths {
            let mut other = known.clone();
            let end = known.path.rfind("/v").unwrap();
            other.path = format!("{}/{path}", &known.path[..end]);
            host.send(Event::Avoid(other));
        }
        host.play();
        host
    };
    // Another quality has it.
    let host = avoid(&["v1080/6"]);
    assert_eq!(host.error, None);
    assert_eq!(host.pictures()[5], "v720/6");
    assert_eq!(host.tries.get("v1080/6"), None);
    // The setup of a quality takes all of it with it.
    let host = avoid(&["v1080/setup", "v720/setup"]);
    assert_eq!(host.error, None);
    let pictures = host.pictures();
    assert!(
        pictures.iter().all(|p| p.starts_with("v360/")),
        "{pictures:?}"
    );
    let host = avoid(&["v1080/setup", "v720/setup", "v360/setup"]);
    assert_eq!(host.error, Some(Failure::Damaged.into()));
}

#[test]
fn a_film_goes_on_in_another_quality_where_one_lacks_a_segment() {
    for (source, failure) in [
        (manifest(), Failure::Status(404)),
        (master(), Failure::Status(404)),
        (manifest(), Failure::Damaged),
        (master(), Failure::Damaged),
    ] {
        let mut host = Host::new(move |path, _| match path {
            "v360/1" | "v1080/6" => Err(failure),
            _ => Ok(20_000),
        });
        host.source = source.into();
        host.play();
        assert_eq!(host.error, None);
        let pictures = host.pictures();
        assert_eq!(pictures.len(), 10, "{pictures:?}");
        assert_eq!((pictures[0], pictures[5]), ("v720/1", "v720/6"));
    }
}

#[test]
fn what_was_loaded_earlier_is_no_reason_to_skip_what_comes_before_it() {
    let late = std::rc::Rc::new(std::cell::Cell::new(false));
    let slow = late.clone();
    let mut host = Host::new(move |_, _| Ok(if slow.get() { 300 } else { 20_000 }));
    host.keeps = true;
    host.open();
    host.until(|h| h.status.last() == Some(&Status::Paused));
    host.seek(ms(14_000));
    let far = |h: &Host, track| h.reach(track, ms(15_000)) > ms(17_000);
    host.until(|h| far(h, Track::Video) && far(h, Track::Audio));
    // Go back to the start, and find a slow network where nothing is loaded yet.
    late.set(true);
    host.reports = 250;
    host.seek(ms(1_000));
    host.send(Event::Play);
    host.until(Host::over);
    assert_eq!(host.error, None);
    let skipped = host.commands.iter().any(|c| matches!(c, Command::Skip(_)));
    assert!(!skipped, "the viewer missed a part of the film");
}

#[test]
fn a_quality_that_was_never_read_starts_where_the_viewer_is() {
    let mut host = Host::new(|_, _| Ok(20_000));
    host.source = files().into();
    host.open();
    host.until(|h| h.status.last() == Some(&Status::Paused));
    host.seek(ms(13_000));
    let quality = Some(1);
    host.send(Event::Select {
        track: Track::Video,
        quality,
    });
    let from = host.played.len();
    host.play();
    assert_eq!(host.error, None);
    let picture = |path: &&String| path.starts_with('v');
    let first = host.played[from..].iter().find(picture);
    assert_eq!(first.map(String::as_str), Some("v720/7"));
}

#[test]
fn lost_downloads_do_not_make_a_bad_answer_worse() {
    let mut host = Host::new(|path, attempt| match (path, attempt) {
        ("v1080/4", 1 | 2) => Err(Failure::Lost),
        ("v1080/4", 3) => Err(Failure::Damaged),
        _ => Ok(20_000),
    });
    host.play();
    assert_eq!(host.error, None);
    assert_eq!(host.tries["v1080/4"], 4);
    assert_eq!(host.pictures().len(), 10);
}

#[test]
fn a_picture_wakes_up_behind_a_hole_that_nobody_told_of() {
    // A tab in the background reports so rarely that a hole can fall in between.
    for reports in [2_500, 3_000, 3_500, 4_000, 5_000] {
        for source in [manifest(), master()] {
            let mut host = without(
                |quality, number| quality != "sound" && number == 4,
                Failure::Status(404),
            );
            (host.source, host.drags, host.reports) = (source.into(), true, reports);
            host.play();
            assert_eq!(host.error, None);
            assert_eq!(host.pictures().len(), 9);
        }
    }
}

#[test]
fn a_missing_segment_is_asked_for_again_after_a_while() {
    let there = std::rc::Rc::new(std::cell::Cell::new(false));
    let arrived = there.clone();
    let mut host = Host::new(move |path, _| match numbered(path) {
        Some((quality, 4)) if quality != "sound" && !arrived.get() => Err(Failure::Status(404)),
        _ => Ok(20_000),
    });
    host.lacks = |quality, number| quality != "sound" && number == 4;
    host.play();
    assert_eq!(host.error, None);
    let shown = |host: &Host| host.pictures().iter().any(|path| path.ends_with("/4"));
    assert!(!shown(&host));
    // The server gets it a minute later.
    let ended = host.now;
    host.until(|h| h.now > ended + 60_000);
    there.set(true);
    host.lacks = |_, _| false;
    host.seek(ms(6_500));
    host.until(shown);
    assert_eq!(host.position, ms(6_500));
}

#[test]
fn what_the_output_kept_behind_a_missing_segment_stays() {
    let mut host = without(
        |quality, number| quality != "sound" && number == 4,
        Failure::Status(404),
    );
    host.keeps = true;
    host.open();
    host.until(|h| h.status.last() == Some(&Status::Paused));
    host.seek(ms(8_500));
    host.send(Event::Play);
    host.until(Host::over);
    let loaded = host.played.len();
    host.seek(ms(7_000));
    host.send(Event::Play);
    host.until(Host::over);
    assert_eq!(host.error, None);
    assert_eq!(host.played[loaded..], ["sound/4"]);
}

#[test]
fn a_clip_without_anything_to_show_does_not_just_end() {
    // All of it is one segment.
    let clip =
        [60_000, 25_600, 180_000, 96_000]
            .iter()
            .fold(manifest().to_owned(), |text, ticks| {
                let long = format!("duration=\"{ticks}0\"");
                text.replace(&format!("duration=\"{ticks}\""), &long)
            });
    let clip: &str = clip.leak();
    for failure in [Failure::Status(404), Failure::Damaged] {
        let mut host = without(|quality, _| quality != "sound", failure);
        (host.source, host.sound) = (clip.into(), LENGTH);
        host.play();
        assert_eq!(host.error, Some(failure.into()));
        assert_eq!(host.tries.get("v360/2"), None);
    }
}

#[test]
fn a_film_without_its_end_is_over_for_who_starts_there() {
    let mut host = without(|_, number| number == 10, Failure::Status(404));
    host.seek(ms(19_000));
    host.play();
    assert_eq!(host.error, None);
}

#[test]
fn another_quality_can_have_the_end() {
    for source in [manifest(), master()] {
        for failure in [Failure::Status(404), Failure::Damaged] {
            // Only the smallest picture has it.
            let lacks =
                |quality: &str, number| number == 10 && !["v360", "sound"].contains(&quality);
            let mut host = without(lacks, failure);
            host.source = source.into();
            host.play();
            assert_eq!(host.error, None);
            assert_eq!(host.tries.get("v360/10"), Some(&1));
            assert!(
                host.holes.is_empty(),
                "The film ended without its last picture"
            );
        }
    }
}
