//! Streams of every kind: a host for [`xvp_core::engine`].
//!
//! The engine decides. This downloads for it, unpacks the media, and hands the pictures
//! and the sound to their outputs. A native output takes one of the two, so a segment
//! with both is taken apart.

use super::{
    Fetch, Lane, News, Offer, Piece, Preview, Reason, Status,
    captions::{self, Captions},
    downloads::{Done, Downloads, Plan, Report},
    earlier::{Earlier, Spot},
    index as place,
    parts::Parts,
    source::{Act, Feed, Input, Outbox},
    unpack::{
        self, Coming, Formats, Past, Placement, Setup, Tail, Trouble, is_transport_stream, packets,
        read_past, unpack,
    },
};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::Duration,
};
use xvp_core::{
    adaptive::{Resource, Throughput, hls::sound_only, smooth},
    captions::carried::Given,
    client_data::{Note, Object},
    engine::{
        Command, Engine, Error, Event, Failure, Held, Inside, Picture, Purpose, Quality, RequestId,
        Status as State, Subtitle, Took, Track, View,
    },
    fragment::{Header, is_whole},
    order::sort_by_key,
    source::DOWNLOAD_LIMIT,
    start::Flow,
    time::Time,
};

/// A manifest that is larger than this is an attack or a mistake.
const MANIFEST: u64 = 16 * 1024 * 1024;
/// The largest answers of the smaller services.
const TEXT: u64 = 2 * 1024 * 1024;
const PREVIEW: u64 = 8 * 1024 * 1024;
const SERVICE: u64 = 64 * 1024;
const KEY: u64 = 16;
/// A service that tells which server to prefer is not worth waiting for.
const PATIENCE: Duration = Duration::from_secs(10);
/// So many segments in a row can be damaged so that nothing here knows them, when others
/// were fine.
const STRANGE: usize = 2;
/// The engine counts by a list, and that can promise a frame of sound too much.
const FRAME: Time = Time::from_millis(50);
/// More segments than this are not worth remembering for an output that refuses one.
const SOURCES: usize = 4096;

/// What a download turns into, unless it is a segment.
enum Load {
    /// The engine reads the text, whatever kind of manifest it is.
    Manifest(String),
    /// The engine reads these bytes from this address.
    Plain(String),
    /// The engine reads the date in the headers.
    Date(String),
    Key,
    /// A part of a picture for the timeline. Its bytes have to be rewritten if there is
    /// an address.
    Picture(Option<String>),
    /// What opens the segments of a track, from here.
    Setup(Track, Resource),
}

/// What opens the segments behind it.
enum Opening {
    /// A setup for streamed MP4.
    Setup(Setup),
    /// The header of a transport stream, or another segment of it. Its segments still
    /// bring their own setup once they are converted.
    Header(Box<Past>),
}

/// A segment, from the request until the output has all of it.
struct Segment {
    /// The download, by which the shelves know its media.
    number: u32,
    /// Where it is among the others, with the setup that decodes it unless it brings its
    /// own.
    spot: Spot,
    /// The address, if its bytes have to be rewritten.
    smooth: Option<String>,
    from: Resource,
    /// Whether the output can take it while it arrives.
    progressive: bool,
    /// Whether the service can still be recording it.
    growing: bool,
    /// Whether the engine knows that its beginning is here.
    started: bool,
    /// What was converted of a transport stream before all of it is here.
    parts: Option<Parts>,
    /// All of a transport stream that waits for headers.
    raw: Option<Done>,
    whole: Option<Whole>,
    given: Option<Giving>,
}

impl Segment {
    /// What decodes it if it brings that along.
    fn own(&self) -> Option<&Setup> {
        match &self.whole {
            Some(whole) => whole.setup.as_ref(),
            None => self.parts.as_ref()?.setup(),
        }
    }
}

/// All of a segment.
struct Whole {
    bytes: Arc<Vec<u8>>,
    /// What its own setup says, which then counts.
    setup: Option<Setup>,
    /// What follows with other setups.
    more: Vec<(Setup, Arc<Vec<u8>>)>,
    origin: Option<Time>,
    /// Whether it says when it starts.
    timed: bool,
    /// What was downloaded, and how long that took.
    size: u32,
    took: Took,
}

/// A segment that the output takes while it arrives.
struct Giving {
    setup: Setup,
    place: Placement,
    /// Where it ends on the timeline.
    until: Time,
    /// Whether to wait for all of it, which alone tells what the last picture is.
    waits: bool,
    /// How many bytes the output has, and what else it gets of the fragment behind them.
    done: usize,
    coming: Option<Coming>,
    /// Whether the outputs know that more of it comes.
    grows: bool,
    /// Where the outputs were before.
    before: [Option<Tail>; 2],
}

/// Where a part of the timeline comes from.
struct Origin {
    track: Track,
    span: (Time, Time),
    from: Resource,
}

/// One connection to a stream.
pub(super) struct Stream {
    engine: Engine,
    /// The address and the date with which to begin.
    opening: Option<(String, Time)>,
    downloads: Downloads,
    /// Whether any of it came from this device.
    nearby: bool,
    /// What arrives at the moment.
    flow: Flow,
    /// The names that the engine has for the downloads.
    flights: HashMap<u32, RequestId>,
    loads: HashMap<RequestId, Load>,
    segments: HashMap<RequestId, Segment>,
    /// Downloads that are in their own address.
    embedded: VecDeque<(RequestId, Vec<u8>)>,
    keys: HashMap<RequestId, [u8; 16]>,
    setups: HashMap<RequestId, Opening>,
    earlier: Earlier,
    /// The setup last asked for of each track.
    latest: [Option<RequestId>; 2],
    pictures: HashMap<RequestId, Arc<Vec<u8>>>,
    formats: Formats,
    captions: Captions,
    /// The captions in the picture that the viewer reads.
    inside: [Option<Inside>; 2],
    video: Vec<Quality>,
    audio: Vec<Quality>,
    subtitles: Vec<Subtitle>,
    /// Whether the application has yet to hear of these.
    news: bool,
    /// Whether what the engine takes for pictures is only sound.
    radio: bool,
    /// The quality that each track was last given in.
    chosen: [Option<usize>; 2],
    /// Where the media of each output ends.
    tails: [Option<Tail>; 2],
    /// Which outputs got anything.
    used: [bool; 2],
    /// Whether that was all of a segment, or a piece of one that is still recorded.
    settled: bool,
    /// Which tracks were unpacked, and the last segments of each that nothing here can
    /// unpack.
    read: [bool; 2],
    unknown: [Vec<Resource>; 2],
    /// The end, unless more will follow.
    end: Option<Time>,
    origins: VecDeque<Origin>,
    /// Take nothing from a cache, because an output refused something.
    distrust: bool,
    over: bool,
}

