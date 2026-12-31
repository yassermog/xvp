//! One playback brain for every platform.
//!
//! The engine decides what to download, at which quality, when to try again and
//! when the clock may run. A host does the work: it downloads, decodes and
//! shows. The engine opens no connection, starts no thread and reads no clock.
//!
//! There is one way in, [`Engine::handle`], and one way out, [`Engine::poll`].
//! After every event, carry out commands until none are left, then wait for the
//! next event or for [`Engine::deadline`], whichever comes first.
//!
//! ```
//! use std::time::Duration;
//! use xvp_core::{engine::{Command, Engine, Event, Failure, Purpose}, time::Time};
//!
//! let mut engine = Engine::default();
//! let (address, date) = ("https://example.com/film.mpd", Time::ZERO);
//! engine.handle(Event::Open { address, date }, Duration::ZERO);
//! let Some(Command::Fetch { id, from, purpose, .. }) = engine.poll() else {
//!     panic!("the engine asks for everything it needs");
//! };
//! assert_eq!((from.path.as_str(), purpose), (address, Purpose::Manifest));
//! // Download it, then tell what arrived, or that nothing did.
//! let failure = Failure::Status(404);
//! engine.handle(Event::Failed { id, failure }, Duration::from_millis(80));
//! assert!(matches!(engine.poll(), Some(Command::Status(_))));
//! assert!(matches!(engine.poll(), Some(Command::Fail(_))));
//! ```
//!
//! The same events at the same times always give the same commands. A session
//! recorded on one platform can be replayed on another.
//!
//! This version plays HLS, and DASH with separate tracks, on demand and live. It
//! refuses other streams by name.

mod clock;
mod dates;
mod error;
mod interface;
mod lane;
mod list;
mod open;
mod preview;
mod routes;
mod service;
#[cfg(any(test, feature = "lab"))]
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
mod tests;
mod text;

use crate::{
    adaptive::{MAX_MANIFEST_BYTES, Resource, Throughput, dash, hls, hls::SessionKey},
    address,
    history::History,
    memory::Memory,
    order,
    recovery::{request_delay, unseen_delay},
    start,
    time::Time,
};
use clock::Clock;
use dates::Dates;
pub use error::{Error, Missing};
pub use interface::{
    Command, DateRange, Event, Failure, Formats, Held, Inside, Lock, Making, Message, Picture,
    Preferences, Purpose, Quality, RequestId, STRETCHES, SessionData, SessionFile, Status,
    Subtitle, Took, Track, View,
};
use lane::{Lane, Need};
use list::{HOLE, Playlist, Rendition};
use open::Offer;
pub(crate) use open::{align_audio, keep_playable, lead_with_rich_sound, mime as format_of};
use preview::Previews;
use routes::Routes;
use service::{Date, Survey};
use std::{collections::VecDeque, sync::Arc, time::Duration};
#[cfg(feature = "lab")]
pub use tests::decisions;
use text::{Scene, Subtitles};

/// Start or resume once this much is ready.
const START: Time = start::RESERVE;
/// How often a server may ask for a pause before it gives an object.
const PAUSES: u32 = 5;
/// How often to ask again for something that made no sense. The page of a login
/// or half a file can be gone the next time.
const DOUBTS: u32 = 2;
/// Ask for a numbered segment of a live service this long after it should exist. Clocks
/// differ a little, and a cache can keep the answer that there is nothing.
const LATE: Duration = Duration::from_millis(50);
/// Stop the clock when less than this remains, unless the host needs more.
const EMPTY: Time = Time::from_millis(50);
/// After a seek keep this much media from after the new position.
const AHEAD: Time = Time::from_millis(30_000);
/// An output keeps more than that over a seek, if it all together takes no more bytes. A
/// browser lets go of media by itself long after that.
const SPARE: u64 = 32 * 1024 * 1024;

/// One playback session, from opening a source to its end.
#[derive(Default)]
pub struct Engine {
    stage: Stage,
    /// Where the manifest is. A live service can move it.
    address: String,
    /// The next reading of the manifest.
    reading: Option<Attempt>,
    /// The manifest that waits for the time by the clock of its service.
    survey: Option<Survey>,
    /// A live manifest that lists more as time goes on.
    growing: Option<Growing>,
    date: Date,
    /// The manifest that waits for what the device decodes.
    offer: Option<(Offer, Vec<String>)>,
    /// What the device said about each format.
    formats: Vec<(String, bool)>,
    preferences: Preferences,
    lanes: Vec<Lane>,
    /// The keys that the master playlist names, for any track.
    keys: Vec<Need>,
    /// The servers to load from.
    routes: Routes,
    subtitles: Subtitles,
    previews: Previews,
    /// What the output refused in earlier sessions.
    avoided: Vec<Resource>,
    dates: Dates,
    clock: Clock,
    throughput: Throughput,
    timeline: Timeline,
    tempo: Tempo,
    /// How much has to remain while the clock runs.
    reserve: Time,
    position: Time,
    /// Whether the output has yet to say that it went where it was sent.
    skipped: bool,
    /// Whether the viewer chose where a recording starts.
    chosen: bool,
    /// Where the source prefers to start, from the end when negative.
    preferred: Option<Time>,
    /// Whether the viewer wants to play.
    wanted: bool,
    /// Whether the host was told to run the clock.
    running: bool,
    /// Whether there was enough to show since the start or the last seek.
    primed: bool,
    /// Whether the clock ran since then.
    begun: bool,
    status: Status,
    outbox: Outbox,
}

/// The stream as a whole.
#[derive(Default)]
struct Timeline {
    /// The time in the manifest that playback calls zero.
    origin: Option<Time>,
    /// The end, unless more will follow.
    length: Option<Time>,
    /// What the manifest of a live service offers.
    window: Option<(Time, Time)>,
    /// A live viewer keeps this distance from the end.
    delay: Time,
    /// Closer to the end than this the next media comes too late.
    least: Time,
    /// The output let go of everything before this.
    released: Time,
    /// Whether this is or was live. A show that ends keeps its replay.
    show: bool,
    /// The date at position zero, if a manifest says it.
    began: Option<Time>,
    /// What the application was told.
    told: Option<(Time, Time, bool, Time)>,
}

/// A manifest that says how its segments are numbered, and not which of them exist.
struct Growing {
    text: String,
    base: String,
    /// When there is more.
    at: Duration,
}

#[derive(Default, PartialEq)]
enum Stage {
    #[default]
    Idle,
    /// Nothing is known yet.
    Opening,
    /// The playlists of the first qualities are on their way.
    Listing,
    Ready,
    Over,
}

/// One object the engine needs, through every attempt to get it.
struct Attempt {
    flight: Option<RequestId>,
    /// When it was asked for last.
    asked: Duration,
    retries: u32,
    /// How many of the answers made no sense.
    doubts: u32,
    /// Not to be asked for before this.
    at: Duration,
    /// Whether a cache may have a bad copy.
    fresh: bool,
    haste: Haste,
}

