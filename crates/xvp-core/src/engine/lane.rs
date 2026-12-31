//! One track on its way to the output, segment by segment.

use super::{
    Attempt, Command, Error, Failure, Haste, Held, Lock, Outbox, Preferences, Progress, Purpose,
    Quality, RequestId, START, Tempo, Track,
    clock::{self, Clock},
    list::{HOLE, Item, Locked, Place, ROUNDING, Rendition, order},
    routes::{Routes, SILENCE},
    service::Punctuality,
};
use crate::{
    adaptive::{Resource, Rung, Throughput, dash, dimensions, ladder, preferred_audio_track},
    order::sort_by_key,
    time::Time,
};
use std::time::Duration;

/// Keep this much media ahead of the playhead, and more for who watches faster.
const GOAL: Time = Time::from_millis(16_000);
/// Never ask for more with this much media ahead.
const MOST: Time = Time::from_millis(32_000);
/// Load this much even if there is no memory for it. With less, the viewer would notice
/// every hiccup of the network.
const LEAST: Time = Time::from_millis(5_000);
/// Do not move up in quality with less than this in hand.
const UPGRADE: Time = Time::from_millis(4_000);
/// Do not move down in quality while more than this is in hand.
const COMFORT: Time = Time::from_millis(8_000);
/// Judge a running download only after this long.
const JUDGE: Duration = Duration::from_millis(500);
/// A segment should arrive at least this long before the output runs dry.
const MARGIN: Time = Time::from_millis(1_000);
/// How long the viewer may wait for one segment while the clock is held.
const PATIENCE: Time = Time::from_millis(4_000);
/// Leave a quality alone for this long when its playlist cannot be read.
const SHUT: Duration = Duration::from_secs(5);
/// Leave a quality alone for this long when it lacks a segment.
const LACKING: Duration = Duration::from_secs(60);
/// A live server can list a segment before it has it. Ask this often.
const MISSES: u32 = 3;
/// The same while nobody knows whether the clock that tells of it is right.
const DOUBTFUL_MISSES: u32 = 12;
/// Where nothing is in hand, as after a seek, what the clock needs to begin should take no
/// longer than this. What follows can have a better quality.
const SOON: Time = Time::from_millis(1_000);
/// Wait this long there for the list of a quality that comes sooner.
const LISTED: Duration = Duration::from_millis(500);
/// Give up when a live service lacks more segments than this in a row.
const HOLES: u32 = 3;

/// The longest hole that no output minds where playback starts. Sound and picture
/// rarely begin together.
pub const BLINK: Time = Time::from_millis(25);
/// An output that stops with this much ahead of it has lost something.
const SURE: Time = Time::from_millis(500);
/// A server that has answered before and says nothing for this long has lost the request. Slow
/// ones get more, as many times what an answer took so far. The second request may take as long
/// as the host allows, because it can also be a server that needs its time.
const QUIET: Duration = Duration::from_millis(2_500);
const PATIENT: f64 = 10.;
/// How many segments without headers to remember.
const BARREN: usize = 64;
/// How many decoder setups the host keeps for one track.
const SETUPS: usize = 32;
/// The same for keys. A service that changes them does not go back.
const KEYS: usize = 8;

/// One thing to download for a segment.
pub(super) struct Need {
    resource: Resource,
    attempt: Attempt,
    stored: Option<RequestId>,
    /// Another track can need the same download, so this one never cancels it.
    shared: bool,
}

impl Need {
    pub fn new(resource: Resource, now: Duration) -> Self {
        Self {
            resource,
            attempt: Attempt::new(now),
            stored: None,
            shared: false,
        }
    }

    pub fn fetch(&mut self, purpose: Purpose, patience: Option<Duration>, out: &mut Outbox) {
        self.shared = false;
        let from = self.resource.clone();
        out.fetch(&mut self.attempt, from, purpose, patience);
    }

    pub fn awaits(&self, id: RequestId) -> bool {
        self.attempt.flight == Some(id)
    }

    /// Something arrived. True if this was it.
    pub fn came(&mut self, id: RequestId) -> bool {
        let mine = self.awaits(id);
        if mine {
            self.attempt.flight = None;
            self.stored = Some(id);
        }
        mine
    }

    fn due(&self) -> Option<Duration> {
        self.attempt.due().filter(|_| self.stored.is_none())
    }
}

/// How long to wait for a server that has always answered. None if it never has.
fn quiet(throughput: &Throughput) -> Option<Duration> {
    throughput.rate()?;
    let usual = Duration::from_secs_f64(throughput.usual_wait() * PATIENT);
    Some(usual.clamp(QUIET, SILENCE))
}

/// The next segment on its way, together with the setup that it needs.
struct Work {
    item: Item,
    /// Where it comes from. The quality can have moved on since.
    route: usize,
    /// What opens the two. Nothing locked is asked for before its key is here.
    keys: Vec<Need>,
    setup: Option<Need>,
    media: Need,
    start: Option<Time>,
    /// Its beginning is here, and the output can take it from there.
    started: bool,
    /// The output takes it.
    given: bool,
    /// Its setup is another segment, because it lacks headers.
    headless: bool,
    /// Whether it was asked for as soon as it was listed.
    prompt: bool,
}

impl Work {
    fn needs(&mut self) -> impl Iterator<Item = &mut Need> {
        let keys = self.keys.iter_mut();
        keys.chain(&mut self.setup).chain([&mut self.media])
    }

    /// When to ask for something.
    fn due(&self) -> Option<Duration> {
        if let Some(at) = self.keys.iter().filter_map(Need::due).min() {
            return Some(at);
        }
        let setup = self.setup.as_ref().and_then(Need::due);
        let open = self.keys.iter().all(|key| key.stored.is_some());
        setup
            .into_iter()
            .chain(self.media.due())
            .min()
            .filter(|_| open)
    }

    /// How to open an object, once the host has the key.
    fn lock(&self, locked: Option<&Locked>) -> Option<Lock> {
        let Locked { key, iv } = locked?;
        let need = self.keys.iter().find(|need| need.resource == *key)?;
        Some(Lock {
            key: need.stored?,
            iv: *iv,
        })
    }

    /// Whether the output could take it now.
    fn is_ready(&self) -> bool {
        let setup = self.setup.as_ref();
        let here = self.media.stored.is_some() || self.started;
        here && !self.given && setup.is_none_or(|setup| setup.stored.is_some())
    }
}

/// The shift of media that is listed at a time, once the turns of its clock are counted.
fn turned(shift: Time, listed: Time, begins: Option<Time>) -> Time {
    let late = begins.map_or(Time::ZERO, |start| listed - (start + shift));
    shift + clock::turns(late)
}

/// What lists the segments of a quality, on its way.
struct Reading {
    quality: usize,
    /// The part of the quality, the file and the reader of an index inside it.
    index: Option<(usize, String, dash::IndexReader)>,
    attempt: Attempt,
    /// Whether the request asked for more than the plain list.
    more: bool,
}

/// A setup that the host has.
struct Setup {
    quality: usize,
    part: Time,
    resource: Resource,
    id: RequestId,
}

/// The last segment that the output took since the last seek.
#[derive(Clone, Copy)]
struct Last {
    recording: u64,
    number: u64,
    part: bool,
}

pub(super) struct Lane {
    pub track: Track,
    /// How fast the viewer watches.
    pub tempo: Tempo,
    /// There is no memory for more than this ahead of the playhead.
    pub room: Time,
    /// Whether the host lets the clock run with the beginning of a segment.
    pub early: bool,
    /// How much later than the clock says a live service has its segments, where nothing
    /// but the clock tells which of them exist.
    pub late: Option<Time>,
    /// Whether the output has all of it.
    pub ended: bool,
    /// Whether this is or was a live stream, whose lists move.
    live: bool,
    /// Pictures are in the order of their cost.
    renditions: Vec<Rendition>,
    /// What the engine chooses from by itself, the cheapest first.
    ladder: Vec<usize>,
    /// What the viewer chose.
    pinned: Option<usize>,
    /// When each quality may be chosen.
    open_at: Vec<Duration>,
    setups: Vec<Setup>,
    /// Segments without headers for others.
    barren: Vec<Resource>,
    keys: Vec<(Resource, RequestId)>,
    /// How much more the indexes inside files may ask for.
    budget: dash::IndexBudget,
    quality: usize,
    next: Place,
    /// The output has everything before this.
    edge: Time,
    last: Option<Last>,
    /// What the output still has from before the last seek.
    held: Vec<(Time, Time)>,
    /// Bits per second of the last segment whose size is known.
    weight: u64,
    /// The position of a seek that no segment has covered yet.
    landing: Option<Time>,
    /// The quality left to show the seek sooner.
    return_to: Option<usize>,
    /// The oldest segment that was listed at that seek.
    oldest_then: Option<u64>,
    /// The recording of the first segment since the last seek.
    first: Option<u64>,
    /// Nothing before this recording counts, or before this time.
    floor: (u64, Option<Time>),
    /// How many segments in a row were listed but could not be had.
    misfits: u32,
    /// How many qualities were left because their lists could not be had.
    passed: usize,
    /// What was wrong with the last segment that could not be had.
    fault: Option<Error>,
    /// What the output lacks between the media that it has.
    holes: Vec<(Time, Time)>,
    work: Option<Work>,
    /// The list of the current quality, and that of one other at most. A slow one
    /// must not hold up the other.
    reading: Vec<Reading>,
    /// Where the next segment waited for the list of another quality, and until when
    /// it still does.
    wait: Option<(Time, Option<Duration>)>,
    /// The position and quality last given up on.
    yielded: Option<(Time, usize)>,
    /// How often the next segment was missing.
    pub misses: u32,
    /// Whether everything that is listed was asked for.
    waits: bool,
    punctuality: Punctuality,
}