pub(super) const fn index(track: Track) -> usize {
    match track {
        Track::Video => 0,
        Track::Audio => 1,
    }
}

/// Whether a type names sound and nothing else.
fn is_sound(mime: &str) -> bool {
    let codecs = mime.split_once("codecs=").map_or("", |(_, codecs)| codecs);
    let codecs = codecs.trim_matches('"');
    if codecs.is_empty() {
        mime.starts_with("audio/")
    } else {
        codecs.split(',').all(sound_only)
    }
}

impl Stream {
    /// A stream that opens with the first [`Input::Tick`]. `date` is the time since 1970
    /// by the clock of the device. An output refused what is `avoided`. With `distrust`
    /// it refused something that a cache may have a bad copy of.
    pub fn new(address: &str, date: Time, avoided: &[Resource], distrust: bool) -> Self {
        let mut engine = Engine::default();
        for media in avoided {
            engine.handle(Event::Avoid(media.clone()), Duration::ZERO);
        }
        Self {
            engine,
            opening: Some((address.to_owned(), date)),
            downloads: Downloads::default(),
            nearby: false,
            flow: Flow::default(),
            flights: HashMap::new(),
            loads: HashMap::new(),
            segments: HashMap::new(),
            embedded: VecDeque::new(),
            keys: HashMap::new(),
            setups: HashMap::new(),
            earlier: Earlier::default(),
            latest: [None; 2],
            pictures: HashMap::new(),
            formats: Formats::default(),
            captions: captions::reader(),
            inside: [None; 2],
            video: Vec::new(),
            audio: Vec::new(),
            subtitles: Vec::new(),
            news: false,
            radio: false,
            chosen: [None; 2],
            tails: [None; 2],
            used: [false; 2],
            settled: false,
            read: [false; 2],
            unknown: [Vec::new(), Vec::new()],
            end: None,
            origins: VecDeque::new(),
            distrust,
            over: false,
        }
    }

    /// Begin with what another stream [knows](Self::known) about the connection.
    pub fn expect(&mut self, speed: Throughput) {
        self.engine.expect(speed);
    }

    /// What this one knows about it. None if any of it was on this device, because the speed of
    /// a disk says nothing about a network.
    pub fn known(&self) -> Option<&Throughput> {
        (!self.nearby).then(|| self.engine.speed())
    }

    /// Whether the outputs get a segment that is still arriving. The engine counts it
    /// only when all of it is here.
    pub fn is_arriving(&self) -> bool {
        let given = |segment: &Segment| segment.given.is_some();
        self.segments.values().any(given)
    }

    /// Whether an output probably gets something of a segment that is still arriving. Its
    /// sound can be behind all of its pictures, also in a fragment of its own that nobody
    /// has seen yet. The setup knows about it.
    pub fn brings(&self, lane: Lane) -> bool {
        self.segments.values().any(|segment| {
            let takes = self.lanes(segment.spot.track).contains(&lane);
            let given = segment.given.as_ref();
            takes && given.is_some_and(|giving| giving.setup.has(lane))
        })
    }

    /// Whether the outputs ever got more than the beginning of a segment, as far as the
    /// service has it.
    pub const fn is_settled(&self) -> bool {
        self.settled
    }

    /// Whether the service was still recording such a segment when it was asked for.
    pub fn is_recording(&self) -> bool {
        let given = |segment: &Segment| segment.given.is_some() && segment.growing;
        self.segments.values().any(given)
    }

    /// The clock runs with the beginning of a segment that the engine does not count yet.
    pub fn runs(&mut self) {
        self.engine.runs();
    }

    /// How long the network takes for what plays in this much time at this rate, if it goes
    /// on as it does. None if nobody can say that.
    pub fn takes(&self, media: Time, rate: f64, now: Duration) -> Option<Duration> {
        let bytes = media.as_seconds() * rate.max(1.) * self.engine.bandwidth() as f64 / 8.;
        let coming = self.downloads.coming().unwrap_or(0);
        let takes = self.flow.takes(bytes, coming, now)?;
        // The engine asks for a segment when the one before is here.
        let wait = if bytes > coming as f64 {
            self.flow.wait()
        } else {
            Duration::ZERO
        };
        (bytes > 0.).then(|| takes + wait)
    }

    /// Where the media of an output at a time comes from.
    pub fn source(&self, lane: Lane, at: Time) -> Option<&Resource> {
        let track = self.track(lane)?;
        let origin = |o: &&Origin| o.track == track && o.span.0 <= at && at < o.span.1;
        self.origins.iter().rev().find(origin).map(|o| &o.from)
    }