/// Whether a request gets less time to answer than the host would give it. That happens once.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Haste {
    Possible,
    Running,
    Over,
}

impl Attempt {
    fn new(now: Duration) -> Self {
        Self {
            flight: None,
            asked: now,
            retries: 0,
            doubts: 0,
            at: now,
            fresh: false,
            haste: Haste::Possible,
        }
    }

    /// Ask for the next part of the same thing. It stays as doubtful as it was.
    fn onward(&self, now: Duration) -> Self {
        Self {
            doubts: self.doubts,
            fresh: self.fresh,
            ..Self::new(now)
        }
    }

    /// When to ask for it, unless it is on its way.
    fn due(&self) -> Option<Duration> {
        let at = self.flight.is_none().then_some(self.at);
        at.filter(|at| *at < Duration::MAX)
    }

    /// How long the first request may be silent. A server that is only slow answers a later
    /// one, which gets as long as the host gives it.
    fn brief(&self) -> Option<Duration> {
        (self.retries == 0).then_some(routes::SILENCE)
    }

    /// Plan another attempt, or give up. Nobody notices for `slack` that nothing arrives,
    /// so a server that asks for a pause can get one, and a network that is away can come
    /// back. Nobody tries for ever while a viewer has paused.
    fn failed(&mut self, failure: Failure, slack: Time, now: Duration) -> Result<(), Error> {
        let hurried = std::mem::replace(&mut self.haste, Haste::Over) == Haste::Running;
        if hurried && failure == Failure::Timeout {
            // It did not have the time that others get, so it does not count.
            (self.flight, self.at) = (None, now);
            return Ok(());
        }
        let unseen = if slack == Time::MAX {
            0.
        } else {
            slack.as_seconds()
        };
        let unseen = Duration::try_from_secs_f64(unseen).unwrap_or_default();
        let delay = match failure {
            Failure::Status(status) => unseen_delay(Some(status), self.retries, unseen),
            Failure::Lost | Failure::Timeout => unseen_delay(None, self.retries, unseen),
            Failure::Busy { wait, .. } => {
                let unseen = Time::from(wait) <= slack && self.retries < PAUSES;
                unseen.then_some(wait)
            }
            Failure::Damaged => request_delay(None, self.retries)
                .filter(|wait| self.doubts < DOUBTS || Time::from(*wait) <= slack),
            Failure::Refused => None,
        };
        let delay = delay.ok_or(Error::from(failure))?;
        let damaged = failure == Failure::Damaged;
        *self = Self {
            flight: None,
            asked: self.asked,
            retries: self.retries + 1,
            doubts: self.doubts + u32::from(damaged),
            at: now + delay,
            fresh: self.fresh || damaged,
            haste: self.haste,
        };
        Ok(())
    }

    /// After the last attempt, give up. A viewer who has paused with enough to play keeps
    /// that, and nobody asks until they do something.
    fn rest(&mut self, failure: Failure, slack: Time) -> Result<(), Error> {
        if slack < Time::MAX || !failure.passes() {
            return Err(failure.into());
        }
        (self.flight, self.at) = (None, Duration::MAX);
        Ok(())
    }

    /// The viewer wants something, and the server can be back. Ask as if nothing had
    /// failed so far.
    fn wake(&mut self, now: Duration) {
        if self.at == Duration::MAX {
            *self = self.onward(now);
        }
    }
}

/// How many seconds of media the viewer watches in one second.
#[derive(Clone, Copy)]
struct Tempo(f64);

impl Default for Tempo {
    fn default() -> Self {
        Self(1.)
    }
}

impl Tempo {
    fn new(rate: f64) -> Option<Self> {
        let sensible = rate.is_finite() && rate > 0.;
        sensible.then(|| Self(rate.clamp(0.25, 4.)))
    }

    /// How long the viewer takes for this much media.
    fn lasts(self, media: Time) -> Time {
        Time::from_seconds(media.as_seconds() / self.0).unwrap_or(media)
    }

    /// What the network must carry for media of this many bits per second.
    fn costs(self, bandwidth: u64) -> u64 {
        (bandwidth as f64 * self.0) as u64
    }
}

/// How far a download is.
#[derive(Clone, Copy)]
struct Progress {
    bytes: u32,
    total: Option<u32>,
    took: Took,
}

/// Commands on their way to the host.
#[derive(Default)]
struct Outbox {
    commands: VecDeque<Command>,
    issued: u32,
    now: Duration,
}

impl Outbox {
    fn push(&mut self, command: Command) {
        self.commands.push_back(command);
    }

    fn extend(&mut self, commands: impl IntoIterator<Item = Command>) {
        self.commands.extend(commands);
    }

    fn fetch(
        &mut self,
        attempt: &mut Attempt,
        from: Resource,
        purpose: Purpose,
        patience: Option<Duration>,
    ) {
        self.issued += 1;
        let id = RequestId(self.issued);
        (attempt.flight, attempt.asked) = (Some(id), self.now);
        self.push(Command::Fetch {
            id,
            from,
            purpose,
            patience,
            fresh: attempt.fresh,
        });
    }
}

impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Status(status) => Self::Http(status),
            Failure::Lost => Self::Network,
            Failure::Timeout => Self::Timeout,
            Failure::Busy { status, wait } => Self::Busy { status, wait },
            Failure::Refused => Self::Refused,
            Failure::Damaged => Self::Media("The media is damaged or has an unknown format."),
        }
    }
}

fn missing(feature: &'static str) -> Error {
    Error::Unsupported(Missing::Feature(feature))
}

/// Why a playlist is refused. Nothing is wrong with one that is protected.
fn failed_reason(reason: &'static str) -> Error {
    match reason {
        hls::PROTECTED => missing("encrypted HLS"),
        _ => Error::Media(reason),
    }
}

impl Engine {
    /// The next thing to do, in order.
    pub fn poll(&mut self) -> Option<Command> {
        self.outbox.commands.pop_front()
    }

    /// When to send [`Event::Tick`], if nothing else happens before. Ask again
    /// after every event, because the answer changes.
    pub fn deadline(&self) -> Option<Duration> {
        if self.stage == Stage::Over {
            return None;
        }
        let reading = self.reading.as_ref().and_then(Attempt::due);
        let survey = self.survey.as_ref().and_then(Survey::due);
        let growing = self.grows_at();
        let lanes = self.lanes.iter().filter_map(Lane::due);
        let extras = self.subtitles.due().into_iter().chain(self.previews.due());
        let extras = extras.filter(|_| self.stage == Stage::Ready);
        let others = reading.into_iter().chain(survey).chain(growing);
        let others = others.chain(self.routes.due());
        lanes.chain(others).chain(extras).min()
    }

