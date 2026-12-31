//! What a manifest offers: qualities, and the segments of each.

use super::{DateRange, Error, Quality, routes::Route};
use crate::{
    adaptive::{MAX_SEGMENTS, Resource, Segment, dash, hls, smooth},
    address,
    time::Time,
};
use std::{sync::Arc, time::Duration};

/// Playlists of one stream round the same moment this far apart.
pub(super) const APART: Time = Time::from_millis(10);
/// Sums of rounded lengths differ by this much.
pub(super) const ROUNDING: Time = Time::from_millis(1);
/// Media is missing where one segment starts this long after another one ends.
/// Outputs play on across less.
pub(super) const HOLE: Time = Time::from_millis(100);

/// A live list that has not changed for at least this long is not live.
const STUCK: Duration = Duration::from_secs(5);

/// A list with news is not read again before this.
const BRIEF: Time = Time::from_millis(100);

/// One quality from the start of the presentation to its end.
pub(super) struct Rendition {
    pub quality: Quality,
    /// In presentation order, and at the same positions in every quality.
    pub parts: Vec<Part>,
    /// Every place that has it, and which of them is in use.
    pub routes: Vec<Route>,
    pub route: usize,
    /// The start of every segment that a film turned out to lack, and when to look
    /// for it again.
    pub absent: Vec<(Time, Duration)>,
}

/// A stretch of one quality with one list of segments.
pub(super) struct Part {
    /// Where it begins on the presentation timeline.
    pub start: Time,
    pub mime: String,
    pub list: List,
}

pub(super) enum List {
    Dash {
        /// What the references of its segments start from.
        base: String,
        index: Box<dash::Index>,
        /// Where the file lists its segments, until that was read.
        unread: Option<Resource>,
        /// More segments follow in the next manifest.
        open: bool,
        /// The last one can still be recording.
        growing: bool,
    },
    Hls(Box<Playlist>),
}

/// Names a segment of a rendition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub part: usize,
    pub segment: usize,
}

/// A segment with everything needed to load it and to place it.
pub(super) struct Item {
    /// Its times are on the presentation timeline.
    pub segment: Segment,
    pub mime: String,
    /// The start of its part, because a part has decoder setups of its own.
    pub part: Time,
    /// What to add to its media times. HLS does not say.
    pub shift: Option<Time>,
    pub setup: Option<Resource>,
    pub media: Resource,
    pub setup_lock: Option<Locked>,
    pub media_lock: Option<Locked>,
    /// Whether it can still be recording.
    pub growing: bool,
}

/// What opens an encrypted object.
pub(super) struct Locked {
    pub key: Resource,
    pub iv: [u8; 16],
}

/// An HLS playlist, which is read when its quality is first wanted.
pub(super) struct Playlist {
    address: String,
    variables: Arc<hls::Variables>,
    /// Whether the host can get licences for protected media.
    licences: bool,
    read: Option<Snapshot>,
    /// What was read is from another server than what will be loaded.
    moved: bool,
}

/// A playlist as it was when it was last read.
struct Snapshot {
    /// Where it finally came from.
    base: String,
    /// Its segments lie on the presentation timeline.
    window: hls::Window,
    /// The first segment from which decoding can run to the end.
    first: Option<usize>,
    at: Duration,
    /// Whether it differs from the one before.
    news: bool,
    /// When it last did.
    fresh: Duration,
    /// For a server that sends only what changed.
    text: Option<String>,
}

impl Playlist {
    pub fn new(address: String, variables: Arc<hls::Variables>, licences: bool) -> Self {
        Self {
            address,
            variables,
            licences,
            read: None,
            moved: false,
        }
    }

    /// Ask for the last published part on the first read of another quality.
    /// A report can name the address, never choose it.
    pub fn reported(&self, current: &Self, now: Duration) -> Option<String> {
        let read = current.read.as_ref()?;
        let window = &read.window;
        if self.read.is_some()
            || current.moved
            || window.blocking.is_none()
            || now.saturating_sub(read.fresh) > window.refresh? * 3
        {
            return None;
        }
        let (_, number, part) = window.reports.iter().find(|(uri, _, _)| {
            address::follow(&read.base, &uri.path).as_ref() == Some(&self.address)
        })?;
        let query = [
            ("_HLS_msn", number.to_string()),
            ("_HLS_part", part.to_string()),
        ];
        Some(address::with_query(&self.address, &query))
    }

    /// Where to read it, and whether that asks for more than the plain list: to
    /// answer once the next segment exists, or to leave out what is known.
    pub fn request(&self, plain: bool, now: Duration) -> (String, bool) {
        let Some(read) = self.read.as_ref().filter(|_| !plain && !self.moved) else {
            return (self.address.clone(), false);
        };
        let mut parameters = Vec::new();
        if let Some((number, part)) = read.window.blocking {
            parameters.push(("_HLS_msn", number.to_string()));
            parameters.push(("_HLS_part", part.to_string()));
        }
        let recent = |limit: Duration| now.saturating_sub(read.at) < limit / 2;
        if read.text.is_some() && read.window.skip_until.is_some_and(recent) {
            parameters.push(("_HLS_skip", "YES".to_owned()));
        }
        let more = !parameters.is_empty();
        (address::with_query(&self.address, &parameters), more)
    }