    /// The outputs that get media of a track.
    fn lanes(&self, track: Track) -> &'static [Lane] {
        match track {
            Track::Audio => &[Lane::Sound],
            Track::Video if self.radio => &[Lane::Sound],
            Track::Video if self.audio.is_empty() => &Lane::ALL,
            Track::Video => &[Lane::Picture],
        }
    }

    /// The track that decides about an output.
    fn track(&self, lane: Lane) -> Option<Track> {
        match lane {
            Lane::Picture => (!self.radio).then_some(Track::Video),
            Lane::Sound if self.audio.is_empty() => Some(Track::Video),
            Lane::Sound => Some(Track::Audio),
        }
    }

    /// The output by which a viewer chooses the quality of a track.
    fn named(&self, track: Track) -> Lane {
        if track == Track::Audio || self.radio {
            Lane::Sound
        } else {
            Lane::Picture
        }
    }

    /// What the shelves hold, by the tracks of the engine. A muxed one is only where
    /// both outputs have something. What is still arriving comes again, but what is behind
    /// that stays.
    fn held(&self, shelves: &[super::source::Held]) -> Vec<Held> {
        let mut held = Vec::new();
        for track in [Track::Video, Track::Audio] {
            let arriving = |s: &&Segment| s.spot.track == track && s.given.is_some();
            let arriving = self.segments.values().filter(arriving);
            let mut both = vec![(Time::ZERO, Time::MAX)];
            for giving in arriving.filter_map(|segment| segment.given.as_ref()) {
                let around = |(from, until)| [(from, giving.place.from), (giving.until, until)];
                both = both.into_iter().flat_map(around).collect();
            }
            let lanes = self.lanes(track).iter();
            let used: Vec<_> = lanes.filter(|lane| self.used[place(**lane)]).collect();
            for &&lane in &used {
                let mut common = Vec::new();
                for &(from, until) in &both {
                    let shelf = shelves.iter().filter(|held| held.lane == lane);
                    let parts = shelf.map(|held| (held.from.max(from), held.until.min(until)));
                    common.extend(parts.filter(|(from, until)| from < until));
                }
                both = common;
            }
            if !used.is_empty() {
                held.extend(
                    both.into_iter()
                        .map(|(from, until)| Held { track, from, until }),
                );
            }
        }
        held
    }

    /// Tell the engine something and do what it wants.
    fn say(&mut self, event: Event<'_>, now: Duration, out: &mut Outbox) {
        self.engine.handle(event, now);
        while let Some(command) = self.engine.poll() {
            if !self.over {
                self.obey(command, now, out);
            }
        }
    }

    fn fail(&mut self, id: RequestId, failure: Failure, now: Duration, out: &mut Outbox) {
        self.loads.remove(&id);
        self.drop_segment(id, out);
        self.say(Event::Failed { id, failure }, now, out);
    }

    /// Forget a segment, and what the outputs have of it unless that is all.
    fn drop_segment(&mut self, id: RequestId, out: &mut Outbox) {
        let Some(segment) = self.segments.remove(&id) else {
            return;
        };
        if let Some(giving) = segment.given {
            for &lane in self.lanes(segment.spot.track) {
                let media = segment.number;
                out.push(Act::Forget { lane, media });
                self.tails[place(lane)] = giving.before[place(lane)];
            }
        }
    }

    /// Nothing here can play this, but something else may.
    fn decline(&mut self, reason: &'static str, out: &mut Outbox) {
        self.over = true;
        for id in self.downloads.running().collect::<Vec<_>>() {
            self.downloads.forget(id);
            out.push(Act::Cancel(id));
        }
        out.push(Act::Tell(News::Declined(reason)));
    }

    /// An answer makes no sense or is an error. The platform need not load the rest.
    fn give_up(&mut self, number: u32, failure: Failure, now: Duration, out: &mut Outbox) {
        out.push(Act::Cancel(number));
        if let Some(id) = self.flights.remove(&number) {
            self.fail(id, failure, now, out);
        }
    }

    /// A download is over. Give what arrived to whom it is for.
    fn finished(&mut self, number: u32, now: Duration, out: &mut Outbox) {
        let done = self.downloads.finished(number, now);
        let (Some(id), Some(done)) = (self.flights.remove(&number), done) else {
            return;
        };
        let taken = match done {
            Ok(done) => self.take(id, done, now, out),
            Err(failure) => Err(failure),
        };
        if let Err(failure) = taken {
            self.fail(id, failure, now, out);
        }
    }

    /// The text of a manifest. None if it is protected, which is no damage.
    fn read_manifest(
        &mut self,
        bytes: Vec<u8>,
        out: &mut Outbox,
    ) -> Result<Option<String>, Failure> {
        match smooth::manifest(bytes) {
            Ok(text) => Ok(Some(text)),
            Err(smooth::PROTECTED) => {
                self.decline("encrypted Smooth Streaming", out);
                Ok(None)
            }
            Err(_) => Err(Failure::Damaged),
        }
    }

    /// Read what arrived. An error if it cannot be what was asked for.
    fn take(
        &mut self,
        id: RequestId,
        done: Done,
        now: Duration,
        out: &mut Outbox,
    ) -> Result<(), Failure> {
        let Some(load) = self.loads.remove(&id) else {
            return self.take_segment(id, done, now, out);
        };
        let (size, took) = (size(done.bytes.len()), done.took);
        let whole = |address: String| {
            let known = !done.address.is_empty();
            if known { done.address.clone() } else { address }
        };
        match load {
            Load::Manifest(address) => {
                let Some(text) = self.read_manifest(done.bytes, out)? else {
                    return Ok(());
                };
                let (body, address) = (text.as_bytes(), &whole(address));
                self.say(Event::Body { id, body, address }, now, out);
                return Ok(());
            }
            Load::Plain(address) => {
                let (body, address) = (&done.bytes, &address);
                self.say(Event::Body { id, body, address }, now, out);
                return Ok(());
            }
            Load::Date(address) => {
                let date = done.date.ok_or(Failure::Damaged)?;
                let (body, address) = (date.as_bytes(), &address);
                self.say(Event::Body { id, body, address }, now, out);
                return Ok(());
            }
            Load::Key => {
                let key = done.bytes.try_into().map_err(|_| Failure::Damaged)?;
                self.keys.insert(id, key);
            }
            Load::Picture(smooth) => {
                // A transport stream can need a header that has yet to arrive.
                let bytes = if smooth.is_some() {
                    let unpacked = unpack(done.bytes, smooth.as_deref(), &Past::default());
                    unpacked.map_err(|_| Failure::Damaged)?.bytes
                } else {
                    done.bytes
                };
                self.pictures.insert(id, Arc::new(bytes));
            }
            Load::Setup(track, from) => {
                let taken = self.take_setup(id, track, done, now, out);
                if taken == Err(Trouble::Unknown) {
                    // Another quality can have one that is known here. If none has, this
                    // is why the stream does not play.
                    self.wonder(track, from);
                }
                return taken.map_err(|_| Failure::Damaged);
            }
        }
        let start = None;
        let event = Event::Stored {
            id,
            bytes: size,
            took,
            start,
        };
        self.say(event, now, out);
        Ok(())
    }

    fn take_setup(
        &mut self,
        id: RequestId,
        track: Track,
        done: Done,
        now: Duration,
        out: &mut Outbox,
    ) -> Result<(), Trouble> {
        let (bytes, took) = (size(done.bytes.len()), done.took);
        if is_transport_stream(&done.bytes) {
            let past = read_past(&done.bytes).ok_or(Trouble::Unknown)?;
            // It is from before the segments that wait for what they lack.
            for segment in self.segments.values() {
                let spot = segment.spot;
                if segment.raw.is_some() && spot.track == track && spot.setup != Some(id) {
                    for number in [(0, 0), spot.number] {
                        self.earlier.learn(Spot { number, ..spot }, past.clone());
                    }
                }
            }
            self.setups.insert(id, Opening::Header(Box::new(past)));
        } else {
            if !is_whole(&done.bytes) {
                return Err(Trouble::Damaged);
            }
            let header = Header::read(&done.bytes).ok_or(Trouble::Unknown)?;
            if header.is_protected() {
                self.decline("protected media", out);
                return Ok(());
            }
            let setup = self.formats.setup(header, out);
            self.learn(track, &setup);
            self.setups.insert(id, Opening::Setup(setup));
            if track == Track::Video {
                self.captions.setup(id.get(), &Arc::new(done.bytes));
            }
        }
        let start = None;
        let event = Event::Stored {
            id,
            bytes,
            took,
            start,
        };
        self.say(event, now, out);
        // Its first segment may have been faster.
        let early = self.segments.iter();
        let waits = |s: &Segment| s.spot.setup.is_some() || s.raw.is_some();
        let early = early.filter(|(_, s)| s.spot.track == track && waits(s));
        let mut early: Vec<_> = early.map(|(id, _)| *id).collect();
        sort_by_key(&mut early, |id| id.get().into());
        for media in early {
            let raw = self.segments.get_mut(&media).and_then(|s| s.raw.take());
            if let Some(done) = raw {
                if let Err(failure) = self.take_segment(media, done, now, out) {
                    self.fail(media, failure, now, out);
                }
                continue;
            }
            self.report(media, now, out);
        }
        Ok(())
    }

    fn take_segment(
        &mut self,
        id: RequestId,
        done: Done,
        now: Duration,
        out: &mut Outbox,
    ) -> Result<(), Failure> {
        // It may have been cancelled on the way here.
        let Some(segment) = self.segments.get(&id) else {
            return Ok(());
        };
        let opening = self.opening(segment);
        if is_transport_stream(&done.bytes) && segment.spot.setup.is_some() && opening.is_none() {
            // It can lack what its header says.
            self.wait(id, done);
            return Ok(());
        }
        let spot = segment.spot;
        let track = spot.track;
        let (size, took) = (size(done.bytes.len()), done.took);
        let past = self.past(segment);
        let unpacked = match unpack(done.bytes, segment.smooth.as_deref(), &past) {
            Ok(unpacked) => unpacked,
            Err(Trouble::Headless(bytes)) => {
                // If nobody has them, this is why the stream does not play.
                let from = segment.from.clone();
                self.wonder(track, from);
                self.wait(id, Done { bytes, ..done });
                self.say(Event::Headless { id }, now, out);
                return Ok(());
            }
            Err(trouble) => {
                let from = segment.from.clone();
                self.misread(track, from, &trouble, out);
                return Err(Failure::Damaged);
            }
        };
        let mut setup = None;
        let mut more = Vec::new();
        if spot.setup.is_none() || unpacked.past.is_some() {
            let Some(header) = Header::read(&unpacked.bytes) else {
                let from = segment.from.clone();
                self.misread(track, from, &Trouble::Unknown, out);
                return Err(Failure::Damaged);
            };
            if header.is_protected() {
                self.decline("protected media", out);
                return Ok(());
            }
            let own = self.formats.setup(header, out);
            self.learn(track, &own);
            setup = Some(own);
            for bytes in unpacked.more {
                let header = Header::read(&bytes).ok_or(Failure::Damaged)?;
                more.push((self.formats.setup(header, out), Arc::new(bytes)));
            }
        }
        self.unknown[index(track)].clear();
        if let Some(past) = unpacked.past {
            self.earlier.follow(spot, past);
        }
        let bytes = Arc::new(unpacked.bytes);
        let captioned = track == Track::Video && self.captions.arrived(id.get(), &bytes);
        if captioned {
            self.caption(out);
        }
        if let Some(segment) = self.segments.get_mut(&id) {
            segment.whole = Some(Whole {
                bytes,
                setup,
                more,
                origin: unpacked.origin,
                timed: unpacked.timed,
                size,
                took,
            });
        }
        self.report(id, now, out);
        Ok(())
    }

    /// Keep all of a segment until what it lacks is here.
    fn wait(&mut self, id: RequestId, done: Done) {
        if let Some(segment) = self.segments.get_mut(&id) {
            segment.raw = Some(done);
        }
    }

    /// Nothing here can unpack a segment. One can be damaged in a way that looks like
    /// this, and the engine does without it. Several in a row tell what the stream is.
    fn misread(&mut self, track: Track, from: Resource, trouble: &Trouble, out: &mut Outbox) {
        if *trouble == Trouble::Damaged || !self.wonder(track, from) {
            return;
        }
        let most = if self.read[index(track)] { STRANGE } else { 1 };
        if self.unknown[index(track)].len() > most {
            self.decline("a format of its media", out);
        }
    }

    /// Remember what nobody here can read. False if that is no news.
    fn wonder(&mut self, track: Track, from: Resource) -> bool {
        let unknown = &mut self.unknown[index(track)];
        let news = !unknown.contains(&from);
        if news {
            unknown.push(from);
        }
        news
    }

    /// Learn from a setup whether a stream with one track has pictures. They can begin
    /// later than the sound.
    fn learn(&mut self, track: Track, setup: &Setup) {
        let first = !std::mem::replace(&mut self.read[index(track)], true);
        let radio = !setup.has(Lane::Picture);
        if track == Track::Video && self.audio.is_empty() && (first || !radio) {
            self.news |= radio != self.radio;
            self.radio = radio;
        }
    }

    /// What opens a segment that does not bring its own setup, if that is here. When it
    /// could not be loaded, another one took its place.
    fn opening(&self, segment: &Segment) -> Option<&Opening> {
        let later = self.latest[index(segment.spot.track)];
        let mut all = [segment.spot.setup?].into_iter().chain(later);
        all.find_map(|setup| self.setups.get(&setup))
    }

    /// What a segment of a transport stream can need of those before it.
    fn past(&self, segment: &Segment) -> Past {
        let past = self.earlier.find(segment.spot);
        let past = past.or_else(|| match self.opening(segment)? {
            Opening::Header(past) => Some(past),
            Opening::Setup(_) => None,
        });
        past.cloned().unwrap_or_default()
    }

    /// What decodes a segment, if that is here.
    fn setup<'a>(&'a self, segment: &'a Segment) -> Option<&'a Setup> {
        let own = segment.own();
        own.or_else(|| match self.opening(segment)? {
            Opening::Setup(setup) => Some(setup),
            Opening::Header(_) => None,
        })
    }

    /// Tell the engine about a segment, once all of it is here and its setup as well.
    fn report(&mut self, id: RequestId, now: Duration, out: &mut Outbox) {
        let Some(segment) = self.segments.get(&id) else {
            return;
        };
        let (Some(whole), Some(setup)) = (&segment.whole, self.setup(segment)) else {
            return;
        };
        let (bytes, took) = (whole.size, whole.took);
        let Some(samples) = setup.header.samples(&whole.bytes) else {
            return self.fail(id, Failure::Damaged, now, out);
        };
        let start = setup.start(&whole.bytes, &samples);
        let start = whole.origin.or(start).filter(|_| whole.timed);
        if segment.given.is_some() {
            self.give(id, out);
            self.segments.remove(&id);
            self.settled = true;
        }
        let event = Event::Stored {
            id,
            bytes,
            took,
            start,
        };
        self.say(event, now, out);
    }

    /// Tell the engine of segments whose beginning is here, if the outputs can take that and
    /// more is to come.
    fn begin(&mut self, now: Duration, out: &mut Outbox) {
        let waits = |s: &Segment| s.progressive && !s.started && s.whole.is_none();
        let waiting = self.segments.iter().filter(|(_, segment)| waits(segment));
        let mut waiting: Vec<_> = waiting.map(|(id, _)| *id).collect();
        sort_by_key(&mut waiting, |id| id.get().into());
        for id in waiting {
            if let Some(start) = self.beginning(id) {
                if let Some(segment) = self.segments.get_mut(&id) {
                    segment.started = true;
                }
                self.say(Event::Started { id, start }, now, out);
            }
        }
    }

    /// When a segment starts of which the outputs can take the beginning, as far as that
    /// tells. While it is recorded, it comes in pieces that are whole. Any other comes as a
    /// whole, unless the viewer can need it before that is here.
    fn beginning(&self, id: RequestId) -> Option<Option<Time>> {
        let segment = self.segments.get(&id)?;
        if let Some(parts) = &segment.parts {
            return parts.start().map(Some);
        }
        let pieces = self.downloads.pieces(segment.number);
        let media = if segment.growing {
            pieces
        } else if !self.engine.hurries(id) {
            return None;
        } else if pieces.is_empty() {
            self.downloads.open(segment.number)?.0
        } else {
            pieces
        };
        let setup = self.setup(segment).filter(|_| !media.is_empty())?;
        Some(setup.header.clock().start(media))
    }

    /// Hand over what is here of a segment and new. False if it is damaged.
    fn give(&mut self, id: RequestId, out: &mut Outbox) -> bool {
        let Some(segment) = self.segments.get_mut(&id) else {
            return true;
        };
        let Some(giving) = &mut segment.given else {
            return true;
        };
        if giving.waits && segment.whole.is_none() {
            return true;
        }
        let (track, place, number) = (segment.spot.track, giving.place, segment.number);
        let growing = segment.growing;
        // What is converted once more repeats the parts.
        let had = segment.parts.as_ref().map(|_| giving.before);
        if let Some(coming) = &mut giving.coming {
            let here = match &segment.whole {
                Some(whole) => &whole.bytes,
                None => self.downloads.bytes(number),
            };
            let rest = here.get(giving.done..).unwrap_or_default();
            hand_over(coming, rest, number, &mut self.used, out);
            if here.len() < coming.end {
                return true;
            }
            if !coming.is_over() {
                return false;
            }
            giving.done = coming.end;
            giving.coming = None;
        }
        if let Some(parts) = &mut segment.parts
            && segment.whole.is_none()
        {
            let ready = parts.take();
            if !ready.is_empty() && !std::mem::replace(&mut giving.grows, true) {
                for &lane in self.lanes(track) {
                    let (media, more) = (number, true);
                    out.push(Act::Grows { lane, media, more });
                }
            }
            let mut ready = ready.iter();
            return ready.all(|part| self.hand_out(track, part, place, number, had, out));
        }
        let done = giving.done;
        let media = match &segment.whole {
            Some(whole) if done == 0 => Arc::clone(&whole.bytes),
            // The rest does not keep the beginning in memory.
            Some(whole) => Arc::new(whole.bytes.get(done..).unwrap_or_default().to_vec()),
            None => {
                let pieces = self.downloads.pieces(number);
                Arc::new(pieces.get(done..).unwrap_or_default().to_vec())
            }
        };
        if !media.is_empty() {
            giving.done += media.len();
            let whole = segment.whole.as_ref();
            let own = whole.and_then(|whole| whole.setup.as_ref());
            let mut parts = vec![(own.unwrap_or(&giving.setup).clone(), media)];
            parts.extend(whole.into_iter().flat_map(|whole| whole.more.clone()));
            let mut parts = parts.iter();
            if !parts.all(|part| self.hand_out(track, part, place, number, had, out)) {
                return false;
            }
            self.settled |= growing;
        }
        self.look_ahead(id, out);
        self.complete(id, out);
        true
    }

    /// Tell the outputs that they have all of a segment, if they wait for more of it.
    fn complete(&mut self, id: RequestId, out: &mut Outbox) {
        let segment = self.segments.get_mut(&id);
        if let Some(segment) = segment.filter(|segment| segment.whole.is_some())
            && let Some(giving) = &mut segment.given
            && std::mem::take(&mut giving.grows)
        {
            let (track, media, more) = (segment.spot.track, segment.number, false);
            for &lane in self.lanes(track) {
                out.push(Act::Grows { lane, media, more });
            }
        }
    }

    /// Hand over the beginning of a fragment that is still arriving.
    fn look_ahead(&mut self, id: RequestId, out: &mut Outbox) {
        let lanes = self.segments.get(&id).map(|s| self.lanes(s.spot.track));
        let segment = self.segments.get_mut(&id);
        let segment = segment.filter(|segment| !segment.growing && segment.whole.is_none());
        if let Some(segment) = segment
            && let Some(giving) = &mut segment.given
            && let Some(open) = self.downloads.open(segment.number)
        {
            let lanes = lanes.unwrap_or_default();
            let coming = Coming::read(&giving.setup, open, giving.place, lanes, &mut self.tails);
            giving.coming = coming;
            if let Some(coming) = &mut giving.coming {
                let media = segment.number;
                giving.grows = true;
                for &lane in lanes {
                    let more = true;
                    out.push(Act::Grows { lane, media, more });
                }
                hand_over(coming, open.0, media, &mut self.used, out);
            }
        }
    }

    /// Hand over media of a segment. If it can repeat what the outputs got of the segment
    /// before, `had` tells where they were then.
    fn hand_out(
        &mut self,
        track: Track,
        (setup, media): &(Setup, Arc<Vec<u8>>),
        at: Placement,
        number: u32,
        had: Option<[Option<Tail>; 2]>,
        out: &mut Outbox,
    ) -> bool {
        let Some(samples) = setup.header.samples(media) else {
            return false;
        };
        for &lane in self.lanes(track) {
            let tail = &mut self.tails[place(lane)];
            let is_part = had.is_some_and(|had| had[place(lane)] != *tail);
            let part = tail.as_mut().filter(|_| is_part);
            let rest = part.map(|part| part.rest(lane, setup, &samples, at.shift));
            let samples = rest.as_ref().unwrap_or(&samples);
            let packets = packets(lane, setup, media, samples, at, tail);
            if !packets.is_empty() {
                self.used[place(lane)] = true;
                let media = number;
                out.push(Act::Append {
                    lane,
                    media,
                    packets,
                });
            }
        }
        true
    }

    /// Convert what is here of a transport stream, if the viewer can need it before the rest.
    fn convert(&mut self, id: RequestId, out: &mut Outbox) {
        let Some(segment) = self.segments.get(&id) else {
            return;
        };
        let here = self.downloads.bytes(segment.number);
        let reads = segment.parts.is_some()
            || segment.progressive
                && is_transport_stream(here)
                && self.engine.hurries(id)
                && (segment.spot.setup.is_none() || self.opening(segment).is_some());
        if !reads {
            return;
        }
        let past = segment.parts.is_none().then(|| self.past(segment));
        let Some(segment) = self.segments.get_mut(&id) else {
            return;
        };
        let parts = segment
            .parts
            .get_or_insert_with(|| Parts::new(past.unwrap_or_default()));
        let known = parts.setup().is_some();
        parts.read(here, &mut self.formats, out);
        if let Some(setup) = parts.setup().filter(|_| !known).cloned() {
            let track = segment.spot.track;
            self.learn(track, &setup);
        }
    }

    /// Some bytes of a segment arrived.
    fn grow(&mut self, id: RequestId, now: Duration, out: &mut Outbox) {
        self.convert(id, out);
        if !self.give(id, out)
            && let Some(segment) = self.segments.get(&id)
        {
            let number = segment.number;
            self.downloads.forget(number);
            self.flights.remove(&number);
            out.push(Act::Cancel(number));
            self.fail(id, Failure::Damaged, now, out);
        }
    }

    /// Show the captions of the picture, as far as they are known.
    fn caption(&self, out: &mut Outbox) {
        for (slot, &inside) in self.inside.iter().enumerate() {
            let Some(inside) = inside else { continue };
            let (from, until) = (-Time::MAX, Time::MAX);
            let cues = Some(self.captions.cues(inside));
            out.push(Act::Cues {
                second: slot == 1,
                from,
                until,
                cues,
            });
        }
    }

    fn obey(&mut self, command: Command, now: Duration, out: &mut Outbox) {
        match command {
            Command::Fetch {
                id,
                from,
                purpose,
                patience,
                fresh,
            } => self.fetch(id, from, purpose, patience, fresh, now, out),
            Command::Cancel(id) => self.cancel(id, now, out),
            Command::Inspect(formats) => out.push(Act::Inspect(formats)),
            Command::Announce { video, audio } => {
                let silent = |quality: &Quality| is_sound(&quality.mime);
                if !self.read[0] {
                    self.radio = audio.is_empty() && !video.is_empty() && video.iter().all(silent);
                }
                self.captions.announce(&video);
                (self.video, self.audio) = (video, audio);
                self.news = true;
            }
            Command::Subtitles(list) => {
                self.captions.list(&list);
                self.subtitles = list;
                self.news = true;
            }
            Command::Cues {
                second,
                from,
                until,
                cues,
            } => out.push(Act::Cues {
                second,
                from,
                until,
                cues,
            }),
            Command::Timeline {
                start,
                end,
                live,
                distance,
            } => {
                self.end = (!live).then_some(end);
                out.push(Act::Tell(News::Timeline {
                    start,
                    end,
                    live,
                    distance,
                }));
            }
            Command::Release(until) => {
                self.origins.retain(|origin| origin.span.1 > until);
                out.push(Act::Release(until));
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
                let place = Placement {
                    quality: 0,
                    recording,
                    shift,
                    from,
                    last: self.end.is_some_and(|end| from >= end || span.1 >= end),
                };
                self.append(track, setup, media, place, span, out);
            }
            Command::Flush { to, keep } => {
                self.tails = [None; 2];
                out.push(Act::Flush { to, keep });
                if self.captions.flush() {
                    self.caption(out);
                }
            }
            Command::Replace { track, from } => {
                for &lane in self.lanes(track) {
                    self.tails[place(lane)] = None;
                    out.push(Act::Replace { lane, from });
                }
                if track == Track::Video && self.captions.flush() {
                    self.caption(out);
                }
            }
            Command::Skip(to) => out.push(Act::Skip(to)),
            Command::Run => out.push(Act::Run),
            Command::Hold => out.push(Act::Hold),
            Command::End(track) => {
                let lanes = self.lanes(track).iter();
                lanes.for_each(|lane| out.push(Act::End(*lane)));
            }
            Command::Date(zero) => out.push(Act::Tell(News::Date(zero))),
            Command::Range { start, range } => {
                out.push(Act::Tell(News::Range { start, range }));
            }
            Command::Message(message) => out.push(Act::Tell(News::Message(message))),
            Command::SessionData(data) => out.push(Act::Tell(News::SessionData(data))),
            // Protected media does not play here.
            Command::Licence(_) => (),
            Command::Preview(picture) => {
                let preview = picture.and_then(|picture| self.preview(picture, out));
                out.push(Act::Tell(News::Preview(preview)));
            }
            Command::Status(state) => out.status(match state {
                State::Loading => Status::Loading,
                State::Paused => Status::Paused,
                State::Playing => Status::Playing,
                State::Buffering => Status::Buffering,
                State::Ended => Status::Ended,
                State::Failed => Status::Failed,
            }),
            Command::Fail(error) => {
                let unknown = self.unknown.iter().any(|unknown| !unknown.is_empty());
                if matches!(error, Error::Media(_)) && unknown {
                    return self.decline("a format of its media", out);
                }
                self.over = true;
                out.push(Act::Fail(error));
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "they are the parts of one command"
    )]
    fn fetch(
        &mut self,
        id: RequestId,
        from: Resource,
        purpose: Purpose,
        mut patience: Option<Duration>,
        fresh: bool,
        now: Duration,
        out: &mut Outbox,
    ) {
        let mut plan = Plan {
            range: from.range,
            ..Plan::default()
        };
        let mut fetch = Fetch {
            id: 0,
            address: String::new(),
            range: from.range,
            header: false,
            reason: Reason::Media,
            fresh,
            anonymous: false,
            patience: None,
            headers: Vec::new(),
            note: Note::default(),
        };
        let address = || from.path.clone();
        let smooth = || smooth::is_fragment(&from.path).then(address);
        let mut segment = None;
        fetch.note = self.note(&purpose);
        let load = match purpose {
            Purpose::Manifest | Purpose::Playlist => {
                (fetch.reason, fetch.fresh) = (Reason::Manifest, true);
                plan.limit = MANIFEST;
                Some(Load::Manifest(address()))
            }
            Purpose::Clock { header } => {
                (fetch.reason, fetch.fresh, fetch.anonymous) = (Reason::Service, true, true);
                (fetch.header, plan.header, plan.limit) = (header, header, SERVICE);
                Some(if header {
                    Load::Date(address())
                } else {
                    Load::Plain(address())
                })
            }
            Purpose::Steering => {
                (fetch.reason, fetch.fresh, fetch.anonymous) = (Reason::Service, true, true);
                patience = patience.or(Some(PATIENCE));
                plan.limit = SERVICE;
                Some(Load::Plain(address()))
            }
            Purpose::Index => {
                fetch.reason = Reason::Manifest;
                plan.limit = MANIFEST;
                Some(Load::Plain(address()))
            }
            Purpose::Text => {
                fetch.reason = Reason::Text;
                (plan.limit, plan.empty) = (TEXT, true);
                Some(Load::Plain(address()))
            }
            Purpose::Key => {
                (fetch.reason, fetch.fresh) = (Reason::Key, true);
                plan.limit = KEY;
                Some(Load::Key)
            }
            Purpose::Preview => {
                fetch.reason = Reason::Preview;
                plan.limit = PREVIEW;
                Some(Load::Picture(smooth()))
            }
            Purpose::Setup { track, lock, .. } => {
                fetch.fresh |= self.distrust;
                plan.limit = DOWNLOAD_LIMIT;
                plan.lock = lock.and_then(|lock| Some((*self.keys.get(&lock.key)?, lock.iv)));
                self.latest[index(track)] = Some(id);
                Some(Load::Setup(track, from.clone()))
            }
            Purpose::Segment {
                track,
                quality,
                setup,
                recording,
                number,
                lock,
                growing,
                ..
            } => {
                fetch.fresh |= self.distrust;
                let smooth = smooth();
                let progressive = lock.is_none() && smooth.is_none();
                // Without a setup it can only be a transport stream, which has no fragments.
                let pieces = progressive && setup.is_some();
                plan.limit = DOWNLOAD_LIMIT;
                plan.lock = lock.and_then(|lock| Some((*self.keys.get(&lock.key)?, lock.iv)));
                (plan.pieces, plan.growing) = (pieces, pieces && growing);
                if track == Track::Video {
                    self.captions.expect(id.get(), quality);
                }
                segment = Some(Segment {
                    number: 0,
                    spot: Spot {
                        track,
                        quality,
                        setup,
                        recording,
                        number,
                    },
                    smooth,
                    from: from.clone(),
                    progressive,
                    growing,
                    started: false,
                    parts: None,
                    raw: None,
                    whole: None,
                    given: None,
                });
                None
            }
        };
        self.loads.extend(load.map(|load| (id, load)));
        fetch.id = out.number();
        if let Some(mut segment) = segment {
            segment.number = fetch.id;
            self.segments.insert(id, segment);
        }
        if let Some(bytes) = smooth::embedded(&from.path) {
            self.embedded.push_back((id, bytes));
            return;
        }
        // What only the rewriting needs is not for the server.
        let path = from.path.split_once('#').map_or(&from.path[..], |(p, _)| p);
        path.clone_into(&mut fetch.address);
        fetch.patience = patience;
        self.flights.insert(fetch.id, id);
        self.downloads.begin(fetch.id, plan, now);
        if self.segments.contains_key(&id) && !fetch.fresh {
            let missing = self.downloads.resume(fetch.id, &from, now);
            fetch.range = missing.or(fetch.range);
        }
        out.push(Act::Fetch(fetch));
    }

    /// What a delivery network may know about a download.
    fn note(&self, purpose: &Purpose) -> Note {
        let object = match purpose {
            Purpose::Manifest | Purpose::Playlist | Purpose::Index => Object::Manifest,
            Purpose::Setup { .. } => Object::Setup,
            Purpose::Text => Object::Text,
            Purpose::Key => Object::Key,
            Purpose::Segment { track, .. } => match track {
                Track::Audio => Object::Audio,
                Track::Video if self.radio => Object::Audio,
                Track::Video if self.audio.is_empty() => Object::Both,
                Track::Video => Object::Video,
            },
            Purpose::Preview | Purpose::Steering | Purpose::Clock { .. } => Object::Other,
        };
        let mut note = Note {
            object,
            ..Note::default()
        };
        if let Purpose::Segment {
            track,
            quality,
            length,
            ..
        } = purpose
        {
            let list = match track {
                Track::Video => &self.video,
                Track::Audio => &self.audio,
            };
            note.bitrate = list.get(*quality).map(|quality| quality.bandwidth);
            note.top = list.iter().map(|quality| quality.bandwidth).max();
            note.length = Some(*length);
        }
        note
    }

    fn cancel(&mut self, id: RequestId, now: Duration, out: &mut Outbox) {
        let flight = self.flights.iter().find(|(_, flight)| **flight == id);
        if let Some(number) = flight.map(|(number, _)| *number) {
            self.flights.remove(&number);
            if self.downloads.cancel(number, now) {
                out.push(Act::Cancel(number));
            }
        }
        self.loads.remove(&id);
        self.drop_segment(id, out);
        self.keys.remove(&id);
        self.setups.remove(&id);
        self.pictures.remove(&id);
        self.captions.forget(id.get());
    }

    fn append(
        &mut self,
        track: Track,
        setup: Option<RequestId>,
        media: RequestId,
        mut place: Placement,
        span: (Time, Time),
        out: &mut Outbox,
    ) {
        let Some(segment) = self.segments.get_mut(&media) else {
            return;
        };
        place.quality = segment.spot.quality;
        if segment.whole.as_ref().is_some_and(|whole| !whole.timed) {
            let [_, sound] = &mut self.tails;
            place.shift = Tail::follow(sound.as_mut(), place.recording, span.0);
        }
        let own = segment.own().cloned();
        let setup = setup.filter(|_| own.is_none());
        let known = setup.and_then(|setup| match self.setups.get(&setup)? {
            Opening::Setup(setup) => Some(setup.clone()),
            Opening::Header(_) => None,
        });
        let Some(known) = own.or(known) else {
            return;
        };
        let given = Given {
            setup: setup.map(RequestId::get),
            recording: place.recording,
            shift: place.shift,
            span,
        };
        segment.given = Some(Giving {
            setup: known,
            place,
            until: span.1,
            waits: place.last && place.from > span.0,
            done: 0,
            coming: None,
            grows: false,
            before: self.tails,
        });
        self.origins.push_back(Origin {
            track,
            span,
            from: segment.from.clone(),
        });
        if self.origins.len() > SOURCES {
            self.origins.pop_front();
        }
        let (quality, whole) = (segment.spot.quality, segment.whole.is_some());
        if self.chosen[index(track)].replace(quality) != Some(quality) {
            self.tell_offer(out);
            let (lane, choice) = (self.named(track), quality);
            out.push(Act::Tell(News::Chosen { lane, choice }));
        }
        self.give(media, out);
        if whole {
            self.segments.remove(&media);
            self.settled = true;
        }
        if self.captions.give(media.get(), given) {
            self.caption(out);
        }
    }

    fn tell_offer(&mut self, out: &mut Outbox) {
        if !std::mem::take(&mut self.news) {
            return;
        }
        let (video, audio) = (self.video.clone(), self.audio.clone());
        let (pictures, sounds) = if self.radio {
            (Vec::new(), video)
        } else {
            (video, audio)
        };
        out.push(Act::Tell(News::Offer(Offer {
            pictures,
            sounds,
            subtitles: self.subtitles.clone(),
            two_subtitles: true,
            missing: Vec::new(),
        })));
    }

    /// Bring media with a picture for the timeline into the form of streamed MP4.
    fn unpack_picture(&mut self, media: RequestId, setup: Option<RequestId>) -> Option<()> {
        let bytes = self.pictures.get(&media)?;
        if is_transport_stream(bytes) {
            let header = setup.and_then(|setup| read_past(self.pictures.get(&setup)?));
            let past = header.unwrap_or_default();
            let unpacked = unpack(bytes.to_vec(), None, &past).ok()?;
            self.pictures.insert(media, Arc::new(unpacked.bytes));
        }
        Some(())
    }

    /// A picture for the timeline, from media that is here.
    fn preview(&mut self, Picture { media, view }: Picture, out: &mut Outbox) -> Option<Preview> {
        if let View::Frame { setup, .. } = view {
            self.unpack_picture(media, setup)?;
        }
        let bytes = self.pictures.get(&media)?;
        match view {
            View::Cell {
                column,
                row,
                columns,
                rows,
            } => Some(Preview::Cell {
                image: Piece {
                    whole: Arc::clone(bytes),
                    offset: 0,
                    size: bytes.len(),
                },
                column,
                row,
                columns,
                rows,
            }),
            View::Frame { setup, at } => {
                let setup = setup.and_then(|setup| self.pictures.get(&setup));
                let setup = setup.filter(|setup| !is_transport_stream(setup));
                let header = Header::read(setup.unwrap_or(bytes));
                let header = header.filter(|header| !header.is_protected())?;
                let setup = self.formats.setup(header, out);
                unpack::view(&setup, bytes, at).map(Preview::Frames)
            }
        }
    }
}