    /// Bits per second that the network carried lately, once something came.
    pub fn throughput(&self) -> Option<u64> {
        self.throughput.rate()
    }

    /// What this engine knows about the connection, for the one of the next stream.
    pub fn speed(&self) -> &Throughput {
        &self.throughput
    }

    /// Begin a recording in a quality that fits this speed, and not in the cheapest one. Call
    /// this before anything else, with what another engine [knows](Self::speed).
    pub fn expect(&mut self, speed: Throughput) {
        self.throughput = speed;
    }

    /// Stop the clock when less than this remains, instead of 50 ms. This is for an output
    /// that takes its media long before anybody sees or hears it.
    pub fn set_reserve(&mut self, reserve: Time) {
        self.reserve = reserve;
    }

    /// Whether a viewer can need a segment before all of it is here, because not even
    /// [`start::RESERVE`] lies in front of it.
    ///
    /// This is for a host that can give its output any part of a segment. For others that
    /// only costs time.
    pub fn hurries(&self, id: RequestId) -> bool {
        let hurries = |lane: &Lane| lane.hurries(id, self.position);
        self.lanes.iter().any(hurries)
    }

    /// Whether an output still seeking to `from` can move a little further
    /// without changing where any track has to start decoding.
    pub fn same_segment(&self, from: Time, to: Time) -> bool {
        self.stage == Stage::Ready
            && !self.timeline.show
            && from >= Time::ZERO
            && from < to
            && self.timeline.length.is_some_and(|end| to < end)
            && !self.lanes.is_empty()
            && self.lanes.iter().all(|lane| {
                let media = lane.current();
                lane.is_steady()
                    && media.covers(from).is_some_and(|place| {
                        media.start_of(place).is_some_and(|start| start <= from)
                            && media.end_of(place).is_some_and(|end| to < end)
                            && media.landing(to) == place
                    })
            })
    }

    /// An output can open this request early, then use it only if the next
    /// command still asks for the same resource. No change of the playback clock.
    pub fn successor(&self, id: RequestId, position: Time) -> Option<String> {
        if self.stage != Stage::Ready
            || !self.wanted
            || self.timeline.show
            || self.timeline.length.is_none()
            || self.preferences.memory.is_some()
            || self.lanes.iter().any(|lane| {
                lane.track == Track::Audio
                    && lane
                        .ready(position)
                        .is_some_and(|ahead| ahead <= Time::ZERO)
            })
        {
            return None;
        }
        let path = self
            .lanes
            .iter()
            .find_map(|lane| lane.successor(id, position))?;
        (!self.avoided.iter().any(|r| r.path == path)).then_some(path)
    }

    /// Whether an output seeking ahead of its pictures can keep appending in place.
    /// A completed download may still be waiting for its last append.
    pub fn continues(&self, to: Time, held: &[Held], finishing: Option<(Time, Time)>) -> bool {
        self.stage == Stage::Ready
            && !self.timeline.show
            && self.timeline.length.is_some_and(|end| to < end)
            && held.len() == self.lanes.len()
            && self.lanes.iter().any(|lane| lane.track == Track::Video)
            && self.lanes.iter().all(|lane| {
                held.iter()
                    .find(|range| range.track == lane.track)
                    .is_some_and(|range| lane.continues(to, range, finishing))
            })
    }

    /// The host lets the clock run before [`Command::Run`], because the beginning of a
    /// segment is enough for that. Whoever has to stop after this gets no credit.
    pub fn runs(&mut self) {
        self.begun = true;
        self.lanes.iter_mut().for_each(|lane| lane.early = true);
    }

    /// Account for one event. `now` is any clock that never goes backwards.
    /// Answers to abandoned requests are ignored.
    pub fn handle(&mut self, event: Event<'_>, now: Duration) {
        if self.stage == Stage::Over {
            return;
        }
        self.outbox.now = now;
        for lane in &mut self.lanes {
            lane.forgive(now);
        }
        let result = self.apply(event, now).and_then(|()| self.advance(now));
        if let Err(error) = result {
            self.stage = Stage::Over;
            self.run(false);
            self.tell(Status::Failed);
            self.outbox.push(Command::Fail(error));
        }
    }