impl Lane {
    pub fn new(
        track: Track,
        renditions: Vec<Rendition>,
        preferences: &Preferences,
        tempo: Tempo,
        throughput: &Throughput,
    ) -> Self {
        let mut lane = Self {
            track,
            tempo,
            room: Time::MAX,
            early: false,
            late: None,
            ladder: Vec::new(),
            pinned: None,
            ended: false,
            live: renditions.iter().any(Rendition::is_live),
            open_at: vec![Duration::ZERO; renditions.len()],
            setups: Vec::new(),
            barren: Vec::new(),
            keys: Vec::new(),
            budget: dash::IndexBudget::default(),
            renditions,
            quality: 0,
            next: Place {
                part: 0,
                segment: 0,
            },
            edge: Time::ZERO,
            last: None,
            held: Vec::new(),
            weight: 0,
            landing: None,
            return_to: None,
            oldest_then: None,
            first: None,
            floor: (0, None),
            misfits: 0,
            passed: 0,
            fault: None,
            holes: Vec::new(),
            work: None,
            reading: Vec::new(),
            wait: None,
            yielded: None,
            misses: 0,
            waits: false,
            punctuality: Punctuality::default(),
        };
        lane.prefer(preferences);
        let best = lane.affordable(&lane.ladder, throughput);
        let first = best.map(|best| lane.soonest(&lane.ladder, best, throughput));
        lane.quality = first.unwrap_or(0);
        lane
    }

    /// Whether this is or was a live stream, as far as its lists are here.
    pub fn is_live(&self) -> bool {
        self.live
    }

    /// Begin with the cheapest quality after all.
    pub fn start_low(&mut self) {
        self.quality = self.allowed().first().copied().unwrap_or(0);
    }

    /// Settle what the engine may choose from. The speed of a connection must
    /// never change the language.
    pub fn prefer(&mut self, preferences: &Preferences) {
        let qualities = self.renditions.iter().map(|r| &r.quality);
        self.ladder = match self.track {
            Track::Video => climb(qualities, preferences),
            Track::Audio => {
                let options = qualities.map(|q| (q.language.as_str(), q.description));
                let (language, description) = (&preferences.language, preferences.description);
                vec![preferred_audio_track(options, language, description)]
            }
        };
    }

    /// Take the choice of the viewer. True if what is loaded has to go. Without a
    /// choice any picture is fine, but the sound can be in another language.
    pub fn pin(&mut self, quality: Option<usize>) -> bool {
        self.pinned = quality.filter(|&at| at < self.renditions.len());
        match self.pinned {
            Some(at) => at != self.quality,
            None => self.track == Track::Audio && !self.ladder.contains(&self.quality),
        }
    }

    /// What the viewer leaves to choose from, the cheapest first.
    fn allowed(&self) -> &[usize] {
        match &self.pinned {
            Some(quality) => std::slice::from_ref(quality),
            None => &self.ladder,
        }
    }

    /// What may be loaded now, the cheapest first.
    fn choices(&self, now: Duration) -> Vec<usize> {
        let open = |at: &usize| self.open_at[*at] <= now;
        self.allowed().iter().copied().filter(open).collect()
    }

    /// What this lane can choose from at the moment.
    #[cfg(any(test, feature = "lab"))]
    pub fn chooses_from(&self, now: Duration) -> Vec<usize> {
        self.choices(now)
    }

    fn rate(&self, quality: usize) -> u64 {
        self.renditions[quality].quality.bandwidth
    }

    /// The best of these for a connection.
    fn affordable(&self, choices: &[usize], throughput: &Throughput) -> Option<usize> {
        let rates = choices.iter().map(|&at| self.tempo.costs(self.rate(at)));
        let length = self.tempo.lasts(self.length());
        let best = throughput.select_segments(rates, length);
        choices.get(best).copied()
    }

    /// How much media the next segment has, if it is known.
    fn length(&self) -> Time {
        let current = self.current();
        let length = current.end_of(self.next).zip(current.start_of(self.next));
        length.map_or(Time::MAX, |(end, start)| end - start)
    }

    pub fn qualities(&self) -> Vec<Quality> {
        self.renditions.iter().map(|r| r.quality.clone()).collect()
    }

    pub fn current(&self) -> &Rendition {
        &self.renditions[self.quality]
    }

    pub fn current_mut(&mut self) -> &mut Rendition {
        &mut self.renditions[self.quality]
    }

    /// Which quality is current.
    pub fn quality(&self) -> usize {
        self.quality
    }

    pub fn renditions(&self) -> &[Rendition] {
        &self.renditions
    }

    /// Whether the output kept media in a stretch over the last seek.
    pub fn has_kept(&self, (from, until): (Time, Time)) -> bool {
        self.held.iter().any(|held| held.0 < until && from < held.1)
    }

    /// Whether the output should have media at a position and well after it.
    pub fn counts_on(&self, position: Time) -> bool {
        self.edge > position + SURE
    }

    /// How long nobody would notice that nothing arrives. The clock needs so much to go on
    /// running, or to begin.
    pub fn slack(&self, position: Time, wanted: bool, running: bool, least: Time) -> Time {
        let ahead = self.edge - position;
        // A viewer who pauses can wait, but not one who has yet to see a picture.
        if self.ended || (!wanted && ahead >= START) {
            return Time::MAX;
        }
        // Whoever looks at a picture that stands still notices, unless it waits for another
        // lane only.
        if !wanted || ahead < least {
            return Time::ZERO;
        }
        let rest = if running { least } else { Time::ZERO };
        self.tempo.lasts(ahead - rest)
    }

    /// When this lane wants to do something.
    pub fn due(&self) -> Option<Duration> {
        let work = self.work.as_ref().and_then(Work::due);
        let lists = self.reading.iter().filter_map(|r| r.attempt.due()).min();
        let again = self.reload_at().filter(|_| !self.reads(self.quality));
        let wait = self.wait.and_then(|(_, until)| until);
        let all = [work, lists, again, wait];
        all.into_iter().flatten().min()
    }

    /// The viewer does something, so ask again for what nobody asked for any more.
    pub fn wake(&mut self, now: Duration) {
        let needs = self.work.iter_mut().flat_map(Work::needs);
        let lists = self.reading.iter_mut().map(|reading| &mut reading.attempt);
        let all = needs.map(|need| &mut need.attempt).chain(lists);
        all.for_each(|attempt| attempt.wake(now));
    }

    /// Whether the list of a quality is on its way.
    fn reads(&self, quality: usize) -> bool {
        self.reading
            .iter()
            .any(|reading| reading.quality == quality)
    }

    /// When a list was asked for that is on its way.
    pub fn asked(&self, id: RequestId) -> Option<Duration> {
        let mut attempts = self.reading.iter().map(|reading| &reading.attempt);
        let mine = attempts.find(|attempt| attempt.flight == Some(id));
        mine.map(|attempt| attempt.asked)
    }

    /// Whether the list of any other quality is.
    fn reads_other(&self) -> bool {
        let other = |reading: &Reading| reading.quality != self.quality;
        self.reading.iter().any(other)
    }

    /// When to read the current playlist again.
    fn reload_at(&self) -> Option<Duration> {
        let current = self.current();
        let due = current.due()?;
        // A server that waits for news before it answers paces this itself.
        let paced = current.playlist()?.paced();
        let dry = !current.has(self.next) && self.work.is_none();
        Some(paced.filter(|_| dry).unwrap_or(due))
    }

    /// Whether the output has this much, or all there is.
    pub fn holds(&self, position: Time, least: Time) -> bool {
        self.ended || self.edge - position >= least
    }

    /// The first picture after a seek still shares the connection with sound.
    pub fn fetching_picture(&self) -> bool {
        !self.live
            && self.track == Track::Video
            && self.landing.is_some_and(|to| to > Time::ZERO)
            && self
                .work
                .as_ref()
                .is_some_and(|work| work.media.attempt.flight.is_some())
    }