    /// Take in a new text. False if a server left out more than is known, so that
    /// the list must be read whole.
    pub fn accept(&mut self, text: &str, address: &str, now: Duration) -> Result<bool, Error> {
        let before = self.read.as_ref();
        let full;
        let source = if text.contains("#EXT-X-SKIP:") {
            let previous = before.and_then(|read| read.text.as_deref());
            match previous.and_then(|previous| hls::complete(previous, text)) {
                Some(whole) => full = whole,
                None => return Ok(false),
            }
            &full
        } else {
            text
        };
        let read = hls::substitute(source, address, &self.variables);
        let (read, _) = read.map_err(Error::Media)?;
        let manifest = hls::parse_with_keys(&read, self.licences).map_err(super::failed_reason)?;
        let hls::Manifest::Media(window) = manifest else {
            return Err(Error::Media("Nested HLS master playlist."));
        };
        self.renew(window, address, now)?;
        if let Some(read) = &mut self.read {
            let partial = read.window.skip_until.is_some();
            read.text = partial.then(|| source.to_owned());
        }
        Ok(true)
    }

    /// Continue the timeline of the snapshot before.
    pub fn renew(
        &mut self,
        mut window: hls::Window,
        address: &str,
        now: Duration,
    ) -> Result<(), Error> {
        if window.segments.is_empty() {
            return Err(Error::Media("The playlist has no segments."));
        }
        restore_gaps(&mut window);
        let mut news = true;
        if self.moved {
            let anchor = self.read.as_ref().map(|read| read.joins(&window, now));
            for segment in &mut window.segments {
                segment.start += anchor.unwrap_or_default();
            }
        } else if let Some(read) = &mut self.read
            && let Some(last) = read.window.segments.last()
        {
            let next = window.segments.iter().find(|s| s.number >= last.number);
            // A stale cache can answer with an older list than before.
            let tail = window.segments.last();
            let older = tail.is_some_and(|tail| {
                let parts = tail.part.zip(last.part);
                (tail.number, tail.epoch) == (last.number, last.epoch)
                    && parts.is_some_and(|(new, old)| new.index < old.index)
            });
            let Some(next) = next.filter(|_| !older) else {
                read.at = now;
                read.news = false;
                return Ok(());
            };
            // Both lists have the last segment. An unfinished one can have become
            // a whole one since. After a long silence count what is missing.
            let segments = &read.window.segments;
            let anchor = if next.number == last.number {
                let first = segments.partition_point(|s| s.number < last.number);
                segments[first].start - next.start
            } else {
                let listed = last.number - segments[0].number + 1;
                let missed = next.number - last.number - 1;
                let length = (end(last) - segments[0].start).as_seconds() / listed as f64;
                let missed = Time::from_seconds(length * missed as f64).unwrap_or_default();
                end(last) + missed - next.start
            };
            news = tail.is_some_and(|tail| (tail.number, tail.part) != (last.number, last.part))
                || window.refresh.is_none();
            for segment in &mut window.segments {
                segment.start += anchor;
            }
        }
        // An unfinished segment can depend on one that is no longer listed.
        // Decoding cannot reach back across a change of clocks for it.
        let (mut first, mut epoch) = (None, None);
        for (at, segment) in window.segments.iter().enumerate() {
            if independent(segment) {
                first.get_or_insert(at);
            } else if epoch != Some(segment.epoch) {
                first = None;
            }
            epoch = Some(segment.epoch);
        }
        window.skip_until = window.skip_until.filter(|_| window.refresh.is_some());
        let before = self.read.as_ref().filter(|_| !news);
        let fresh = before.map_or(now, |read| read.fresh);
        self.moved = false;
        self.read = Some(Snapshot {
            base: address.to_owned(),
            window,
            first,
            at: now,
            news,
            fresh,
            text: None,
        });
        Ok(())
    }

    /// Read it from another server from now on.
    fn follow(&mut self, address: &str) {
        address.clone_into(&mut self.address);
        self.moved = self.read.is_some();
    }

    /// Whether its server stopped working on a live list, although it answers.
    pub fn is_stuck(&self, now: Duration) -> bool {
        self.read.as_ref().is_some_and(|read| {
            let delay = read.window.refresh.unwrap_or(Duration::MAX);
            now.saturating_sub(read.fresh) > delay.saturating_mul(2).max(STUCK)
        })
    }

    /// Start over. The timeline of a list that is read again later may have moved.
    pub fn forget(&mut self) {
        self.read = None;
        self.moved = false;
    }

    /// When it was last read, if its server really waits for news. Some promise
    /// it and answer at once with what is known.
    pub fn paced(&self) -> Option<Duration> {
        let read = self.read.as_ref().filter(|read| read.news)?;
        read.window.blocking.map(|_| read.at)
    }

    /// When it was last read.
    pub fn read_at(&self) -> Option<Duration> {
        self.read.as_ref().map(|read| read.at)
    }

    pub fn window(&self) -> Option<&hls::Window> {
        self.read.as_ref().map(|read| &read.window)
    }

    /// The date at position zero, as one of the dates in the list says it.
    fn dated(&self, at: usize) -> Option<Time> {
        let &(number, date) = self.window()?.dates.get(at)?;
        let segments = self.segments();
        let first = segments.partition_point(|s| s.number < number);
        Some(date - segments.get(first)?.start)
    }