    fn apply(&mut self, event: Event<'_>, now: Duration) -> Result<(), Error> {
        match event {
            Event::Open { address, date } => {
                if self.stage == Stage::Idle {
                    self.stage = Stage::Opening;
                    self.address = address.to_owned();
                    self.date = Date::new(date, now);
                    self.reading = Some(Attempt::new(now));
                }
            }
            Event::Play => {
                self.wanted = true;
                self.wake(now);
                if self.status == Status::Ended {
                    self.seek(Time::ZERO, &[]);
                }
            }
            Event::Pause => self.wanted = false,
            Event::Rate(rate) => {
                self.tempo = Tempo::new(rate).unwrap_or(self.tempo);
                for lane in &mut self.lanes {
                    lane.tempo = self.tempo;
                }
            }
            Event::Seek { to, held } => {
                self.chosen = true;
                self.lanes.iter_mut().for_each(Lane::trust);
                self.wake(now);
                self.seek(to, held);
            }
            Event::Avoid(media) => self.avoided.push(media),
            Event::Preview(at) => self.previews.want(at, &mut self.outbox),
            Event::Prefer(preferences) => {
                for lane in &mut self.lanes {
                    lane.prefer(&preferences);
                }
                self.routes.elsewhere = preferences.alternatives;
                self.preferences = preferences;
            }
            Event::Select { track, quality } => {
                // The sound may have skipped what only this choice can show.
                let anew = !self.primed && self.lanes.iter().any(Lane::starts_late);
                let lane = self.lanes.iter_mut().find(|lane| lane.track == track);
                let other = lane.and_then(|lane| lane.pin(quality).then_some(lane));
                // Show the choice at once. A live stream has little to replace.
                if let Some(lane) = other
                    && self.stage == Stage::Ready
                    && self.timeline.length.is_some()
                {
                    let from = self.position;
                    if anew || lane.resumes(from).is_some() {
                        self.seek(from, &[]);
                        return Ok(());
                    }
                    lane.jump(from, Vec::new(), &mut self.outbox);
                    self.run(false);
                    self.outbox.push(Command::Replace { track, from });
                }
            }
            Event::Subtitle { track, delay } => {
                self.subtitles.choose(0, track, delay, &mut self.outbox);
            }
            Event::SecondSubtitle { track, delay } => {
                self.subtitles.choose(1, track, delay, &mut self.outbox);
            }
            Event::Inspected(answers) => self.inspected(answers, now)?,
            Event::Body { id, body, address } => self.received(id, body, address, now)?,
            Event::Stored {
                id,
                bytes,
                took,
                start,
            } => {
                // Setups and sound are small, so they tell how long every answer takes.
                self.throughput.observe_wait(took.wait);
                if self.previews.stored(id) {
                    return Ok(());
                }
                for key in &mut self.keys {
                    key.came(id);
                }
                for (at, lane) in self.lanes.iter_mut().enumerate() {
                    // The picture, or else the sound, is large enough to
                    // measure by.
                    lane.weigh(id, bytes.into());
                    if !lane.stored(id, start, &mut self.outbox) {
                        continue;
                    }
                    if at == 0 {
                        self.throughput.observe_answer(bytes, took.all, took.wait);
                    }
                    if let Some(late) = lane.learn() {
                        // What was listed too early has to leave the list.
                        if let Some(growing) = &mut self.growing
                            && late > self.date.late
                        {
                            growing.at = now;
                        }
                        self.date.late = late;
                    }
                }
            }
            Event::Started { id, start } => {
                for lane in &mut self.lanes {
                    lane.started(id, start);
                }
            }
            Event::Headless { id } => {
                for lane in &mut self.lanes {
                    lane.headless(id, &mut self.outbox, now)?;
                }
            }
            Event::Progress {
                id,
                bytes,
                total,
                took,
            } => {
                let progress = Progress { bytes, total, took };
                for lane in &mut self.lanes {
                    let spare = lane.spare(self.position, self.running, &self.throughput);
                    let speed = &mut self.throughput;
                    lane.reconsider(id, progress, spare, speed, &mut self.outbox, now)?;
                }
            }
            Event::Failed { id, failure } => {
                let out = &mut self.outbox;
                if self.subtitles.failed(id, failure, out, now)
                    || self.previews.failed(id, failure, out, now)
                    || self.routes.failed(id, failure, now)
                {
                    return Ok(());
                }
                // A track that needs it asks again.
                self.keys.retain(|key| !key.awaits(id));
                let slack = self.slack();
                if let Some(reading) = &mut self.reading
                    && reading.flight == Some(id)
                {
                    if self.preferences.alternatives && self.stage == Stage::Opening {
                        return Err(failure.into());
                    }
                    let again = reading.failed(failure, slack, now);
                    again.or_else(|_| reading.rest(failure, slack))?;
                }
                if let Some(survey) = &mut self.survey
                    && survey.failed(id, now)
                {
                    self.surveyed(now)?;
                }
                let least = self.cushion();
                let mut gone = false;
                for lane in &mut self.lanes {
                    let slack = lane.slack(self.position, self.wanted, self.running, least);
                    let (routes, before) = (&mut self.routes, lane.misses);
                    lane.failed(id, failure, slack, routes, &mut self.outbox, now)?;
                    gone |= before == 1 && lane.misses == 2;
                }
                // A segment that is still missing the second time can mean that the show is
                // over, and only a newer manifest tells that.
                if gone
                    && self.growing.is_some()
                    && let Some(reading) = &mut self.reading
                {
                    reading.at = reading.at.min(now);
                }
            }
            Event::Position(at) => {
                self.position = at.min(self.timeline.length.unwrap_or(Time::MAX));
                self.skipped = false;
            }
            // That was before it was sent elsewhere.
            Event::Starved { .. } if self.skipped => (),
            Event::Starved { next } => {
                // An output that is short of memory drops what it had from before
                // a seek. Load that again.
                let here = (self.position, self.position + HOLE);
                if self.lanes.iter().any(|lane| lane.has_kept(here))
                    && self.lanes.iter().all(|lane| lane.counts_on(self.position))
                {
                    self.seek(self.position, &[]);
                    return Ok(());
                }
                let last = |to: &Time| self.lanes.iter().all(|lane| lane.is_past(*to));
                if let Some(to) = next.filter(|to| *to > self.position).filter(last) {
                    self.skip(to);
                    return Ok(());
                }
                self.run(false);
                // An output may stop just short of the end.
                if let Some(length) = self.timeline.length
                    && self.lanes.iter().all(|lane| lane.ended)
                {
                    self.position = length;
                }
            }
            Event::Tick => (),
        }
        Ok(())
    }

    /// Leave out what one of the tracks lacks, as soon as there is something
    /// behind it.
    fn step_over(&mut self) {
        let from = self.position;
        // The position came too late to tell of a short one.
        let mut passed = false;
        for lane in &mut self.lanes {
            passed |= lane.pass(from);
        }
        let end = |at, early| {
            let ends = self.lanes.iter();
            ends.filter_map(|lane| lane.hole_at(at, early)).max()
        };
        // The next hole can begin where one ends. Go behind all of them at once.
        let mut to = end(from, Time::ZERO).unwrap_or(from);
        while let Some(later) = end(to, HOLE).filter(|_| to > from) {
            to = later;
        }
        let ready = |lane: &Lane| lane.ended || lane.counts_on(to);
        if (to > from || passed) && self.lanes.iter().all(ready) {
            self.skip(to);
        }
    }

    fn skip(&mut self, to: Time) {
        self.position = to;
        self.skipped = true;
        self.outbox.push(Command::Skip(to));
        for lane in &mut self.lanes {
            lane.pass(to);
        }
    }

    fn advance(&mut self, now: Duration) -> Result<(), Error> {
        if let Some(reading) = &mut self.reading
            && reading.due().is_some_and(|at| at <= now)
        {
            let (path, range) = (self.address.clone(), None);
            let from = Resource { path, range };
            let patience = self.preferences.alternatives.then_some(routes::SILENCE);
            self.outbox
                .fetch(reading, from, Purpose::Manifest, patience);
        }
        if let Some(survey) = &mut self.survey {
            survey.request(&mut self.outbox, now);
            self.surveyed(now)?;
        }
        if self.grows_at().is_some_and(|at| at <= now)
            && let Some(Growing { text, base, .. }) = self.growing.take()
        {
            // What does not fit any more is for the next reading to tell.
            let _ = self.read(text, base, now);
        }
        let picture = self.lanes.first().map(Lane::current);
        let pathway = picture.and_then(Rendition::pathway);
        let speed = self.throughput.rate();
        self.routes.update(pathway, speed, &mut self.outbox, now);
        if self.routes.take_change() {
            for lane in &mut self.lanes {
                lane.guide(&self.routes, &mut self.outbox);
            }
            self.subtitles.guide(&self.routes, &mut self.outbox);
        }
        // A live show has little in hand, and cannot always leave its first segment. It relies
        // on nothing but its own transfers.
        if self.throughput.is_expected() && self.lanes.iter().any(Lane::is_live) {
            self.throughput = Throughput::default();
            self.lanes.iter_mut().for_each(Lane::start_low);
        }
        for lane in &mut self.lanes {
            lane.read(&self.routes, &mut self.outbox, now)?;
        }
        let read = |lane: &Lane| lane.current().is_read();
        if self.stage == Stage::Listing && self.lanes.iter().all(read) {
            self.begin()?;
        }
        let (ahead, _) = self.room();
        let late = self.growing.as_ref().map(|_| self.date.late);
        for lane in &mut self.lanes {
            (lane.room, lane.late) = (ahead, late);
        }
        if self.stage == Stage::Ready {
            // An output has to know how long a show was before its tracks end.
            if self.timeline.show {
                self.measure();
            }
            loop {
                self.settle();
                self.recover();
                let going = self.lanes.iter().filter(|lane| !lane.ended).count();
                let seeking = self.lanes.iter().any(Lane::fetching_picture);
                for lane in &mut self.lanes {
                    if seeking && lane.sound_in_hand(self.position) {
                        continue;
                    }
                    let (speed, routes) = (&self.throughput, &self.routes);
                    let (avoided, keys) = (&self.avoided, &self.keys);
                    let out = &mut self.outbox;
                    lane.request(
                        self.position,
                        self.wanted,
                        speed,
                        routes,
                        avoided,
                        keys,
                        out,
                        now,
                    )?;
                }
                // The other track may have waited for one that is over now.
                if self.lanes.iter().filter(|lane| !lane.ended).count() == going {
                    break;
                }
            }
            self.measure();
            self.release();
            self.step_over();
            self.pace();
            let scene = Scene {
                position: self.position,
                length: self.timeline.length,
                clock: &self.clock,
                picture: self.lanes[0].current(),
            };
            self.subtitles.request(&scene, &mut self.outbox, now);
            let picture = (self.lanes[0].quality(), self.lanes[0].current());
            let (began, out) = (self.timeline.began, &mut self.outbox);
            self.dates.tell(picture, began, self.position, out);
            let qualities = (self.lanes[0].renditions(), self.lanes[0].current());
            self.previews.request(qualities, &self.routes, out, now);
        }
        Ok(())
    }