impl Feed for Stream {
    fn handle(&mut self, input: Input<'_>, now: Duration, out: &mut Outbox) {
        if self.over {
            return;
        }
        match input {
            Input::Play => self.say(Event::Play, now, out),
            Input::Pause => self.say(Event::Pause, now, out),
            Input::Seek { to, held } => {
                let held = &self.held(held);
                self.say(Event::Seek { to, held }, now, out);
            }
            Input::Position(at) => self.say(Event::Position(at), now, out),
            Input::Starved { next } => self.say(Event::Starved { next }, now, out),
            Input::Rate(rate) => self.say(Event::Rate(rate), now, out),
            Input::Reserve(reserve) => return self.engine.set_reserve(reserve + FRAME),
            Input::Select { lane, choice } => {
                let track = [Track::Video, Track::Audio].into_iter();
                let mut track = track.filter(|track| self.named(*track) == lane);
                if let Some(track) = track.next() {
                    let quality = choice;
                    self.say(Event::Select { track, quality }, now, out);
                }
            }
            Input::Subtitle { choice, delay } | Input::SecondSubtitle { choice, delay } => {
                let second = matches!(input, Input::SecondSubtitle { .. });
                self.inside[usize::from(second)] =
                    choice.and_then(|i| self.subtitles.get(i)?.inside);
                let track = choice;
                let event = if second {
                    Event::SecondSubtitle { track, delay }
                } else {
                    Event::Subtitle { track, delay }
                };
                self.say(event, now, out);
                self.caption(out);
            }
            Input::Preview(at) => self.say(Event::Preview(at), now, out),
            Input::Thumbnail(at) => self.say(Event::Preview(Some(at)), now, out),
            Input::Prefer(preferences) => self.say(Event::Prefer(preferences), now, out),
            Input::Inspected(answers) => self.say(Event::Inspected(answers), now, out),
            Input::Responded { id, response } => {
                self.nearby |= response.nearby;
                if let Some(asked) = self.downloads.asked(id) {
                    let alone = self.downloads.coming().is_none();
                    self.flow.answer(asked, alone, now);
                }
                if let Err(failure) = self.downloads.responded(id, &response, now) {
                    self.give_up(id, failure, now, out);
                } else if let Some(size) = self.downloads.total(id)
                    && let Some(id) = self.flights.get(&id)
                {
                    self.engine.weigh(*id, size);
                }
            }
            Input::Received { id, bytes } => match self.downloads.received(id, bytes, now) {
                Ok(()) => {
                    self.flow.arrive(bytes.len(), now);
                    if let Some(&id) = self.flights.get(&id) {
                        self.grow(id, now, out);
                    }
                }
                Err(failure) => self.give_up(id, failure, now, out),
            },
            Input::Finished(id) => self.finished(id, now, out),
            Input::Broke { id, cause } => {
                self.flow.lose();
                let failure = self.downloads.broke(id, cause, now);
                if let (Some(id), Some(failure)) = (self.flights.remove(&id), failure) {
                    self.fail(id, failure, now, out);
                }
            }
            Input::Tick => match self.opening.take() {
                Some((address, date)) => {
                    let address = &address;
                    self.say(Event::Open { address, date }, now, out);
                }
                None => self.say(Event::Tick, now, out),
            },
        }
        self.begin(now, out);
        for report in self.downloads.reports(now) {
            if let Some(&id) = self.flights.get(&report.id) {
                let Report {
                    bytes, total, took, ..
                } = report;
                let event = Event::Progress {
                    id,
                    bytes,
                    total,
                    took,
                };
                self.say(event, now, out);
            }
        }
        while let Some((id, bytes)) = self.embedded.pop_front() {
            let done = Done {
                bytes,
                took: Took::default(),
                address: String::new(),
                date: None,
            };
            // It may have been cancelled in the meantime.
            if (self.loads.contains_key(&id) || self.segments.contains_key(&id))
                && let Err(failure) = self.take(id, done, now, out)
            {
                self.fail(id, failure, now, out);
            }
        }
        self.tell_offer(out);
    }

    fn deadline(&self) -> Option<Duration> {
        if self.over {
            return None;
        }
        if self.opening.is_some() {
            return Some(Duration::ZERO);
        }
        let engine = self.engine.deadline();
        engine.into_iter().chain(self.downloads.due()).min()
    }

    fn speed(&self) -> f64 {
        self.engine.throughput().unwrap_or(0) as f64
    }
}

/// Give the outputs what is here of a fragment.
fn hand_over(coming: &mut Coming, here: &[u8], media: u32, used: &mut [bool; 2], out: &mut Outbox) {
    for (lane, packets) in coming.take(here) {
        used[place(lane)] = true;
        out.push(Act::Append {
            lane,
            media,
            packets,
        });
    }
}

fn size(bytes: usize) -> u32 {
    u32::try_from(bytes).unwrap_or(u32::MAX)
}