    pub fn sound_in_hand(&self, position: Time) -> bool {
        let ahead = self.edge - position;
        self.track == Track::Audio
            && self.work.is_none()
            && ahead.min(self.tempo.lasts(ahead)) >= START
    }

    /// Whether this segment is on its way, with little in front of it.
    pub fn hurries(&self, id: RequestId, position: Time) -> bool {
        let loads = |work: &Work| work.media.awaits(id);
        self.work.as_ref().is_some_and(loads) && self.tempo.lasts(self.edge - position) < START
    }

    /// Whether it had to do without something since it last had media.
    pub fn is_lacking(&self) -> bool {
        self.misfits > 0 || self.floor.1.is_some()
    }

    /// How much the output has, if more can follow.
    pub fn ready(&self, position: Time) -> Option<Time> {
        (!self.ended).then(|| self.edge - position)
    }

    /// The segment with this number has so many bytes.
    pub fn weigh(&mut self, id: RequestId, bytes: u64) {
        if let Some(work) = &self.work
            && work.media.awaits(id)
        {
            let seconds = work.item.segment.duration.as_seconds();
            self.weight = (bytes as f64 * 8. / seconds) as u64;
        }
    }

    /// Bits per second of what it loads now, as the service says it or as it is.
    pub fn bandwidth(&self) -> u64 {
        self.rate(self.quality).max(self.weight)
    }

    /// Whether there is no memory for more than this ahead of the playhead.
    fn fills_room(&self, ahead: Time) -> bool {
        ahead >= self.room && self.tempo.lasts(ahead) >= LEAST
    }

    /// How long the next segment may take.
    pub fn spare(&self, position: Time, running: bool, throughput: &Throughput) -> Time {
        let until = |end: Time| self.tempo.lasts(end - position) - MARGIN;
        if running {
            return until(self.edge);
        }
        if !throughput.is_expected() {
            return PATIENCE;
        }
        // The connection can have become slower since another stream measured it. But if the
        // clock runs with the beginning of a segment already, it only needs the rest in time.
        let runs = self.work.as_ref().filter(|work| self.early && work.given);
        let end = runs.map(|work| work.item.segment.start + work.item.segment.duration);
        end.map_or(SOON, |end| until(end).max(SOON))
    }

    /// The setup for a segment, once the host has it.
    fn setup(&self, quality: usize, item: &Item) -> Option<RequestId> {
        let wanted = item.setup.as_ref()?;
        let known = self.setups.iter().find(|known| {
            (known.quality, known.part) == (quality, item.part) && known.resource == *wanted
        });
        known.map(|known| known.id)
    }

    /// Whether media that was loaded stays where it is, whatever comes before it.
    pub fn is_steady(&self) -> bool {
        // Captions inside the picture have to be read again.
        let captions = |r: &Rendition| r.quality.captions.is_some();
        !self.live && self.current().is_steady() && !self.renditions.iter().any(captions)
    }

    /// One adjacent video request can start while the current append finishes.
    /// The output must still wait for the ordinary request before using the answer.
    pub fn successor(&self, id: RequestId, position: Time) -> Option<String> {
        let work = self.work.as_ref()?;
        if self.track != Track::Video
            || !work.given
            || !work.media.awaits(id)
            || self.live
            || self.current().quality.captions.is_some()
            || self.pinned.is_some_and(|choice| choice != self.quality)
            || work.item.growing
            || work.item.media.range.is_some()
            || !work.keys.is_empty()
        {
            return None;
        }
        let segment = &work.item.segment;
        let end = segment.start + segment.duration;
        if position < segment.start || position >= end || self.tempo.lasts(end - position) > SURE {
            return None;
        }
        let media = self.current();
        let place = media.after(self.next);
        if !media.has(place) || media.lacks(place) {
            return None;
        }
        let next = media.get(place).ok()?;
        (next.segment.epoch == segment.epoch
            && next.segment.start.is_near(end, ROUNDING)
            && next.setup == work.item.setup
            && next.setup_lock.is_none()
            && next.media_lock.is_none()
            && next.media.range.is_none()
            && next.media != work.item.media)
            .then_some(next.media.path)
    }

    /// A partial segment is useful only while the same append can finish it.
    pub fn continues(&self, to: Time, held: &Held, finishing: Option<(Time, Time)>) -> bool {
        if !self.is_steady() || self.pinned.is_some_and(|choice| choice != self.quality) {
            return false;
        }
        if self.track == Track::Audio {
            return held.from <= to && to < held.until && to < self.edge;
        }
        let place = self.landing_place(to);
        let (start, end) = if let Some(span) = finishing {
            let media = self.current();
            if media.start_of(place) != Some(span.0) || media.end_of(place) != Some(span.1) {
                return false;
            }
            span
        } else {
            let Some(work) = &self.work else {
                return false;
            };
            if !work.given || work.media.attempt.flight.is_none() || place != self.next {
                return false;
            }
            let segment = &work.item.segment;
            (segment.start, segment.start + segment.duration)
        };
        // Before the first picture arrives the browser reports the previous end.
        held.from <= start + ROUNDING
            && held.until + ROUNDING >= start
            && start <= to
            && held.until <= to
            && to < end
    }

    /// Step over what the output still has.
    fn step_over(&mut self) {
        if self.held.is_empty() {
            return;
        }
        loop {
            let current = self.current();
            let covered = |place: Place| {
                let (start, end) = (current.start_of(place)?, current.end_of(place)?);
                // The tracks of a segment rarely start and end together.
                let covers = |held: &&(Time, Time)| held.0 <= start + HOLE && end - HOLE <= held.1;
                let (from, _) = *self.held.iter().find(covers)?;
                let segment = current.get(place).ok()?.segment;
                Some((place, segment, start.max(from), end))
            };
            // The output can have what this quality lacks from another one.
            let places = [current.upcoming(self.edge), self.next];
            let Some((place, segment, start, end)) = places.into_iter().find_map(covered) else {
                return;
            };
            if start > self.edge + HOLE && self.resumes(self.edge).is_none() {
                return; // Another quality can have what is missing in between.
            }
            self.cross(start);
            self.edge = end;
            self.landing = None;
            self.first.get_or_insert(segment.epoch);
            self.last = Some(Last {
                recording: segment.epoch,
                number: segment.number,
                part: false,
            });
            self.next = self.current().after(place);
        }
    }

    /// Remember what is missing before the next segment.
    fn cross(&mut self, start: Time) {
        // Right after a seek an output has no picture that it could show longer. It
        // waits for the beginning of a film, though.
        let empty = self.landing.is_some() && !self.live && self.edge > Time::ZERO;
        if start > self.edge + if empty { BLINK } else { HOLE } {
            // The same segment can come a second time.
            self.holes.retain(|hole| hole.0 != self.edge);
            self.holes.push((self.edge, start));
        }
    }

    /// Where the hole around a position ends, or one that begins a little later.
    /// An output can play one track on while the other one has nothing, and then
    /// never show that one again.
    pub fn hole_at(&self, position: Time, early: Time) -> Option<Time> {
        let around = |hole: &&(Time, Time)| hole.0 <= position + early && position < hole.1;
        self.holes.iter().find(around).map(|hole| hole.1)
    }

    /// Forget the holes before a position. True if there were any.
    pub fn pass(&mut self, position: Time) -> bool {
        let before = self.holes.len();
        self.holes.retain(|hole| hole.1 > position);
        self.holes.len() < before
    }

    /// Whether the output has everything from before a time that it will get. The
    /// engine loads in order, but the output can have kept what comes later.
    pub fn is_past(&self, at: Time) -> bool {
        let work = self.work.as_ref().filter(|work| work.given);
        let from = work.map_or(self.edge, |work| work.item.segment.start.max(self.edge));
        self.ended || at <= from + HOLE
    }

    /// The viewer goes elsewhere, and there can be better media.
    pub fn trust(&mut self) {
        self.misfits = 0;
    }

    /// Continue from another position. The output still has what is `held`.
    pub fn jump(&mut self, to: Time, held: Vec<(Time, Time)>, out: &mut Outbox) {
        let coming = (self.quality, self.next);
        self.floor = (0, self.floor.1.filter(|end| *end <= to));
        self.first = None;
        // Nothing is loaded that another choice would have to continue.
        if let Some(quality) = self.pinned.filter(|_| !self.live) {
            self.quality = quality;
        }
        self.next = self.landing_place(to);
        self.edge = to;
        self.landing = Some(to);
        self.return_to = None;
        self.oldest_then = self.oldest_listed();
        self.last = None;
        self.yielded = None;
        self.misses = 0;
        self.punctuality.give_up();
        if !self.live {
            self.misfits = 0; // There can be better media elsewhere.
        }
        self.ended = false;
        self.holes.clear();
        self.held = held;
        self.step_over();
        // A short way back does not change what comes next.
        let same = !self.held.is_empty() && (self.quality, self.next) == coming;
        let useful = |work: &Work| same && !work.given;
        if !self.work.as_ref().is_some_and(useful) {
            self.drop_work(out);
        }
    }