    /// Read what arrived.
    fn received(
        &mut self,
        id: RequestId,
        body: &[u8],
        address: &str,
        now: Duration,
    ) -> Result<(), Error> {
        let picture = self.lanes.first().map(Lane::current);
        let out = &mut self.outbox;
        if self
            .subtitles
            .received(id, body, address, picture, out, now)
        {
            return Ok(());
        }
        if self.routes.answered(id, body, address, now)
            || self.previews.received(id, body, address, now)
        {
            return Ok(());
        }
        if body.len() > MAX_MANIFEST_BYTES {
            return Err(Error::Media("The manifest is too large."));
        }
        // A stray byte in a name or a comment is no reason to refuse the rest.
        let text = String::from_utf8_lossy(body);
        if let Some(reading) = self.reading.take_if(|r| r.flight == Some(id)) {
            // The clock decides which live segments exist. Read it only once.
            let first = self.stage == Stage::Opening && dash::is_live(&text);
            let clocks = if first {
                dash::clocks(&text)
            } else {
                Vec::new()
            };
            self.throughput.observe_wait(now - reading.asked);
            self.survey = Some(Survey::new(&text, address, &clocks, reading, now));
            return self.surveyed(now);
        }
        if let Some(survey) = &mut self.survey
            && survey.answered(id, &text, &mut self.date, now)
        {
            return self.surveyed(now);
        }
        let least = self.cushion();
        for lane in &mut self.lanes {
            if let Some(asked) = lane.asked(id) {
                self.throughput.observe_wait(now - asked);
            }
            let slack = lane.slack(self.position, self.wanted, self.running, least);
            let routes = &mut self.routes;
            lane.listed(id, body, address, slack, routes, now)?;
        }
        Ok(())
    }

    /// Read the manifest once the time is known, and find out which of its
    /// formats the device decodes.
    fn surveyed(&mut self, now: Duration) -> Result<(), Error> {
        let done = |survey: &mut Survey| survey.is_complete(&mut self.date, now);
        let Some(survey) = self.survey.take_if(done) else {
            return Ok(());
        };
        let Survey {
            text,
            base,
            mut reading,
            ..
        } = survey;
        let read = self.read(text, base, now);
        let retry = !self.preferences.alternatives || self.stage != Stage::Opening;
        if retry
            && matches!(read, Err(Error::Media(_)))
            && reading.failed(Failure::Damaged, self.slack(), now).is_ok()
        {
            self.reading = Some(reading);
            return Ok(());
        }
        read
    }

    /// How long nobody would notice that nothing arrives.
    fn slack(&self) -> Time {
        let least = self.cushion();
        let slack = |lane: &Lane| lane.slack(self.position, self.wanted, self.running, least);
        self.lanes.iter().map(slack).min().unwrap_or_default()
    }

    /// When a manifest lists more than it did, unless a newer one is about to replace it.
    fn grows_at(&self) -> Option<Duration> {
        let growing = self.growing.as_ref().filter(|_| self.reading.is_some());
        growing.map(|growing| growing.at)
    }

    fn read(&mut self, text: String, base: String, now: Duration) -> Result<(), Error> {
        let offer = if text.trim_start_matches('\u{feff}').starts_with("#EXTM3U") {
            let read = hls::substitute(&text, &base, &hls::Variables::new());
            let (read, variables) = read.map_err(Error::Media)?;
            let variables = Arc::new(variables);
            let licences = self.preferences.licences;
            match hls::parse_with_keys(&read, licences).map_err(failed_reason)? {
                hls::Manifest::Master(variants, extras) => {
                    self.preferred = extras.start;
                    if let Some(hls::Steering { server, pathway }) = extras.steering
                        && let Some(server) = address::follow(&base, &server.path)
                    {
                        self.routes.steer(server, &pathway, false, now);
                    }
                    self.introduce(extras.data, &base);
                    let mut pathways = variants.iter().map(|variant| &variant.pathway);
                    let first = pathways.next();
                    let spare = pathways.any(|other| Some(other) != first);
                    self.unlock(&extras.keys, &base, spare, now);
                    Offer::Hls {
                        variants,
                        variables,
                        base,
                        previews: extras.previews,
                    }
                }
                hls::Manifest::Media(window) => {
                    self.preferred = window.start.filter(|_| window.refresh.is_none());
                    // Only its own text has the variables, so read it as one
                    // that has not been there.
                    let mut list = Playlist::new(base.clone(), Arc::default(), licences);
                    list.renew(window, &base, now)?;
                    self.previews.adopt(Some(open::alone(base)));
                    return self.adopt(open::single(list));
                }
            }
        } else {
            let date = self.date;
            let elapsed = |from: &str| Some(date.at(now)? - hls::date(from)?);
            let manifest = dash::parse_at(&text, self.preferences.licences, elapsed);
            let manifest = Box::new(manifest.map_err(|reason| match reason {
                dash::PROTECTED => missing("encrypted DASH"),
                dash::REMOTE => missing("DASH with periods on another server"),
                dash::UNKNOWN => missing("DASH with an unknown essential property"),
                _ => Error::Media(reason),
            })?);
            let periods = manifest.periods.iter();
            let mut all = periods.flat_map(|p| p.video.iter().chain(&p.audio));
            if all.any(|r| r.segments.is_empty() && r.index_range.is_none()) {
                return Err(Error::Media("The manifest lists no segments."));
            }
            if let Some((server, pathway)) = &manifest.steering
                && let Some(server) = address::follow(&base, server)
            {
                self.routes.steer(server, pathway, true, now);
            }
            self.growing = manifest.grows.map(|wait| {
                let wait = Duration::try_from_secs_f64(wait.as_seconds()).unwrap_or_default();
                Growing {
                    text,
                    base: base.clone(),
                    at: now + wait + LATE,
                }
            });
            Offer::Dash { manifest, base }
        };
        let mut unknown = offer.formats();
        if unknown.is_empty() && matches!(offer, Offer::Dash { .. }) {
            return Err(Error::Media("The manifest has no video or audio."));
        }
        unknown.retain(|format| self.formats.iter().all(|(known, _)| known != format));
        if !unknown.is_empty() {
            self.outbox.push(Command::Inspect(unknown.clone()));
        }
        self.offer = Some((offer, unknown));
        self.offered(now)
    }