    fn segments(&self) -> &[Segment] {
        self.window().map_or(&[], |window| &window.segments)
    }

    /// When a live playlist should be read again.
    fn due(&self) -> Option<Duration> {
        let read = self.read.as_ref()?;
        let delay = read.window.refresh?;
        // A list that has not changed is about to.
        if !read.news {
            return Some(read.at + delay / 2);
        }
        // The next segment takes as long as the last one did.
        let last = read.window.segments.last()?.duration.max(BRIEF);
        let last = Duration::try_from_secs_f64(last.as_seconds()).unwrap_or(delay);
        Some(read.at + delay.min(last))
    }

    /// The distance from the live edge that the service asks for, if it lists parts and
    /// names no place to start.
    fn hold_back(&self) -> Option<Time> {
        let window = self.window().filter(|window| window.start.is_none());
        window?.hold_back
    }

    /// Correct where the whole list lies, once its media shows.
    fn shift(&mut self, by: Time) {
        let segments = self.read.as_mut().map(|read| &mut read.window.segments);
        for segment in segments.into_iter().flatten() {
            segment.start += by;
        }
    }

    /// Where a viewer who follows the live edge joins.
    fn join(&self) -> usize {
        let segments = self.segments();
        let Some(window) = self.window() else {
            return 0;
        };
        let end = segments.last().map_or(Time::ZERO, end);
        let mut next = if let Some(delay) = window.hold_back {
            let target = locate(segments, end - delay);
            let mut before = segments[..=target.min(segments.len() - 1)].iter();
            let before = before.rposition(independent);
            before.or_else(|| segments.iter().position(independent))
        } else {
            // Three segments, or more if the server asks for it.
            let usual = segments.len().saturating_sub(3);
            let distance = |distance| locate(segments, end - distance).min(usual);
            Some(window.distance.map_or(usual, distance))
        }
        .unwrap_or(0);
        // Joining later than the usual distance would starve playback.
        if let Some(offset) = window.start {
            let from = if offset < Time::ZERO { end } else { Time::ZERO };
            let wish = locate(segments, (from + offset).max(Time::ZERO));
            next = next.min(random_access(segments, wish));
        }
        let first = self.read.as_ref().and_then(|read| read.first);
        next.max(first.unwrap_or(0))
    }
}

impl Snapshot {
    /// How far to move the same playlist from another server, so that it
    /// continues this one.
    fn joins(&self, other: &hls::Window, now: Duration) -> Time {
        let mine = &self.window.segments;
        // Films start at zero everywhere, whatever their numbers.
        if self.window.refresh.is_none() && other.refresh.is_none() {
            return Time::ZERO;
        }
        let common = other.segments.iter().find_map(|theirs| {
            let at = mine.partition_point(|s| s.number < theirs.number);
            let mine = mine.get(at)?;
            let same = (mine.number, mine.epoch) == (theirs.number, theirs.epoch)
                && (mine.part.is_some() || mine.duration.is_near(theirs.duration, HOLE));
            same.then(|| mine.start - theirs.start)
        });
        // Its numbers can differ, but both end at the same moment.
        common.unwrap_or_else(|| {
            let last = |segments: &[Segment]| segments.last().map_or(Time::ZERO, end);
            last(mine) + Time::from(now.saturating_sub(self.at)) - last(&other.segments)
        })
    }
}

/// Leave time for the segments that a playlist declares missing. Another quality
/// or another track can have them.
fn restore_gaps(window: &mut hls::Window) {
    let mut gaps = window.gaps.iter().peekable();
    let mut missing = Time::ZERO;
    for (at, segment) in window.segments.iter_mut().enumerate() {
        while let Some(gap) = gaps.next_if(|gap| gap.after <= at) {
            missing += gap.duration;
        }
        segment.start += missing;
    }
}

fn independent(segment: &Segment) -> bool {
    segment.part.is_none_or(|part| part.independent)
}

fn end(segment: &Segment) -> Time {
    segment.start + segment.duration
}

/// The number of a segment, and of the part of it that this is.
pub fn order(segment: &Segment) -> (u64, u16) {
    (segment.number, segment.part.map_or(0, |part| part.index))
}

/// The last segment that starts at or before a time.
fn locate(segments: &[Segment], at: Time) -> usize {
    let after = segments.partition_point(|segment| segment.start <= at);
    after.saturating_sub(1)
}

/// The segment where decoding has to begin for the one at `target`.
fn random_access(segments: &[Segment], target: usize) -> usize {
    let Some(segment) = segments.get(target).filter(|s| !independent(s)) else {
        return target;
    };
    let first = segments.partition_point(|s| s.epoch < segment.epoch);
    let earlier = segments[first..target].iter().rposition(independent);
    first + earlier.unwrap_or(0)
}

impl List {
    pub fn playlist(&self) -> Option<&Playlist> {
        match self {
            Self::Hls(playlist) => Some(playlist),
            Self::Dash { .. } => None,
        }
    }

    pub fn playlist_mut(&mut self) -> Option<&mut Playlist> {
        match self {
            Self::Hls(playlist) => Some(playlist),
            Self::Dash { .. } => None,
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Dash { index, .. } => index.len(),
            Self::Hls(playlist) => playlist.segments().len(),
        }
    }