    /// Where to load from to show a time.
    fn entry(&self, at: Time) -> Place {
        let current = self.current();
        let place = current.landing(at);
        let early = current.recording(place).is_some_and(|r| r < self.floor.0);
        if early {
            current.enter(self.floor.0)
        } else {
            place
        }
    }

    /// The same with what an output needs to know from before.
    fn landing_place(&self, at: Time) -> Place {
        let place = self.entry(at);
        // Captions inside the picture show what came before until it is erased.
        let before = self
            .current()
            .quality
            .captions
            .and(self.current().before(place));
        before.unwrap_or(place)
    }

    /// Bring every quality to its best server. What is on its way may still
    /// arrive.
    pub fn guide(&mut self, routes: &Routes, out: &mut Outbox) {
        for (at, rendition) in self.renditions.iter_mut().enumerate() {
            if routes.guide(rendition) {
                let old = self.reading.extract_if(.., |reading| reading.quality == at);
                let flights = old.filter_map(|reading| reading.attempt.flight);
                out.extend(flights.map(Command::Cancel));
            }
        }
    }

    /// The recording that this lane starts with after a seek.
    pub fn begins_with(&self) -> Option<u64> {
        let loading = self.work.as_ref().map(|work| work.item.segment.epoch);
        // Another quality can still have what this one lacks.
        let next = || {
            let next = self.current().recording(self.next);
            next.filter(|_| !self.faces_hole())
        };
        self.first.or(loading).or_else(next)
    }

    /// Leave out the stored segment if it is from before this recording. Nobody
    /// would see or hear it.
    pub fn starts_early(&mut self, recording: u64, out: &mut Outbox) -> bool {
        let ready = self.work.as_ref().filter(|work| work.is_ready());
        // DASH states where its media lies, so nothing there is a surprise.
        let ready = ready.filter(|work| work.item.shift.is_none());
        let early = ready.is_some_and(|work| work.item.segment.epoch < recording);
        if self.landing.is_none() || !early {
            return false;
        }
        self.drop_work(out);
        self.floor.0 = recording;
        self.next = self.current().enter(recording);
        true
    }

    /// Whether it left out media because the picture starts later.
    pub fn starts_late(&self) -> bool {
        self.floor.0 > 0
    }

    fn drop_work(&mut self, out: &mut Outbox) {
        let mut work = self.work.take();
        let needs = work.iter_mut().flat_map(Work::needs);
        for need in needs.filter(|need| !need.shared) {
            let kept = self.setups.iter().any(|s| Some(s.id) == need.stored)
                || self.keys.iter().any(|(_, id)| Some(*id) == need.stored);
            let id = need.attempt.flight.or(need.stored.filter(|_| !kept));
            out.extend(id.map(Command::Cancel));
        }
    }

    /// Forget what was missing a while ago. The server can have it by now.
    pub fn forgive(&mut self, now: Duration) {
        for rendition in &mut self.renditions {
            rendition.absent.retain(|(_, again)| *again > now);
        }
    }

    /// Ask for the playlists that are missing or too old.
    pub fn read(&mut self, routes: &Routes, out: &mut Outbox, now: Duration) -> Result<(), Error> {
        let other = self.reads_other();
        if let Some((at, until)) = &mut self.wait
            && !(other && *at == self.edge && until.is_some_and(|until| now < until))
        {
            *until = None;
        }
        if !self.reads(self.quality) {
            let missing = !self.current().is_read();
            if missing || self.reload_at().is_some_and(|at| at <= now) {
                self.start_reading(self.quality, now)?;
            }
        }
        let due = |reading: &&mut Reading| reading.attempt.due().is_some_and(|at| at <= now);
        for reading in self.reading.iter_mut().filter(due) {
            let patience = routes.patience(&self.renditions[reading.quality]);
            if let Some((_, file, reader)) = &reading.index {
                let resource = Resource {
                    path: file.clone(),
                    range: reader.request().range,
                };
                out.fetch(&mut reading.attempt, resource, Purpose::Index, patience);
            } else if let Some(playlist) = self.renditions[reading.quality].playlist() {
                // A server can refuse what it promised, but not the plain list.
                let retry = reading.attempt.retries > 0;
                let report = if !retry && reading.quality != self.quality {
                    let current = self.renditions[self.quality].playlist();
                    current.and_then(|from| playlist.reported(from, now))
                } else {
                    None
                };
                let hinted = report.is_some();
                let (path, more) =
                    report.map_or_else(|| playlist.request(retry, now), |path| (path, true));
                reading.more = more;
                let resource = Resource { path, range: None };
                // Only a blocking reload may wait for news. A silent variant
                // playlist would otherwise hold up even a seek.
                let patience = patience
                    .or(reading.attempt.brief())
                    .filter(|_| !more || hinted);
                out.fetch(&mut reading.attempt, resource, Purpose::Playlist, patience);
            }
        }
        Ok(())
    }

    fn start_reading(&mut self, quality: usize, now: Duration) -> Result<(), Error> {
        let index = self.renditions[quality].index(&mut self.budget);
        self.reading.push(Reading {
            quality,
            index: index.transpose()?,
            attempt: Attempt::new(now),
            more: false,
        });
        Ok(())
    }

    /// Ask for the media that is missing.
    #[expect(clippy::too_many_arguments, reason = "each one is used once")]
    pub fn request(
        &mut self,
        position: Time,
        wanted: bool,
        throughput: &Throughput,
        routes: &Routes,
        avoided: &[Resource],
        known: &[Need],
        out: &mut Outbox,
        now: Duration,
    ) -> Result<(), Error> {
        if self.ended {
            return Ok(());
        }
        if self.is_lost() || !self.current().is_read() {
            return Ok(());
        }
        if self.work.is_none() {
            let cut = self.lacks_end();
            if !self.current().has(self.next) && !cut {
                self.waits = true;
                return self.finish(out);
            }
            let ahead = self.edge - position;
            let held = self.tempo.lasts(ahead);
            // Someone far behind live stays ahead of what the service drops.
            let over = self.live && !self.current().is_live();
            let fading = over || self.current().is_fading(self.next);
            let most = ahead >= MOST || self.fills_room(ahead);
            // The first picture can start a little after the segment. While paused,
            // do not fetch a whole segment just to make up that difference.
            let goal = if wanted || self.live {
                GOAL
            } else {
                GOAL - HOLE
            };
            if most || (!fading && ahead.min(held) >= goal) {
                return Ok(());
            }
            if !cut && !self.faces_hole() {
                self.choose(throughput, held, now)?;
            } else if !self.fill_hole(throughput, now)? {
                return Ok(());
            }
            let unwanted = self.open_at[self.quality] > now
                || self.pinned.is_some_and(|pinned| pinned != self.quality);
            let waits = self.wait.is_some_and(|(_, until)| until.is_some());
            if waits || (unwanted && self.reads_other()) {
                return Ok(()); // The playlist of a better one is on its way.
            }
            if !self.current().has(self.next) {
                return self.finish(out); // Nobody has the end.
            }
            self.begin(now)?;
            let refused = |resource: &Resource| avoided.contains(resource);
            let item = self.work.as_ref().map(|work| &work.item);
            let media = item.is_some_and(|item| refused(&item.media));
            let setup = item.and_then(|item| item.setup.as_ref());
            if media || setup.is_some_and(refused) {
                self.lack(media, Failure::Damaged.into(), out, now)?;
                return self.request(
                    position, wanted, throughput, routes, avoided, known, out, now,
                );
            }
        }
        let quality = self.quality;
        let track = self.track;
        let patience = routes.patience(self.current());
        let Some(work) = &mut self.work else {
            return Ok(());
        };
        let ready = |need: &Need| need.due().is_some_and(|at| at <= now);
        for key in work.keys.iter_mut().filter(|key| ready(key)) {
            if let Some(known) = known.iter().find(|known| known.resource == key.resource) {
                (key.attempt.flight, key.stored) = (known.attempt.flight, known.stored);
                key.shared = true;
            } else {
                key.fetch(Purpose::Key, patience, out);
            }
        }
        if work.keys.iter().any(|key| key.stored.is_none()) {
            return Ok(());
        }
        let setup_lock = work.lock(work.item.setup_lock.as_ref());
        let media_lock = work.lock(work.item.media_lock.as_ref());
        if let Some(need) = work.setup.as_mut().filter(|need| ready(need)) {
            let purpose = Purpose::Setup {
                track,
                quality,
                mime: work.item.mime.clone(),
                lock: setup_lock,
            };
            // The segment can already be here while the decoder waits for its setup.
            let patience = patience.or(need.attempt.brief());
            need.fetch(purpose, patience, out);
        }
        if ready(&work.media) {
            let setup = work.setup.as_ref();
            let setup = setup.and_then(|setup| setup.stored.or(setup.attempt.flight));
            let purpose = Purpose::Segment {
                track,
                quality,
                setup,
                recording: work.item.segment.epoch,
                number: order(&work.item.segment),
                length: work.item.segment.duration,
                lock: media_lock,
                growing: work.item.growing,
            };
            // While it is recorded, a server can hold back the answer until there is one.
            let first = work.media.attempt.haste == Haste::Possible && !work.item.growing;
            let quick = quiet(throughput).filter(|_| first && patience.is_none());
            if quick.is_some() {
                work.media.attempt.haste = Haste::Running;
            }
            work.media.fetch(purpose, patience.or(quick), out);
        }
        Ok(())
    }