    /// Tell what a master playlist says about the stream.
    fn introduce(&mut self, mut data: Vec<SessionData>, base: &str) {
        for file in data.iter_mut().filter_map(|data| data.file.as_mut()) {
            // One that leads nowhere is for the application to complain about.
            if let Some(address) = address::follow(base, &file.address) {
                file.address = address;
            }
        }
        if !data.is_empty() {
            self.outbox.push(Command::SessionData(data));
        }
    }

    /// Ask for the keys of a stream while its playlists are on their way. With more of
    /// them nobody knows which ones the viewer needs. The tracks share them, so with a
    /// `spare` server they are as impatient as a track is.
    fn unlock(&mut self, keys: &[SessionKey], base: &str, spare: bool, now: Duration) {
        let mut boxes = Vec::new();
        let mut plain = Vec::new();
        for key in keys {
            match key {
                SessionKey::System(data) => boxes.push(data),
                SessionKey::Plain(key) => plain.extend(address::follow(base, &key.path)),
            }
        }
        let system = |data: &[u8]| data.get(12..28).map(<[u8]>::to_vec);
        for data in &boxes {
            if boxes
                .iter()
                .filter(|other| system(other) == system(data))
                .count()
                == 1
            {
                self.outbox.push(Command::Licence(data.to_vec()));
            }
        }
        // Sound and picture can have one each.
        if plain.len() <= 2 {
            let patience = (self.routes.elsewhere || spare).then_some(routes::SILENCE);
            let keys = plain.into_iter().map(|path| {
                let mut need = Need::new(Resource { path, range: None }, now);
                need.fetch(Purpose::Key, patience, &mut self.outbox);
                need
            });
            self.keys = keys.collect();
        }
    }

    fn inspected(&mut self, answers: &[bool], now: Duration) -> Result<(), Error> {
        if let Some((_, unknown)) = &mut self.offer {
            let answers = answers.iter().copied().chain(std::iter::repeat(false));
            self.formats.extend(unknown.drain(..).zip(answers));
        }
        self.offered(now)
    }

    /// Settle on the qualities that this device can play.
    fn offered(&mut self, now: Duration) -> Result<(), Error> {
        let Some((mut offer, _)) = self.offer.take_if(|(_, unknown)| unknown.is_empty()) else {
            return Ok(());
        };
        if let Some(service) = offer.service() {
            let timeline = &mut self.timeline;
            let origin = *timeline.origin.get_or_insert(service.earliest);
            // One that ended before it began has nothing to show.
            let length = service.length.map(|end| end - origin);
            timeline.length = length.map(|length| length.max(Time::ZERO));
            let window = service.window;
            timeline.window = window.map(|(start, end)| (start - origin, end - origin));
            timeline.delay = service.delay;
            timeline.least = service.least;
            timeline.began = service.began.map(|began| began + origin);
            match service.refresh {
                Some(refresh) => {
                    // The same text once more is no reason to wait longer for the next one.
                    self.reading
                        .get_or_insert_with(|| Attempt::new(now + refresh));
                }
                None => self.reading = None,
            }
            if let (Some(moved), Offer::Dash { base, .. }) = (service.location, &offer) {
                self.address = open::absolute(base, &moved)?;
            }
        }
        let formats = &self.formats;
        let plays = |mime: &String| formats.iter().any(|(format, ok)| format == mime && *ok);
        let origin = self.timeline.origin.unwrap_or_default();
        self.dates.list(offer.messages(origin));
        let mut subtitles = offer.subtitles(origin);
        let previews = offer.previews(origin, plays);
        let lanes = offer.lanes(origin, plays, &self.preferences)?;
        // Leave out what only pictures carry that this device does not play.
        subtitles.retain(|track| {
            let pictures = || lanes.iter().flat_map(|(_, all)| all);
            let carried = |group| pictures().any(|r| r.quality.captions == Some(group));
            track.info.inside.is_none_or(|inside| carried(inside.group))
        });
        if self.subtitles.adopt(subtitles) && self.stage == Stage::Ready {
            self.outbox.push(Command::Subtitles(self.subtitles.list()));
        }
        self.previews.adopt(previews);
        self.adopt(lanes)
    }

    /// Start with these tracks, or go on with a newer list of their segments.
    fn adopt(&mut self, lanes: Vec<(Track, Vec<Rendition>)>) -> Result<(), Error> {
        self.routes.check();
        if self.lanes.is_empty() {
            let lanes = lanes.into_iter();
            let (preferences, tempo, speed) = (&self.preferences, self.tempo, &self.throughput);
            let lanes =
                lanes.map(|(track, list)| Lane::new(track, list, preferences, tempo, speed));
            self.lanes = lanes.collect();
            self.stage = Stage::Listing;
            return Ok(());
        }
        let tracks = lanes.iter().map(|(track, _)| *track);
        if !tracks.eq(self.lanes.iter().map(|lane| lane.track)) {
            return Err(Error::Media("The tracks of a live stream changed."));
        }
        let mut news = false;
        for (lane, (_, list)) in self.lanes.iter_mut().zip(lanes) {
            news |= lane.renew(list, &self.preferences, &mut self.outbox);
        }
        if news && self.stage == Stage::Ready {
            self.announce();
        }
        Ok(())
    }

    fn announce(&mut self) {
        let qualities = |track| {
            let lane = self.lanes.iter().find(|lane| lane.track == track);
            lane.map_or_else(Vec::new, Lane::qualities)
        };
        self.outbox.push(Command::Announce {
            video: qualities(Track::Video),
            audio: qualities(Track::Audio),
        });
    }