    /// When a segment starts, counted from the start of the part.
    fn start(&self, segment: usize) -> Option<Time> {
        match self {
            Self::Dash { index, .. } => index.start(segment),
            Self::Hls(playlist) => Some(playlist.segments().get(segment)?.start),
        }
    }

    fn end(&self) -> Time {
        match self {
            Self::Dash { index, .. } => index.end(),
            Self::Hls(playlist) => playlist.segments().last().map_or(Time::ZERO, end),
        }
    }

    fn locate(&self, at: Time) -> usize {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            if self.start(middle).is_some_and(|start| start <= at) {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low.saturating_sub(1)
    }
}

impl Rendition {
    /// The only playlist of an HLS quality.
    pub fn playlist(&self) -> Option<&Playlist> {
        self.parts.first()?.list.playlist()
    }

    pub fn playlist_mut(&mut self) -> Option<&mut Playlist> {
        self.parts.first_mut()?.list.playlist_mut()
    }

    pub fn is_read(&self) -> bool {
        self.parts.iter().all(|part| match &part.list {
            List::Dash { unread, .. } => unread.is_none(),
            List::Hls(playlist) => playlist.read.is_some() && !playlist.moved,
        })
    }

    /// Load from another place. True if it was not in use.
    pub fn follow(&mut self, route: usize) -> bool {
        let other = self.routes.get(route).filter(|_| route != self.route);
        let Some(Route { addresses, .. }) = other else {
            return false;
        };
        self.route = route;
        self.absent.clear();
        for (part, address) in self.parts.iter_mut().zip(addresses) {
            match &mut part.list {
                List::Dash { base, .. } => base.clone_from(address),
                List::Hls(playlist) => playlist.follow(address),
            }
        }
        true
    }

    /// The servers in use, by the name that the manifest gives them.
    pub fn pathway(&self) -> Option<&str> {
        self.routes.get(self.route)?.pathway.split('\n').next()
    }

    /// Add a place that is defined by another one.
    pub fn copy_route(&mut self, original: &str, name: &str, apply: impl Fn(&str) -> String) {
        let find = |name| self.routes.iter().find(|route| route.pathway == name);
        if let (None, Some(route)) = (find(name), find(original)) {
            let addresses = route.addresses.iter().map(|a| apply(a)).collect();
            let pathway = name.to_owned();
            self.routes.push(Route { pathway, addresses });
        }
    }

    /// Start to read the next index inside a file: its part, and the address of
    /// the file.
    pub fn index(
        &self,
        budget: &mut dash::IndexBudget,
    ) -> Option<Result<(usize, String, dash::IndexReader), Error>> {
        let known = self.parts.iter().map(|part| part.list.len()).sum();
        let left = MAX_SEGMENTS.saturating_sub(known);
        let (at, base, index, range) =
            self.parts
                .iter()
                .enumerate()
                .find_map(|(at, part)| match &part.list {
                    List::Dash {
                        base,
                        index,
                        unread: Some(range),
                        ..
                    } => Some((at, base, index, range)),
                    _ => None,
                })?;
        let reader = dash::IndexReader::new(range, (**index).clone(), left, budget);
        Some(match reader {
            Ok(reader) => Ok((at, base.clone(), reader)),
            Err(reason) => Err(Error::Media(reason)),
        })
    }

    /// Take the segments that the index of a part lists.
    pub fn indexed(&mut self, part: usize, list: dash::Index) {
        if let Some(List::Dash { index, unread, .. }) =
            self.parts.get_mut(part).map(|part| &mut part.list)
        {
            **index = list;
            *unread = None;
        }
    }

    /// Whether more segments will follow.
    pub fn is_live(&self) -> bool {
        match self.parts.last().map(|part| &part.list) {
            Some(List::Dash { open, .. }) => *open,
            Some(List::Hls(playlist)) => playlist
                .window()
                .is_some_and(|window| window.refresh.is_some()),
            None => false,
        }
    }

    /// When a live playlist should be read again.
    pub fn due(&self) -> Option<Duration> {
        self.playlist()?.due()
    }

    /// How far behind the live edge the service wants a viewer who is there already.
    pub fn hold_back(&self) -> Option<Time> {
        self.playlist()?.hold_back()
    }

    /// When the playlist was read, and where it starts.
    pub fn snapshot(&self) -> Option<(Duration, Time)> {
        let playlist = self.playlist()?;
        let first = playlist.segments().first()?;
        Some((playlist.read_at()?, first.start))
    }

    /// The date at position zero, as the segment around a position says it.
    pub fn zero(&self, at: Time) -> Option<Time> {
        let playlist = self.playlist()?;
        let segments = playlist.segments();
        let number = segments.get(locate(segments, at))?.number;
        let dates = &playlist.window()?.dates;
        let after = dates.partition_point(|(n, _)| *n <= number);
        playlist.dated(after.saturating_sub(1))
    }

    /// Where a date lies on the timeline.
    pub fn moment(&self, date: Time) -> Option<Time> {
        let playlist = self.playlist()?;
        let dates = &playlist.window()?.dates;
        let after = dates.partition_point(|(_, d)| *d <= date);
        Some(date - playlist.dated(after.saturating_sub(1))?)
    }