    /// Commit to the next segment at the current quality.
    fn begin(&mut self, now: Duration) -> Result<(), Error> {
        let item = self.current().get(self.next)?;
        let known = self.setup(self.quality, &item);
        let setup = item.setup.clone().map(|resource| Need {
            stored: known,
            ..Need::new(resource, now)
        });
        // What is here already needs no key.
        let locks = item.setup_lock.iter().filter(|_| known.is_none());
        let keys = self.keys_for(locks.chain(&item.media_lock), now);
        let prompt = std::mem::take(&mut self.waits);
        self.work = Some(Work {
            keys,
            setup,
            media: Need::new(item.media.clone(), now),
            start: None,
            started: false,
            given: false,
            headless: false,
            prompt,
            route: self.current().route,
            item,
        });
        Ok(())
    }

    /// Nothing follows. A live list can still grow.
    fn finish(&mut self, out: &mut Outbox) -> Result<(), Error> {
        if self.current().is_live() {
            return Ok(());
        }
        // From the first segment to the last, there can have been none to show.
        let first = |at| self.current().locate(at) == self.current().locate(Time::ZERO);
        let nothing = self.landing.is_some_and(first);
        if let Some(fault) = self.fault.take_if(|_| nothing) {
            return Err(fault);
        }
        self.ended = true;
        out.push(Command::End(self.track));
        Ok(())
    }

    /// Whether the current quality lacks everything from here to the end.
    fn lacks_end(&self) -> bool {
        let current = self.current();
        !current.has(self.next) && current.lacks(current.upcoming(self.edge))
    }

    /// Whether the current quality lacks what comes next.
    fn faces_hole(&self) -> bool {
        if self.last.is_none() {
            // A live list has yet to be placed on the timeline.
            return !self.live && self.current().covers(self.edge).is_none();
        }
        let next = self.current().start_of(self.next);
        next.is_some_and(|start| start > self.edge + HOLE)
    }

    /// Where this track goes on if no quality has anything to show at a time.
    pub fn resumes(&self, at: Time) -> Option<Time> {
        let mut later = self.current().resumes(at)?;
        for other in self
            .allowed()
            .iter()
            .map(|&quality| &self.renditions[quality])
        {
            if !other.is_read() || other.covers(at).is_some() {
                return None;
            }
            later = other.resumes(at).map_or(later, |other| later.min(other));
        }
        Some(later)
    }

    /// Look for a quality that has what this one lacks. False while the list of
    /// another one is on its way, which may.
    fn fill_hole(&mut self, throughput: &Throughput, now: Duration) -> Result<bool, Error> {
        // The best that the connection carries, and only then a costlier one.
        let choices = self.choices(now);
        let most = self.affordable(&choices, throughput);
        let most = choices.iter().position(|at| Some(*at) == most);
        let (near, far) = choices.split_at(most.map_or(0, |at| at + 1));
        for &quality in near.iter().rev().chain(far) {
            if quality == self.quality {
                continue;
            }
            let other = &self.renditions[quality];
            if !other.is_read() || other.due().is_some_and(|at| at <= now) {
                if !self.reads_other() {
                    self.start_reading(quality, now)?;
                }
                return Ok(false);
            }
            let next = match self.last {
                Some(last) => other.fills(self.edge, last.number, self.live),
                None => other.covers(self.edge),
            };
            if let Some(next) = next {
                if self.live {
                    self.renditions[quality].align(next, self.edge);
                }
                self.quality = quality;
                self.next = next;
                return Ok(true);
            }
        }
        // Nobody has it. A seek goes on after the hole.
        let later = self.current().resumes(self.edge);
        if let Some(later) = later.filter(|_| self.last.is_none()) {
            self.next = self.entry(later);
        }
        Ok(true)
    }

    /// Take in a playlist or an index that arrived. A bad one closes its quality
    /// for a while, and ends the session only if playback depends on it.
    pub fn listed(
        &mut self,
        id: RequestId,
        body: &[u8],
        address: &str,
        slack: Time,
        routes: &mut Routes,
        now: Duration,
    ) -> Result<(), Error> {
        let mine = |reading: &Reading| reading.attempt.flight == Some(id);
        let Some(at) = self.reading.iter().position(mine) else {
            return Ok(());
        };
        let mut reading = self.reading.remove(at);
        let quality = reading.quality;
        if let Some((part, file, reader)) = reading.index.take() {
            match reader.provide(body, &mut self.budget) {
                Ok(dash::IndexStep::More(reader)) => {
                    reading.index = Some((part, file, *reader));
                    reading.attempt = Attempt::new(now);
                    self.reading.push(reading);
                }
                Ok(dash::IndexStep::Done(index)) => {
                    self.renditions[quality].indexed(part, index);
                    // Only now it tells where the viewer is.
                    if quality == self.quality && self.landing.is_some() {
                        self.next = self.landing_place(self.edge);
                    }
                }
                Err(reason) => {
                    let first = self.renditions[quality].index(&mut self.budget);
                    reading.index = first.transpose()?;
                    let reason = Error::Media(reason);
                    return self.misread(reading, reason, LACKING, slack, routes, now);
                }
            }
            return Ok(());
        }
        let next = self.current().start_of(self.next);
        let Some(playlist) = self.renditions[quality].playlist_mut() else {
            return Ok(());
        };
        match playlist.accept(&String::from_utf8_lossy(body), address, now) {
            Ok(true) => {
                let stuck = playlist.is_stuck(now);
                self.live |= self.renditions[quality].is_live();
                if stuck && routes.leave(&self.renditions[quality], now) {
                    return Ok(());
                }
                let current = quality == self.quality;
                let begun = self.last.is_some() || next.is_some();
                if current && begun && !self.live {
                    // The same film from another server. What is on its way to the
                    // output still counts as the next one.
                    self.next = self.current().starting(next);
                } else if current {
                    self.realign();
                }
            }
            Ok(false) => {
                reading.attempt = Attempt::new(now);
                reading.attempt.retries = 1;
                self.reading.push(reading);
            }
            Err(error) => return self.misread(reading, error, SHUT, slack, routes, now),
        }
        Ok(())
    }

    /// Read a list again that made no sense, or go on without it.
    fn misread(
        &mut self,
        mut reading: Reading,
        reason: Error,
        shut: Duration,
        slack: Time,
        routes: &mut Routes,
        now: Duration,
    ) -> Result<(), Error> {
        let quality = reading.quality;
        if routes.leave(&self.renditions[quality], now) {
            return Ok(());
        }
        if quality != self.quality {
            self.open_at[quality] = now + shut;
            return Ok(());
        }
        // A protected list is not broken, so asking for it again does not help.
        let is_broken_media = matches!(reason, Error::Media(_));
        if is_broken_media && reading.attempt.failed(Failure::Damaged, slack, now).is_ok() {
            self.reading.push(reading);
        } else if !self.pass_over(now) {
            return Err(reason);
        }
        Ok(())
    }

    /// Start with another quality, because nobody says what the current one has.
    /// False if none is left to try.
    fn pass_over(&mut self, now: Duration) -> bool {
        self.passed += 1;
        self.open_at[self.quality] = now + LACKING;
        let other = self.choices(now).first().copied();
        let tries = !self.current().is_read() && self.passed < self.allowed().len();
        let Some(other) = other.filter(|_| tries) else {
            return false;
        };
        let left = std::mem::replace(&mut self.quality, other);
        self.reading.retain(|reading| reading.quality != left);
        true
    }

    /// Find the next segment in a live list that moved on.
    fn realign(&mut self) {
        let Some(last) = self.last else {
            if self.landing.is_some() || self.work.is_some() {
                self.next = self.landing_place(self.edge);
            }
            return;
        };
        let open = last.part.then_some((last.number, last.recording));
        self.next = self.current().resume(self.edge, open);
    }