    /// Announce what there is to play and start loading it.
    fn begin(&mut self) -> Result<(), Error> {
        self.stage = Stage::Ready;
        self.announce();
        self.outbox.push(Command::Subtitles(self.subtitles.list()));
        let [picture, others @ ..] = self.lanes.as_mut_slice() else {
            return Err(Error::Media("There is nothing to play."));
        };
        let start = if !picture.current().is_live() {
            // An HLS master does not state a length. The picture decides.
            let length = picture.current().end();
            let length = *self.timeline.length.get_or_insert(length);
            let preferred = self.preferred.filter(|_| !self.chosen);
            preferred.map(|at| {
                let from_end = at < Time::ZERO;
                at + if from_end { length } else { Time::ZERO }
            })
        } else if picture.current().playlist().is_some() {
            let sound = others.first_mut().map(Lane::current_mut);
            let start = picture.current().join(sound)?;
            // The key picture that decoding needs can lie a whole segment further back.
            let behind = picture.current().end() - start;
            let wanted = picture.current().hold_back();
            self.timeline.delay = wanted.map_or(behind, |wanted| wanted.min(behind));
            Some(start)
        } else {
            let (start, end) = self.window().unwrap_or_default();
            let target = (end - self.timeline.delay).max(start);
            let picture = self.lanes[0].current();
            let segment = picture.start_of(picture.entry(target));
            Some(segment.unwrap_or(target).max(start))
        };
        self.seek(start.unwrap_or(self.position), &[]);
        Ok(())
    }

    /// What a viewer of a live stream can go to: whatever all tracks have.
    fn window(&self) -> Option<(Time, Time)> {
        let lanes = self.lanes.iter().map(|lane| lane.current().replay());
        let mut windows = lanes.chain(self.timeline.window.map(Some));
        let first = windows.next()??;
        windows.try_fold(first, |(start, end), window| {
            let (from, to) = window?;
            Some((start.max(from), end.min(to)))
        })
    }

    /// Where a stream with a known end starts. One that was live can have lost
    /// what came first.
    fn oldest(&self, window: Option<(Time, Time)>) -> Time {
        let start = window.filter(|_| self.timeline.delay > Time::ZERO);
        start.map_or(Time::ZERO, |(start, _)| start.max(Time::ZERO))
    }

    /// Keep track of how far a live stream has come.
    fn measure(&mut self) {
        let live = self.lanes.iter().any(|lane| lane.current().is_live());
        if !live && self.timeline.length.is_none() {
            let picture = self.lanes.first();
            let end = picture.map(|lane| lane.current().end());
            self.timeline.length = end.map(|end| end.max(Time::ZERO));
        }
        let (start, end) = match (self.timeline.length, self.window()) {
            (Some(length), window) => (self.oldest(window).min(length), length),
            (None, Some((start, end))) if start.max(Time::ZERO) < end => {
                (start.max(Time::ZERO), end)
            }
            // The lists of the tracks have yet to meet.
            (None, _) => return,
        };
        let wanted = self.preferences.distance;
        let distance = wanted.map(|distance| distance.max(self.timeline.least));
        let distance = distance.unwrap_or(self.timeline.delay);
        self.timeline.show |= live;
        let now = (start, end, live, distance);
        if self.timeline.told.replace(now) != Some(now) {
            self.outbox.push(Command::Timeline {
                start,
                end,
                live,
                distance,
            });
        }
    }

    /// How much of what plays now there is memory for, ahead of the position and behind it.
    fn room(&self) -> (Time, Time) {
        let Some(memory) = self.preferences.memory else {
            return (Time::MAX, Time::MAX);
        };
        let costs = |lane: &Lane| lane.current().quality.bandwidth;
        let costs = self.lanes.iter().map(costs);
        memory.lasts(costs.fold(0, u64::saturating_add))
    }

    /// Applications choose the length of a replay for shows only.
    fn history(&self) -> History {
        let history = if self.timeline.show {
            self.preferences.history
        } else {
            History::default()
        };
        let (_, behind) = self.room();
        history.within(behind)
    }

    /// Let go of what the viewer has long seen.
    fn release(&mut self) {
        // An output that has everything would open again for more.
        let ended = self.lanes.iter().all(|lane| lane.ended);
        let until = self
            .history()
            .release(self.position, self.timeline.released);
        if let Some(until) = until.filter(|_| !ended) {
            self.timeline.released = until;
            self.outbox.push(Command::Release(until));
        }
    }

    /// Go on from the oldest media that a live service still has, once everything
    /// before is played.
    fn recover(&mut self) {
        let least = self.cushion();
        let dry = |lane: &Lane| lane.is_lost() && !lane.holds(self.position, least);
        if self.lanes.iter().any(dry)
            && let Some((start, _)) = self.window()
        {
            // The window keeps moving. Do not stay right in front of its start,
            // unless that is where the viewer wants to be.
            let mut lost = self.lanes.iter().filter(|lane| dry(lane));
            let wanted = lost.all(Lane::is_misplaced);
            let safe = if wanted {
                start
            } else {
                start + self.timeline.delay
            };
            let hole = self.lanes.iter().filter_map(Lane::hole).max();
            if let Some(end) = hole {
                self.lanes.iter_mut().for_each(|l| l.give_up_until(end));
            }
            match hole {
                // This can be closer to live than a viewer may go, but nothing is there.
                Some(end) => self.go(end, &[]),
                None => self.seek(safe, &[]),
            }
        }
    }

    /// Hand segments to the output. The picture places a recording that
    /// both tracks are about to reach, and the sound waits for it.
    fn settle(&mut self) {
        for at in 0..self.lanes.len() {
            // The sound of a live list lies where it does by estimate, so it can
            // start with the show although the picture starts with the ad.
            let first = self.lanes[0].begins_with().filter(|_| at > 0);
            let lane = &mut self.lanes[at];
            if first.is_some_and(|first| lane.starts_early(first, &mut self.outbox)) {
                continue;
            }
            let recording = self.lanes[at].unplaced(&mut self.clock);
            let waits = recording.is_some_and(|recording| {
                let low = !self.lanes[at].holds(self.position, self.cushion());
                let mut before = self.lanes[..at].iter();
                before.any(|lane| lane.may_place(recording, self.position, low))
            });
            if !waits {
                self.lanes[at].append(&mut self.clock, &mut self.outbox);
            }
            self.lanes[at].proceed();
        }
    }

    /// What may stay in the output when the viewer goes somewhere else. Media of
    /// one recording can go back to where it was, but another one may have to be
    /// joined anew.
    fn keep(&self, held: &[Held]) -> Option<(Time, Time)> {
        if !self.lanes.iter().all(Lane::is_steady) {
            return None;
        }
        let from = self.history().since(self.position).max(Time::ZERO);
        let mut keep = (from, self.position + AHEAD);
        // Viewers go back to where they were, so what lies further away stays as well as
        // long as there is memory for it. The closest comes first.
        let distance = |held: &Held| {
            let distance = (keep.0 - held.until).max(held.from - keep.1);
            order::moment(distance)
        };
        let mut others = held.to_vec();
        order::sort_by_key(&mut others, distance);
        for other in others {
            let wider = (keep.0.min(other.from), keep.1.max(other.until));
            if self.weight(held, wider) <= self.spare() {
                keep = wider;
            }
        }
        let is_kept = |held: &Held| held.from < keep.1 && keep.0 < held.until;
        held.iter().any(is_kept).then_some(keep)
    }