    /// What the service marks, and where that starts.
    pub fn ranges<'a>(&'a self) -> impl Iterator<Item = (Time, &'a DateRange)> {
        let window = self.playlist().and_then(Playlist::window);
        let ranges = window.map_or(&[][..], |window| &window.ranges);
        let place = |range: &'a DateRange| Some((self.moment(range.start)?, range));
        ranges.iter().filter_map(place)
    }

    /// How much later this list has the moment that another one has at a time.
    /// Live playlists have a timeline each.
    pub fn behind(&self, other: &Self, at: Time) -> Option<Time> {
        if self.playlist().is_none() {
            return Some(Time::ZERO);
        }
        let date = other.zero(at).map(|zero| zero + at);
        if let Some(own) = date.and_then(|date| self.moment(date)) {
            return Some(own - at);
        }
        let (place, start) = other.twin_of(self)?;
        Some(self.start_of(place)? - start)
    }

    pub fn start(&self) -> Time {
        let part = self.parts.first();
        part.map_or(Time::ZERO, |part| {
            part.start + part.list.start(0).unwrap_or_default()
        })
    }

    pub fn end(&self) -> Time {
        let part = self.parts.iter().rfind(|part| part.list.len() > 0);
        part.map_or(Time::ZERO, |part| part.start + part.list.end())
    }

    /// What a live viewer can go back to.
    pub fn replay(&self) -> Option<(Time, Time)> {
        let start = match self.playlist() {
            Some(playlist) => {
                let first = playlist.read.as_ref()?.first?;
                playlist.segments().get(first)?.start
            }
            None => self.start(),
        };
        (start < self.end()).then(|| (start, self.end()))
    }

    /// Whether a live service will drop a segment soon.
    pub fn is_fading(&self, place: Place) -> bool {
        let first = self.playlist().and_then(|list| list.read.as_ref()?.first);
        // The list can be one segment behind what the service has.
        let soon = first.unwrap_or(0) + 1;
        self.is_live() && place.part == 0 && place.segment <= soon
    }

    /// Whether a segment turned out to be missing.
    pub fn lacks(&self, place: Place) -> bool {
        let start = self.start_of(place).filter(|_| !self.absent.is_empty());
        let same = |start: Time| {
            self.absent
                .iter()
                .any(|(at, _)| at.is_near(start, ROUNDING))
        };
        start.is_some_and(same)
    }

    pub fn has(&self, place: Place) -> bool {
        let part = self.parts.get(place.part);
        part.is_some_and(|part| place.segment < part.list.len())
    }

    /// Everything about one segment.
    pub fn get(&self, place: Place) -> Result<Item, Error> {
        const GONE: Error = Error::Media("Missing segment.");
        let part = self.parts.get(place.part).ok_or(GONE)?;
        let (base, segment, shift) = match &part.list {
            List::Dash { base, index, .. } => {
                let mut segment = index.get(place.segment).map_err(Error::Media)?;
                segment.start += part.start;
                // Every period has a clock and setups of its own.
                segment.epoch = part.start.units().cast_unsigned();
                (base, segment, Some(part.start - index.offset))
            }
            List::Hls(playlist) => {
                let read = playlist.read.as_ref().ok_or(GONE)?;
                let segment = read.window.segments.get(place.segment).ok_or(GONE)?;
                (&read.base, segment.clone(), None)
            }
        };
        let locate = |resource: &Resource| {
            let path = address::follow(base, &resource.path);
            let path = path.ok_or(Error::Media("Invalid media address."))?;
            Ok::<_, Error>(Resource {
                path: path + smooth::mark(&resource.path),
                range: resource.range,
            })
        };
        let locked = |encryption: &Option<Arc<hls::Encryption>>| {
            let Some(encryption) = encryption else {
                return Ok(None);
            };
            let iv = encryption.iv.unwrap_or(u128::from(segment.number));
            let (key, iv) = (locate(&encryption.key)?, iv.to_be_bytes());
            Ok::<_, Error>(Some(Locked { key, iv }))
        };
        Ok(Item {
            setup: segment.init.as_deref().map(locate).transpose()?,
            media: locate(&segment.media)?,
            setup_lock: locked(&segment.init_encryption)?,
            media_lock: locked(&segment.encryption)?,
            mime: part.mime.clone(),
            part: part.start,
            segment,
            shift,
            growing: matches!(part.list, List::Dash { growing: true, .. }),
        })
    }

    /// Where to look for the headers of a segment that builds on earlier ones, except for
    /// what is `barren`: in the first segment of its recording, in the first of all, and
    /// then in those right before it. A broadcast repeats them now and then.
    pub fn source(&self, segment: &Segment, barren: impl Fn(&Item) -> bool) -> Option<Item> {
        const BACK: usize = 4;
        let segments = self.playlist()?.segments();
        let recording = segments.partition_point(|s| s.epoch < segment.epoch);
        let end = segments.partition_point(|s| order(s) < order(segment));
        let back = (0..end).rev().take(BACK);
        let places = [recording, 0]
            .into_iter()
            .filter(|at| *at < end)
            .chain(back);
        let mut items = places.filter_map(|segment| self.get(Place { part: 0, segment }).ok());
        items.find(|item| !barren(item))
    }