    /// Go on with the newer lists of a live DASH stream. True if its qualities
    /// changed.
    pub fn renew(
        &mut self,
        renditions: Vec<Rendition>,
        preferences: &Preferences,
        out: &mut Outbox,
    ) -> bool {
        // The output can just have got all of a segment that the newer lists leave out.
        self.proceed();
        let old = std::mem::replace(&mut self.renditions, renditions);
        let new = &self.renditions;
        let same = new.len() == old.len();
        let find = |at: usize| {
            // The setup of a quality that left before has no place in this list.
            let quality = &old.get(at)?.quality;
            let twin = |r: &Rendition| r.quality == *quality;
            // The peak of a quality can change with the periods that count.
            new.iter().position(twin).or(same.then_some(at))
        };
        let mut open_at = vec![Duration::ZERO; new.len()];
        for (at, time) in self.open_at.iter().enumerate() {
            if let Some(at) = find(at) {
                open_at[at] = *time;
            }
        }
        for setup in &mut self.setups {
            setup.quality = find(setup.quality).unwrap_or(usize::MAX);
        }
        self.pinned = self.pinned.and_then(find);
        let quality = find(self.quality);
        self.open_at = open_at;
        self.prefer(preferences);
        self.quality = quality.unwrap_or(self.ladder.first().copied().unwrap_or(0));
        self.live = true;
        self.realign();
        // Nothing comes behind the end of a show, however often anybody asks.
        let waits = |work: &Work| work.media.attempt.flight.is_none();
        if self.is_unlisted() && self.work.as_ref().is_some_and(waits) {
            self.drop_work(out);
        }
        let before = old.iter().map(|r| &r.quality);
        !before.eq(self.renditions.iter().map(|r| &r.quality))
    }

    /// Expect nothing from before this time, because a track of it is missing.
    pub fn give_up_until(&mut self, time: Time) {
        self.floor.1 = self.floor.1.max(Some(time));
    }

    /// Whether a live service dropped what comes next before it was loaded.
    pub fn is_lost(&self) -> bool {
        let begun = self.last.is_some() || self.landing.is_some();
        let idle = self.work.is_none() && !self.ended;
        // The tracks of a segment rarely start together.
        self.live && begun && idle && self.oldest() > self.edge + HOLE
    }

    /// Whether the viewer went to media that is still there, but lies later than
    /// its list made believe.
    pub fn is_misplaced(&self) -> bool {
        self.landing.is_some() && self.oldest_then == self.oldest_listed()
    }

    fn oldest_listed(&self) -> Option<u64> {
        let segment = self.current().playlist()?.window()?.segments.first()?;
        Some(segment.number)
    }

    /// Where the media starts that a live service has.
    fn oldest(&self) -> Time {
        let start = self.current().start();
        self.floor.1.map_or(start, |floor| floor.max(start))
    }

    /// Where to go on after a segment that a live service never had.
    pub fn hole(&self) -> Option<Time> {
        self.floor.1.filter(|floor| *floor > self.edge)
    }

    /// Whether a live service dropped the segment that is loading, or ended before it.
    fn is_unlisted(&self) -> bool {
        let Some(work) = self.work.as_ref().filter(|_| self.live) else {
            return false;
        };
        let (start, current) = (work.item.segment.start + ROUNDING, self.current());
        start < current.start() || !current.is_live() && start >= current.end()
    }

    /// Plan another attempt at a failed download, or do without it.
    pub fn failed(
        &mut self,
        id: RequestId,
        failure: Failure,
        slack: Time,
        routes: &mut Routes,
        out: &mut Outbox,
        now: Duration,
    ) -> Result<(), Error> {
        let mine = |reading: &Reading| reading.attempt.flight == Some(id);
        if let Some(at) = self.reading.iter().position(mine) {
            let reading = &mut self.reading[at];
            if !reading.more && routes.leave(&self.renditions[reading.quality], now) {
                self.reading.remove(at);
            } else if reading.quality != self.quality
                && (!reading.more || self.renditions[reading.quality].is_read())
            {
                self.open_at[reading.quality] = now + SHUT;
                self.reading.remove(at);
            } else if reading.more {
                reading.attempt = Attempt::new(now);
                reading.attempt.retries = 1;
            } else {
                let again = reading.attempt.failed(failure, slack, now);
                if again.is_err() && !self.pass_over(now) {
                    let reading = &mut self.reading[at];
                    return reading.attempt.rest(failure, slack);
                }
            }
            return Ok(());
        }
        let unlisted = self.is_unlisted();
        let Some(work) = &mut self.work else {
            return Ok(());
        };
        let media = work.media.awaits(id);
        if media {
            (work.started, work.given) = (false, false);
        }
        let headless = work.headless && !media;
        let left = work.route != self.renditions[self.quality].route;
        let Some(need) = work.needs().find(|need| need.awaits(id)) else {
            return Ok(());
        };
        if failure.is_missing() && unlisted {
            need.attempt.flight = None;
            self.drop_work(out);
            return Ok(()); // The list says so too. Playback goes on elsewhere.
        }
        if left {
            need.attempt.flight = None;
            self.drop_work(out);
            return Ok(()); // Another server is in use by now.
        }
        // A live server can list a segment moments before it has it.
        let current = &self.renditions[self.quality];
        let doubtful = self.late.is_some() && !self.punctuality.sure;
        let most = match (routes.spare(current), doubtful) {
            (true, _) => 1,
            (_, true) => DOUBTFUL_MISSES,
            _ => MISSES,
        };
        let early = failure.is_missing() && self.live && self.misses < most;
        if !early {
            self.punctuality.give_up();
        }
        if !early && routes.leave(current, now) {
            need.attempt.flight = None;
            self.drop_work(out);
            return Ok(());
        }
        // Another segment can have the headers as well.
        let elsewhere = headless && !failure.passes();
        if !failure.is_missing() {
            let again = need.attempt.failed(failure, slack, now);
            if again.is_ok() || !(elsewhere || failure == Failure::Damaged) {
                return again.or_else(|_| need.attempt.rest(failure, slack));
            }
        }
        if early {
            if let Some(late) = self.late.filter(|_| media) {
                self.punctuality.missed(need.attempt.asked, late);
            }
            self.misses += 1;
            // Every later segment comes as late as this one turns out to be.
            let pause = if doubtful { 1 } else { self.misses };
            need.attempt = Attempt::new(now + Duration::from_millis(500) * pause);
            return Ok(());
        }
        need.attempt.flight = None;
        if headless {
            return self.look_back(out, now);
        }
        self.lack(media, failure.into(), out, now)
    }

    /// Look for the headers of a segment that builds on earlier ones. Those that the host
    /// has are of no use.
    pub fn headless(
        &mut self,
        id: RequestId,
        out: &mut Outbox,
        now: Duration,
    ) -> Result<(), Error> {
        let work = self.work.as_ref();
        if work.is_some_and(|work| work.media.awaits(id)) {
            return self.look_back(out, now);
        }
        Ok(())
    }

    /// Ask for another segment that can have the headers for the one that is loading, or
    /// do without that one.
    fn look_back(&mut self, out: &mut Outbox, now: Duration) -> Result<(), Error> {
        let Some(work) = &self.work else {
            return Ok(());
        };
        let source = work.setup.iter().filter(|_| work.headless);
        for need in source.chain([&work.media]) {
            if !self.barren.contains(&need.resource) {
                self.barren.push(need.resource.clone());
            }
        }
        let old = self.barren.len().saturating_sub(BARREN);
        self.barren.drain(..old);
        let barren = |item: &Item| self.barren.contains(&item.media);
        let Some(source) = self.current().source(&work.item.segment, barren) else {
            return self.lack(true, Failure::Damaged.into(), out, now);
        };
        let keys = self.keys_for(source.media_lock.iter(), now);
        if let Some(work) = &mut self.work {
            let missing = |key: &Need| work.keys.iter().all(|k| k.resource != key.resource);
            let keys: Vec<_> = keys.into_iter().filter(missing).collect();
            work.keys.extend(keys);
            let setup = work.setup.replace(Need::new(source.media, now));
            out.extend(
                setup
                    .and_then(|setup| setup.attempt.flight)
                    .map(Command::Cancel),
            );
            work.item.setup_lock = source.media_lock;
            work.headless = true;
        }
        Ok(())
    }