    /// About how many bytes an output has in a stretch.
    fn weight(&self, held: &[Held], (from, until): (Time, Time)) -> f64 {
        let weight = |held: &Held| {
            let lane = self.lanes.iter().find(|lane| lane.track == held.track);
            let length = held.until.min(until) - held.from.max(from);
            let rate = lane.map_or(0, Lane::bandwidth) as f64 / 8.;
            length.max(Time::ZERO).as_seconds() * rate
        };
        held.iter().map(weight).sum()
    }

    /// How many bytes may stay in the output over a seek. As much as may lie behind the
    /// position, because the player loads all that belongs ahead of it once more.
    fn spare(&self) -> f64 {
        self.preferences.memory.map_or(SPARE, Memory::behind) as f64
    }

    fn seek(&mut self, to: Time, held: &[Held]) {
        self.position = to.max(Time::ZERO);
        if self.stage != Stage::Ready {
            return; // Remembered as the place to start.
        }
        let (start, end) = match (self.timeline.length, self.window()) {
            (Some(length), window) => (self.oldest(window), length),
            // Nobody can be closer to live than the stream allows.
            (None, Some((start, end))) => (start, end - self.timeline.delay),
            (None, None) => (Time::ZERO, self.position),
        };
        self.go(self.position.min(end).max(start).max(Time::ZERO), held);
    }

    fn go(&mut self, to: Time, held: &[Held]) {
        self.position = to;
        // Where a track has nothing to show, go on after that.
        let resumes = |at| self.lanes.iter().filter_map(move |lane| lane.resumes(at));
        while let Some(later) = resumes(self.position).max() {
            self.position = later;
        }
        (self.primed, self.begun) = (false, false);
        self.skipped = false;
        self.run(false);
        self.clock.restart();
        self.dates.restart();
        let keep = self.keep(held);
        // What is behind the new place counts from here, also after a way back. What stays
        // from long before that goes with the next batch.
        let since = self.history().since(self.position).max(Time::ZERO);
        self.timeline.released = keep.map_or(self.position, |_| since);
        for lane in &mut self.lanes {
            let held = held.iter().filter(|held| held.track == lane.track);
            let held = keep.into_iter().flat_map(|(from, until)| {
                let held = held.clone();
                held.map(move |held| (held.from.max(from), held.until.min(until)))
            });
            lane.jump(self.position, held.collect(), &mut self.outbox);
        }
        let to = self.position;
        self.outbox.push(Command::Flush { to, keep });
    }

    /// How much must be ready for the clock to run. Close to live there is never
    /// much. It starts with twice of what has to remain, or it stops again at once.
    fn cushion(&self) -> Time {
        let mut start = START.max(self.reserve + self.reserve);
        if self.timeline.length.is_none() {
            let delay = self.timeline.delay;
            // Who had to stop is further back, and would stop again at once with so little.
            start = start.min(if self.begun { delay } else { delay.half() });
        }
        if self.running {
            self.reserve.min(start.half()).max(EMPTY)
        } else {
            start
        }
    }

    /// The viewer does something, so ask again for what nobody asked for any more.
    fn wake(&mut self, now: Duration) {
        self.reading.iter_mut().for_each(|r| r.wake(now));
        self.lanes.iter_mut().for_each(|lane| lane.wake(now));
    }

    /// A segment that is on its way has so many bytes.
    ///
    /// A host can say so as soon as it knows, because what a service tells about its
    /// bandwidth can be wrong.
    pub fn weigh(&mut self, id: RequestId, bytes: u64) {
        self.lanes.iter_mut().for_each(|lane| lane.weigh(id, bytes));
    }

    /// Bits per second of what is loaded now.
    pub fn bandwidth(&self) -> u64 {
        let lanes = self.lanes.iter().map(Lane::bandwidth);
        lanes.fold(0, u64::saturating_add)
    }

    /// Whether the clock can start with what is here, because the rest comes in time.
    fn can_begin(&self, reserve: Time) -> bool {
        let ready = self
            .lanes
            .iter()
            .filter_map(|lane| lane.ready(self.position));
        let media = reserve.as_seconds() * self.tempo.0.max(1.);
        let bits = media * self.bandwidth() as f64;
        let requests = self.lanes.first().map_or(1., |lane| lane.requests(media));
        let next = self.throughput.takes(bits, requests);
        let next = next.filter(|_| bits > 0.);
        let least = self.reserve + self.reserve;
        let begins = |ready| ready >= least && start::can_begin(ready, reserve, self.tempo.0, next);
        ready.min().is_none_or(begins)
    }

    /// Decide whether the clock may run.
    fn pace(&mut self) {
        let least = self.cushion();
        let holds = |lane: &Lane| lane.holds(self.position, least);
        // Whoever had to stop gets no credit. Neither does another quality, because its
        // decoder has to catch up first, nor a service that lacks something. What an output
        // kept over a seek says nothing about the network, which can be another one now. A
        // live show has nothing further ahead that could make up for a stall.
        let soon = (self.position, self.position + least);
        let lacks = |lane: &Lane| lane.is_lacking() || lane.has_kept(soon);
        let film = self.timeline.length.is_some() && !self.lanes.iter().any(lacks);
        let credit = film && !self.begun;
        // The end of a lane can lie beyond a gap. Wait for step_over to move both
        // tracks together before starting the clock there.
        let missing = |lane: &Lane| lane.hole_at(self.position, Time::ZERO).is_some();
        let ready = !self.lanes.iter().any(missing)
            && (self.lanes.iter().all(holds) || credit && self.can_begin(least));
        let length = self.timeline.length;
        let over = length.is_some_and(|length| self.position >= length);
        self.primed |= ready;
        self.run(self.wanted && ready && !over);
        self.tell(match (over, self.running, self.wanted, self.primed) {
            (true, ..) => Status::Ended,
            (_, true, ..) => Status::Playing,
            (_, _, true, _) => Status::Buffering,
            (_, _, _, true) => Status::Paused,
            _ => Status::Loading,
        });
    }

    fn run(&mut self, running: bool) {
        if self.running != running {
            self.running = running;
            self.begun |= running;
            self.outbox
                .push(if running { Command::Run } else { Command::Hold });
        }
    }

    fn tell(&mut self, status: Status) {
        if self.status != status {
            self.status = status;
            self.outbox.push(Command::Status(status));
        }
    }
}