    /// Whether all of it is one recording.
    pub fn is_steady(&self) -> bool {
        let segments = self.playlist().map_or(&[][..], Playlist::segments);
        let first = segments.first().map(|segment| segment.epoch);
        self.parts.len() == 1 && first == segments.last().map(|segment| segment.epoch)
    }

    pub fn start_of(&self, place: Place) -> Option<Time> {
        let part = self.parts.get(place.part)?;
        let start = part.list.start(place.segment)?;
        // A playlist lies on the timeline as a whole.
        Some(if part.list.playlist().is_some() {
            start
        } else {
            part.start + start
        })
    }

    /// Whether decoding can begin at a segment.
    pub fn is_independent(&self, place: Place) -> bool {
        let segments = self.playlist().map_or(&[][..], Playlist::segments);
        segments.get(place.segment).is_none_or(independent)
    }

    /// The recording of a segment. DASH states the place of its media instead.
    pub fn recording(&self, place: Place) -> Option<u64> {
        let segments = self.playlist()?.segments();
        Some(segments.get(place.segment)?.epoch)
    }

    /// The first segment of a recording or a later one, or the place where it
    /// will be.
    pub fn enter(&self, recording: u64) -> Place {
        let segments = self.playlist().map_or(&[][..], Playlist::segments);
        let place = Place {
            part: 0,
            segment: segments.partition_point(|s| s.epoch < recording),
        };
        if self.lacks(place) {
            self.after(place)
        } else {
            place
        }
    }

    /// The segment that holds a time.
    pub fn locate(&self, at: Time) -> Place {
        let part = self.parts.partition_point(|part| part.start <= at);
        let part = part.saturating_sub(1);
        let Part { start, list, .. } = &self.parts[part];
        Place {
            part,
            segment: list.locate(at - *start),
        }
    }

    /// The segment of a film that starts at a time, or the end of the film.
    pub fn starting(&self, at: Option<Time>) -> Place {
        let part = self.parts.len().saturating_sub(1);
        let segment = self.parts.get(part).map_or(0, |part| part.list.len());
        at.map_or(Place { part, segment }, |at| self.locate(at + APART))
    }

    /// Where to load from to go on from a time. Nobody waits for media that is over
    /// by then.
    pub fn landing(&self, at: Time) -> Place {
        let place = self.locate(at);
        let over = self.end_of(place).is_some_and(|end| end + APART < at);
        let next = self.start_of(self.after(place));
        self.entry(next.filter(|_| over && !self.is_live()).unwrap_or(at))
    }

    /// Where to load from to show a time.
    pub fn entry(&self, at: Time) -> Place {
        let place = self.locate(at);
        if self.lacks(place) {
            return self.after(place);
        }
        let Some(playlist) = self.playlist() else {
            return place;
        };
        let first = playlist.read.as_ref().and_then(|read| read.first);
        let target = place.segment.max(first.unwrap_or(0));
        Place {
            segment: random_access(playlist.segments(), target),
            ..place
        }
    }

    /// When a segment ends.
    pub fn end_of(&self, place: Place) -> Option<Time> {
        let part = self.parts.get(place.part)?;
        match &part.list {
            List::Dash { index, .. } => Some(part.start + index.finish(place.segment)?),
            List::Hls(playlist) => playlist.segments().get(place.segment).map(end),
        }
    }

    /// The segment to load for a time, unless this quality lacks it.
    pub fn covers(&self, at: Time) -> Option<Place> {
        let place = self.locate(at);
        let place = if self.end_of(place)? > at + ROUNDING {
            place
        } else {
            self.after(place)
        };
        if self.lacks(place) {
            return None;
        }
        let near = self.start_of(place)? <= at + HOLE;
        near.then(|| self.entry(at.max(self.start_of(place).unwrap_or(at))))
    }

    /// When the media goes on after a time that none of it covers.
    pub fn resumes(&self, at: Time) -> Option<Time> {
        let place = self.locate(at);
        let start = self.start_of(place)?;
        if start > at + HOLE {
            return Some(start);
        }
        let next = self.start_of(self.after(place))?;
        let over = self.end_of(place)? <= at + ROUNDING || self.lacks(place);
        (over && next > at + HOLE).then_some(next)
    }

    /// The segment that starts at a time, for a quality that lacks it. `last` is
    /// the number of the one before.
    pub fn fills(&self, edge: Time, last: u64, live: bool) -> Option<Place> {
        let place = match self.playlist().filter(|_| live) {
            // The numbers tell more than the estimates of a live list.
            Some(playlist) => {
                let mut segments = playlist.segments().iter();
                let segment = segments.position(|s| s.number == last + 1)?;
                return Some(Place { part: 0, segment });
            }
            None => self.locate(edge + APART),
        };
        let same = self.start_of(place)?.is_near(edge, APART);
        (same && !self.lacks(place)).then_some(place)
    }

    /// The segment before, unless a clock changes or something is missing between
    /// them.
    pub fn before(&self, place: Place) -> Option<Place> {
        let before = Place {
            segment: place.segment.checked_sub(1)?,
            ..place
        };
        let hole = self.start_of(place)? > self.end_of(before)? + HOLE || self.lacks(before);
        (!hole && self.recording(before) == self.recording(place)).then_some(before)
    }