    /// The keys for some objects, each of them once.
    fn keys_for<'a>(&self, locks: impl Iterator<Item = &'a Locked>, now: Duration) -> Vec<Need> {
        let mut keys: Vec<Need> = Vec::new();
        for lock in locks {
            if keys.iter().all(|need| need.resource != lock.key) {
                let stored = self.keys.iter().find(|(key, _)| *key == lock.key);
                keys.push(Need {
                    stored: stored.map(|(_, id)| *id),
                    ..Need::new(lock.key.clone(), now)
                });
            }
        }
        keys
    }

    /// Do without what is loading. One quality can lack a segment that the others
    /// have, or have a bad one. Without a key or a setup, more than that one
    /// segment is of no use.
    fn lack(
        &mut self,
        media: bool,
        reason: Error,
        out: &mut Outbox,
        now: Duration,
    ) -> Result<(), Error> {
        let Some(work) = &self.work else {
            return Ok(());
        };
        let segment = &work.item.segment;
        let span = (segment.start, segment.start + segment.duration);
        let left_before = self.open_at[self.quality] > now;
        self.open_at[self.quality] = now + LACKING;
        let alone = left_before || self.choices(now).is_empty();
        if self.live {
            if alone {
                if self.misfits >= HOLES {
                    return Err(reason);
                }
                // Live goes on without it.
                self.misfits += 1;
                self.floor.1 = Some(span.1);
                self.open_at.fill(now);
                let next = self.current().start_of(self.next);
                if span.1 <= self.edge + HOLE && next.is_some_and(|start| start < span.1 - ROUNDING)
                {
                    // Only a trace of it would have been of use.
                    self.next = self.current().after(self.next);
                }
            }
        } else {
            // Every quality can lack the same few segments, but not all of them.
            self.misfits += 1;
            self.fault = Some(reason.clone());
            if (alone && !media) || self.misfits > HOLES * self.allowed().len() as u32 {
                return Err(reason);
            }
            if let Some(start) = self.current().start_of(self.next) {
                self.current_mut().absent.push((start, now + LACKING));
            }
            self.next = self.current().after(self.next);
            if alone {
                self.open_at.fill(now);
            }
            self.step_over();
        }
        self.drop_work(out);
        Ok(())
    }

    /// Take note that a segment has begun to arrive.
    pub fn started(&mut self, id: RequestId, start: Option<Time>) {
        let last = self.last;
        if let Some(work) = &mut self.work
            && work.media.awaits(id)
        {
            // The output has the first parts of it. Leave them out once all of it
            // is here.
            let segment = &work.item.segment;
            let known = last.is_some_and(|last| last.part && last.number == segment.number);
            // Its beginning can lack the track that tells the time.
            let unplaced = start.is_none() && work.item.shift.is_none();
            if unplaced || (segment.part.is_none() && known) {
                return;
            }
            work.started = true;
            work.start = start;
        }
    }

    /// Take note of a finished download. True if it was a segment.
    pub fn stored(&mut self, id: RequestId, start: Option<Time>, out: &mut Outbox) -> bool {
        let quality = self.quality;
        let Some(work) = &mut self.work else {
            return false;
        };
        if work.media.came(id) {
            work.start = start.or(work.start);
            return true;
        }
        if let Some(need) = work.keys.iter_mut().find(|need| need.awaits(id)) {
            need.came(id);
            if !need.shared {
                self.keys.push((need.resource.clone(), id));
            }
            if self.keys.len() > KEYS {
                out.push(Command::Cancel(self.keys.remove(0).1));
            }
            return false;
        }
        if let Some(need) = &mut work.setup
            && need.came(id)
        {
            self.setups.push(Setup {
                quality,
                part: work.item.part,
                resource: need.resource.clone(),
                id,
            });
            if self.setups.len() > SETUPS {
                out.push(Command::Cancel(self.setups.remove(0).id));
            }
        }
        false
    }

    /// How late the service is, as far as the segment tells that just came.
    pub fn learn(&mut self) -> Option<Time> {
        let (late, work) = (self.late?, self.work.as_ref()?);
        let asked = work.media.attempt.asked;
        self.punctuality.came(asked, work.prompt, late)
    }

    /// Whether this lane is about to place the recording with this number. One
    /// that has enough media for now is not, if another lane is running `low`.
    pub fn may_place(&self, recording: u64, position: Time, low: bool) -> bool {
        let ahead = self.edge - position;
        let idle = self.work.is_none() && (ahead >= GOAL || self.fills_room(ahead));
        if self.ended || (idle && low) {
            return false;
        }
        if self.work.is_none() && (self.faces_hole() || self.lacks_end()) {
            return true; // Another quality can have what this one lacks.
        }
        let loading = self.work.as_ref().map(|work| work.item.segment.epoch);
        match loading.or_else(|| self.current().recording(self.next)) {
            Some(coming) => coming <= recording,
            // A live list has yet to say what comes next.
            None => self.last.is_none_or(|last| last.recording <= recording),
        }
    }

    /// The recording whose shift must be known before the stored segment can go
    /// to the output, if it is not.
    pub fn unplaced(&mut self, clock: &mut Clock) -> Option<u64> {
        let work = self.work.as_ref().filter(|work| work.is_ready())?;
        let segment = &work.item.segment;
        if work.item.shift.is_some() {
            return None;
        }
        let known = clock.find(segment.epoch, self.crosses(segment.epoch));
        known.is_none().then_some(segment.epoch)
    }

    fn crosses(&self, recording: u64) -> bool {
        self.last.is_some_and(|last| last.recording != recording)
    }

    /// Hand the segment to the output, or drop it if it turns out to be another
    /// one than the list made believe.
    pub fn append(&mut self, clock: &mut Clock, out: &mut Outbox) {
        let Some(work) = self.work.as_ref().filter(|work| work.is_ready()) else {
            return;
        };
        let Some(media) = work.media.stored.or(work.media.attempt.flight) else {
            return;
        };
        let segment = &work.item.segment;
        let (recording, listed, begins) = (segment.epoch, segment.start, work.start);
        let length = segment.duration;
        let setup = work.setup.as_ref().and_then(|setup| setup.stored);
        let crosses = self.crosses(recording);
        let stated = work.item.shift.is_some();
        let known = work.item.shift.or_else(|| clock.find(recording, crosses));
        let shift = match (known, begins) {
            (Some(shift), _) => shift,
            (None, Some(start)) => {
                // Playback that runs on into a recording joins it without a gap.
                let joins = crosses && listed.is_near(self.edge, HOLE);
                let to = if joins { self.edge } else { listed };
                clock.place(recording, start, to)
            }
            // Its clock counts from its start, and only the list says where that is.
            (None, None) => listed,
        };
        let shift = turned(shift, listed, begins);
        // Lists round their times, and at first they are only an estimate of
        // where live media lies. The media tells.
        let start = begins.map_or(listed, |start| start + shift);
        let by = start - listed;
        let exact = stated || by.is_near(Time::ZERO, ROUNDING);
        let by = if exact { Time::ZERO } else { by };
        if self.live && !exact {
            self.current_mut().correct(by);
        }
        // The first segment after a seek has to show the position. Take the one
        // before if it does not. The oldest one of a live playlist can turn out to
        // be too new as well, and then this lane is lost.
        if let Some(position) = self.landing
            && start > position + ROUNDING
        {
            // One that starts a moment late is still better than none.
            let late = start > position + HOLE;
            let better = if self.live && !stated {
                Some(self.entry(position))
            } else {
                self.current().before(self.next)
            };
            // Not one that was given up. One that reaches well beyond those is fine.
            let current = self.current();
            let start = |place| current.start_of(place).unwrap_or_default();
            let end = |place| current.end_of(place).unwrap_or_default();
            let better = better.filter(|place| {
                self.floor.1.is_none_or(|floor| {
                    start(*place) + ROUNDING >= floor || end(*place) > floor + HOLE
                })
            });
            let lost = self.live && late && self.oldest() > position + HOLE;
            if lost || better.is_some_and(|better| better != self.next) {
                self.next = better.unwrap_or(self.next);
                self.misses = 0;
                self.drop_work(out);
                return;
            }
        }
        self.first.get_or_insert(recording);
        self.cross(start);
        out.push(Command::Append {
            track: self.track,
            setup,
            media,
            recording,
            shift,
            from: self.edge,
            span: (listed + by, listed + by + length),
        });
        if let Some(work) = &mut self.work {
            work.given = true;
            work.item.segment.start += by;
        }
    }

    /// Go on to the next segment once the output has all of this one.
    pub fn proceed(&mut self) {
        let done = |work: &mut Work| work.given && work.media.stored.is_some();
        let Some(Work { item, .. }) = self.work.take_if(done) else {
            return;
        };
        let segment = item.segment;
        self.edge = segment.start + segment.duration;
        self.landing = None;
        self.misses = 0;
        self.misfits = 0;
        self.last = Some(Last {
            recording: segment.epoch,
            number: segment.number,
            part: segment.part.is_some(),
        });
        if self.live {
            self.realign();
        } else {
            self.next = self.current().after(self.next);
            self.step_over();
        }
    }

    /// Give up on a segment that would arrive too late, and take the same one at
    /// a lower quality instead.
    pub fn reconsider(
        &mut self,
        id: RequestId,
        Progress { bytes, total, took }: Progress,
        spare: Time,
        throughput: &mut Throughput,
        out: &mut Outbox,
        now: Duration,
    ) -> Result<(), Error> {
        let work = self.work.as_ref();
        let Some(work) = work.filter(|work| work.media.awaits(id)) else {
            return Ok(());
        };
        let expected = throughput.is_expected();
        // What a service says about its bandwidth is good enough to doubt that.
        let guess = || {
            let bits = work.item.segment.duration.as_seconds() * self.rate(self.quality) as f64;
            (bits / 8.) as u32
        };
        let Some(total) = total.or_else(|| expected.then(guess)) else {
            return Ok(());
        };
        let tried = self.yielded == Some((self.edge, self.quality));
        let fixed = self.is_unlisted() || !self.can_switch();
        if tried || took.all < JUDGE || bytes == 0 || fixed {
            return Ok(());
        }
        let rest = f64::from(total.saturating_sub(bytes)) / f64::from(bytes);
        let flow = took.all.saturating_sub(took.wait);
        let rest = Duration::try_from_secs_f64(flow.as_secs_f64() * rest);
        if Time::from(rest.unwrap_or(Duration::MAX)) <= spare {
            return Ok(());
        }
        let mut speed = throughput.clone();
        speed.observe_answer(bytes, took.all, took.wait);
        let mut choices = self.choices(now);
        let affordable = self.affordable(&choices, &speed);
        choices.retain(|&at| self.rate(at) < self.rate(self.quality));
        // The best one below, or the next one down that lines up. One whose
        // playlist was never read probably does.
        let mut choice = None;
        for quality in choices.into_iter().rev() {
            let next = self.twin(quality);
            if next.is_none() && self.renditions[quality].is_read() {
                continue;
            }
            choice = Some((quality, next));
            if affordable.is_some_and(|most| self.rate(quality) <= self.rate(most)) {
                break;
            }
        }
        match choice {
            Some((quality, Some(next))) => {
                *throughput = speed;
                self.yielded = Some((self.edge, self.quality));
                self.drop_work(out);
                self.switch(quality, next);
                self.begin(now)
            }
            // A server can send the list behind all of this segment. So begin once more, with
            // a quality that shows something soon.
            Some((quality, None)) if expected => {
                self.quality = self.soonest(&self.choices(now), quality, &speed);
                *throughput = speed;
                self.drop_work(out);
                self.next = self.landing_place(self.edge);
                Ok(())
            }
            // Go on until the list is here, and then decide.
            Some((quality, None)) if !self.reads_other() => self.start_reading(quality, now),
            _ => Ok(()),
        }
    }

    /// The next segment in another quality.
    fn twin(&self, quality: usize) -> Option<Place> {
        let other = &self.renditions[quality];
        let twin = self.current().aligned(self.next, other, self.live);
        twin.filter(|_| other.is_read())
    }

    /// Whether another quality could continue here. The first segment of a live
    /// HLS stream sets the clock before anything else may, and an unfinished
    /// segment can depend on the one before.
    fn can_switch(&self) -> bool {
        let current = self.current();
        if !self.live || current.playlist().is_none() {
            return true;
        }
        self.last.is_some() && current.is_independent(self.next)
    }

    fn switch(&mut self, quality: usize, next: Place) {
        if self.live
            && let Some(start) = self.current().start_of(self.next)
        {
            self.renditions[quality].align(next, start);
        }
        self.quality = quality;
        self.next = next;
    }

    /// Pick the quality of the next segment from the measured speed, tempered by
    /// the media in hand. Stay where the segments of the other do not line up, or
    /// until its playlist is here.
    fn choose(&mut self, throughput: &Throughput, held: Time, now: Duration) -> Result<(), Error> {
        let choices = self.choices(now);
        let Some(mut wanted) = self.affordable(&choices, throughput) else {
            return Ok(());
        };
        let empty = self.landing.is_some();
        let affordable = wanted;
        if empty {
            wanted = self.soonest(&choices, wanted, throughput);
        }
        if wanted == self.quality {
            return Ok(());
        }
        let better = self.rate(wanted) > self.rate(self.quality);
        // Whoever follows a live stream closely never has much in hand.
        let current = self.current();
        let newest = self.live && !current.has(current.after(self.next));
        let returning = self.return_to == Some(wanted) && held >= MARGIN;
        let early = if better && returning {
            held < UPGRADE && !self.is_light(wanted, throughput, held)
        } else if better {
            held < UPGRADE && !(newest && self.is_light(wanted, throughput, held))
        } else {
            held > COMFORT
        };
        // What may no longer be chosen has to go.
        if (early && choices.contains(&self.quality)) || !self.can_switch() {
            return Ok(());
        }
        if let Some(next) = self.twin(wanted) {
            let brief = !self.live
                && self.landing.is_some_and(|to| to > Time::ZERO)
                && affordable == self.quality
                && self.length() < START;
            self.return_to = brief.then_some(self.quality);
            self.switch(wanted, next);
        } else if !self.reads_other() && self.wait.is_none_or(|(at, _)| at != self.edge) {
            // A live list that was read some time ago has moved on since.
            let other = &self.renditions[wanted];
            let old = other.due().is_some_and(|at| at <= now);
            if !other.is_read() || old {
                // It would be just as old when the next segment is there.
                if empty {
                    self.wait = Some((self.edge, Some(now + LISTED)));
                } else if newest {
                    let share = held.max(Time::ZERO).as_seconds() / 4.;
                    let until = now + Duration::from_secs_f64(share);
                    self.wait = Some((self.edge, Some(until)));
                }
                return self.start_reading(wanted, now);
            }
        }
        Ok(())
    }

    /// Where nothing is in hand, the best of these up to `most` that shows something soon.
    fn soonest(&self, choices: &[usize], most: usize, throughput: &Throughput) -> usize {
        // Before its list is here, nobody knows how long the segments are.
        let part = self.early || !self.current().is_read();
        let length = self.length();
        let mut whole = if part { START } else { length.max(START) };
        // When the reserve spans several segments, the part before a seek
        // costs time too. Keep the choice for long, progressively played segments.
        if !self.live
            && length < START
            && let Some(to) = self.landing.filter(|to| *to > Time::ZERO)
            && let Some(start) = self.current().start_of(self.next)
        {
            whole += (to - start).max(Time::ZERO);
        }
        let soon = |at: &usize| {
            let takes = self.takes(whole, *at, throughput);
            *at == choices[0] || takes.is_none_or(|takes| takes <= SOON)
        };
        let up_to = choices.iter().rev().skip_while(|at| **at != most);
        up_to.copied().find(soon).unwrap_or(most)
    }

    /// How many segments so many seconds of media take. Each of them waits for its answer.
    pub fn requests(&self, media: f64) -> f64 {
        (media / self.length().as_seconds()).max(1.)
    }

    /// How long this much media takes, once the speed is known.
    fn takes(&self, media: Time, quality: usize, throughput: &Throughput) -> Option<Time> {
        let bits = media.as_seconds() * self.rate(quality) as f64;
        let takes = throughput.takes(bits, self.requests(media.as_seconds()));
        takes.map(Time::from)
    }

    /// Whether the next segment would take less than half of the time in hand.
    fn is_light(&self, quality: usize, throughput: &Throughput, held: Time) -> bool {
        let takes = self.takes(self.length(), quality, throughput);
        takes.is_some_and(|takes| takes + takes < held)
    }
}