    /// What comes right after a time, whether or not it turned out to be missing.
    pub fn upcoming(&self, edge: Time) -> Place {
        let place = self.locate(edge);
        if self.end_of(place).is_some_and(|end| end <= edge + APART) {
            self.following(place)
        } else {
            place
        }
    }

    /// The segment after another one, or the place where it will be.
    pub fn after(&self, place: Place) -> Place {
        let mut next = self.following(place);
        while self.lacks(next) {
            next = self.following(next);
        }
        next
    }

    fn following(&self, place: Place) -> Place {
        let len = self.parts.get(place.part).map_or(0, |part| part.list.len());
        if place.segment + 1 >= len && place.part + 1 < self.parts.len() {
            Place {
                part: place.part + 1,
                segment: 0,
            }
        } else {
            Place {
                segment: place.segment + 1,
                ..place
            }
        }
    }

    /// Where to go on in a live list, with everything loaded before `edge`.
    /// `open` is the segment whose parts were being loaded one by one. The rest
    /// of it may only be available as a whole by now.
    pub fn resume(&self, edge: Time, open: Option<(u64, u64)>) -> Place {
        let place = self.locate(edge + ROUNDING);
        let part = &self.parts[place.part];
        let local = edge - part.start;
        match &part.list {
            List::Dash { index, .. } => {
                if index.covered(place.segment, local) {
                    self.after(place)
                } else {
                    place
                }
            }
            List::Hls(playlist) => {
                let segments = playlist.segments();
                let begun = segments.get(place.segment);
                let whole = begun.is_some_and(|s| {
                    open == Some((s.number, s.epoch))
                        && s.part.is_none()
                        && s.init.is_some()
                        && end(s) > edge + ROUNDING
                });
                // The media moves a list by more than a rounding error at times.
                if begun.is_some_and(|s| edge - s.start > end(s) - edge) && !whole {
                    self.after(place)
                } else {
                    place
                }
            }
        }
    }

    /// The segment of another quality that covers the same time.
    pub fn aligned(&self, place: Place, other: &Self, live: bool) -> Option<Place> {
        let (from, to) = (self.parts.get(place.part)?, other.parts.get(place.part)?);
        let segment = match (&from.list, &to.list) {
            (List::Dash { index: from, .. }, List::Dash { index: to, .. }) => {
                from.aligned(place.segment, to)?
            }
            (List::Hls(from), List::Hls(to)) => {
                let mine = from.segments().get(place.segment)?;
                let others = to.segments();
                if live {
                    // A window can have moved in between. The numbers tell.
                    others.iter().position(|s| {
                        (s.number, s.epoch, s.part) == (mine.number, mine.epoch, mine.part)
                            && s.duration.is_near(mine.duration, APART)
                    })?
                } else {
                    let twin = locate(others, mine.start + APART);
                    let s = others.get(twin)?;
                    let same = s.start.is_near(mine.start, APART) && s.epoch == mine.epoch;
                    same.then_some(twin)?
                }
            }
            _ => return None,
        };
        Some(Place { segment, ..place }).filter(|place| !other.lacks(*place))
    }

    /// The newest segment of another live playlist that this one has as well, and
    /// where this one has it.
    pub fn twin_of(&self, other: &Self) -> Option<(Place, Time)> {
        let mine = self.playlist()?.segments();
        let theirs = other.playlist()?.segments();
        theirs
            .iter()
            .enumerate()
            .rev()
            .find_map(|(segment, theirs)| {
                let at = mine.partition_point(|s| s.number < theirs.number);
                let mine = mine.get(at)?;
                let same = (mine.number, mine.epoch) == (theirs.number, theirs.epoch)
                    && mine.part.is_none()
                    && mine.duration.is_near(theirs.duration, HOLE);
                same.then_some((Place { part: 0, segment }, mine.start))
            })
    }

    /// The same for a service that counts the segments of each track in its own
    /// way: the one of another playlist that lies closest to one of the same length.
    pub fn neighbour_of(&self, other: &Self) -> Option<(Place, Time)> {
        let mine = self.playlist()?.segments();
        let theirs = other.playlist()?.segments().iter().enumerate().rev();
        theirs.into_iter().find_map(|(segment, theirs)| {
            let middle = theirs.start + theirs.duration.half();
            let mine = mine.get(locate(mine, middle))?;
            let same = mine.epoch == theirs.epoch
                && mine.part.is_none()
                && middle < end(mine)
                && mine.duration.is_near(theirs.duration, HOLE);
            same.then_some((Place { part: 0, segment }, mine.start))
        })
    }

    /// Bring a live playlist to where another one has the same segment.
    pub fn align(&mut self, place: Place, start: Time) {
        let segments = self.playlist().map(Playlist::segments);
        if let Some(segment) = segments.and_then(|s| s.get(place.segment)) {
            let by = start - segment.start;
            self.correct(by);
        }
    }

    /// Move the whole list on the timeline.
    pub fn correct(&mut self, by: Time) {
        match self.playlist_mut() {
            Some(playlist) => playlist.shift(by),
            None => self.parts.iter_mut().for_each(|part| part.start += by),
        }
    }