/// The pictures that the engine chooses from, the cheapest first. A larger one
/// than the screen shows costs data, and one that drops frames costs motion.
fn climb<'a>(
    qualities: impl Iterator<Item = &'a Quality>,
    preferences: &Preferences,
) -> Vec<usize> {
    let rungs: Vec<_> = qualities.map(rung).collect();
    let size = |quality: usize| rungs[quality].1;
    let all: Vec<_> = rungs.iter().map(|(rung, _)| *rung).collect();
    let mut ladder = ladder(&all, preferences.high_dynamic_range);
    sort_by_key(&mut ladder, |&at| all[at].bandwidth);
    let mut top = ladder.len().saturating_sub(1);
    if let Some((width, height)) = preferences.surface {
        let fills = |&at: &usize| {
            let (w, h) = size(at);
            w >= f64::from(width) || h >= f64::from(height)
        };
        top = ladder.iter().position(fills).unwrap_or(top);
    }
    if let Some(limit) = preferences.overload {
        while top > 0 && size(ladder[top]).1 >= f64::from(limit) {
            top -= 1;
        }
    }
    ladder.truncate(top + 1);
    ladder
}

fn rung(quality: &Quality) -> (Rung<'_>, (f64, f64)) {
    let size = dimensions(&quality.label);
    let formats = &quality.formats;
    let rung = Rung {
        bandwidth: quality.bandwidth,
        size: size.1,
        range: formats.video_range,
        codecs: if formats.base.is_empty() {
            &quality.mime
        } else {
            &formats.base
        },
    };
    (rung, size)
}