    /// Where a viewer who follows the live edge joins an HLS stream. The sound
    /// is listed on its own, and nothing but the distance from the live edge
    /// connects the two. The media corrects this as soon as it arrives.
    pub fn join(&self, sound: Option<&mut Self>) -> Result<Time, Error> {
        let Some(picture) = self.playlist() else {
            return Ok(Time::ZERO);
        };
        let from = picture.join();
        let segments = picture.segments();
        let Some(sound) = sound else {
            return Ok(segments.get(from).map_or(Time::ZERO, |s| s.start));
        };
        sound.correct(self.end() - sound.end());
        let (earliest, _) = sound.replay().unwrap_or_default();
        let heard = |epoch| {
            let listed = sound.playlist().map_or(&[][..], Playlist::segments);
            listed.iter().any(|s| s.epoch == epoch)
        };
        let start = segments[from..]
            .iter()
            .find(|s| s.start >= earliest - ROUNDING && independent(s) && heard(s.epoch));
        let start = start.ok_or(Error::Media("Sound and picture have no common start."))?;
        Ok(start.start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Quality;
    use std::ops::Range;

    const START: Duration = Duration::ZERO;

    /// A list of two-second segments, the last one in parts if there are any.
    fn text(numbers: Range<u64>, parts: u64) -> String {
        let mut text = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:{}\n\
             #EXT-X-PART-INF:PART-TARGET=0.5\n#EXT-X-MAP:URI=\"setup\"\n",
            numbers.start
        );
        for number in numbers {
            text += &format!("#EXTINF:2,\n{number}\n");
        }
        for part in 0..parts {
            let first = if part == 2 { ",INDEPENDENT=YES" } else { "" };
            text += &format!("#EXT-X-PART:DURATION=0.5,URI=\"part{part}\"{first}\n");
        }
        text
    }

    fn read(texts: &[String]) -> Rendition {
        let address = "https://media.test/list".to_owned();
        let mut list = Playlist::new(address.clone(), Arc::default(), false);
        for text in texts {
            assert_eq!(list.accept(text, &address, START), Ok(true));
        }
        Rendition {
            quality: Quality::default(),
            parts: vec![Part {
                start: Time::ZERO,
                mime: String::new(),
                list: List::Hls(Box::new(list)),
            }],
            routes: Vec::new(),
            route: 0,
            absent: Vec::new(),
        }
    }

    fn seconds(start: i64, end: i64) -> Option<(Time, Time)> {
        Some((Time::from_millis(start), Time::from_millis(end)))
    }

    #[test]
    fn a_live_list_goes_on_from_another_server() {
        let from = |offset: u64, late: u64, now| {
            let mut list = read(&[text(1..5, 0)]);
            list.routes = ["a", "b"]
                .map(|name| Route {
                    pathway: name.to_owned(),
                    addresses: vec![format!("https://{name}.test/list")],
                })
                .into();
            assert!(list.follow(1) && !list.follow(1) && !list.follow(2));
            assert!(!list.is_read() && list.is_live());
            assert_eq!(list.replay(), seconds(0, 8_000), "what is known stays");
            let playlist = list.playlist_mut().unwrap();
            assert_eq!(
                playlist.request(false, now),
                ("https://b.test/list".to_owned(), false)
            );
            let new = text(offset + 2 - late..offset + 6 - late, 0);
            assert_eq!(playlist.accept(&new, "https://b.test/list", now), Ok(true));
            assert!(list.is_read());
            let item = list
                .get(Place {
                    part: 0,
                    segment: 0,
                })
                .unwrap();
            assert!(item.media.path.starts_with("https://b.test/"));
            list.replay()
        };
        assert_eq!(from(0, 0, START), seconds(2_000, 10_000));
        // This server is behind the other one.
        assert_eq!(from(0, 1, START), seconds(0, 8_000));
        // This one counts from another number, and two seconds have passed.
        let later = START + Duration::from_secs(2);
        assert_eq!(from(500, 0, later), seconds(2_000, 10_000));
    }

    #[test]
    fn a_list_goes_on_where_the_one_before_was() {
        let first = text(1..5, 0);
        assert_eq!(
            read(std::slice::from_ref(&first)).replay(),
            seconds(0, 8_000)
        );
        let next = read(&[first.clone(), text(3..7, 0)]);
        assert_eq!(next.replay(), seconds(4_000, 12_000));
        // Nobody asked for a while. Segments 5 and 6 came and went.
        let late = read(&[first, text(7..9, 0)]);
        assert_eq!(late.replay(), seconds(12_000, 16_000));
    }

    #[test]
    fn a_cache_that_answers_with_an_older_list_changes_nothing() {
        let newest = [text(3..7, 0), text(3..7, 3)];
        for (newest, end) in newest.into_iter().zip([8_000, 9_500]) {
            for old in [text(1..5, 0), text(3..7, 2)] {
                if end == 8_000 && old.contains("part") {
                    continue; // That one is newer.
                }
                let list = read(&[newest.clone(), old]);
                assert_eq!(list.replay(), seconds(0, end));
            }
        }
    }

    #[test]
    fn decoding_starts_where_it_can() {
        let list = read(&[text(1..1, 4)]);
        assert_eq!(list.replay(), seconds(1_000, 2_000));
        let place = list.entry(Time::ZERO);
        assert_eq!(list.start_of(place), Some(Time::from_millis(1_000)));
        assert!(list.is_independent(place));
        assert_eq!(list.entry(Time::from_millis(1_700)), place);
    }
}
