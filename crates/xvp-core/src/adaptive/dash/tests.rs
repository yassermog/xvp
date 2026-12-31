use super::*;
use crate::time::seconds;

fn parse(input: &str) -> Result<Presentation> {
    parse_at(input, false, |_| None)
}

fn sample(template: &str) -> String {
    format!(
        r#"<MPD mediaPresentationDuration="PT6S">
            <BaseURL>../</BaseURL>
            <Period>
                <AdaptationSet contentType="video" codecs="avc1.42E01E">
                    {template}
                    <Representation id="main" bandwidth="200">
                        <BaseURL>v/</BaseURL>
                    </Representation>
                </AdaptationSet>
            </Period>
        </MPD>"#
    )
}

#[test]
fn inherited_template_with_nonzero_clock_and_open_repeat() {
    let template = r#"<SegmentTemplate initialization="$RepresentationID$.mp4"
        timescale="10" presentationTimeOffset="10" media="$$-$Number%03d$-$Time$.m4s">
        <SegmentTimeline><S t="10" d="20" r="-1"/></SegmentTimeline>
    </SegmentTemplate>"#;
    let p = parse(&sample(template)).unwrap();
    let video = &p.periods[0].video[0];
    assert_eq!(video.bases, ["../", "v/"]);
    let last = video.segments.get(2).unwrap();
    assert_eq!(last.start, seconds(4.));
    assert_eq!(last.media.path, "$-003-50.m4s");
    assert_eq!(last.init.as_ref().unwrap().path, "main.mp4");
}

#[test]
fn switches_only_on_matching_media_intervals() {
    let timeline = |scale, duration, first| {
        let template = format!(
            r#"<SegmentTemplate timescale="{scale}" startNumber="{first}"
                duration="{duration}" media="$Number$.m4s"/>"#
        );
        let mut manifest = parse(&sample(&template)).unwrap();
        manifest.periods.remove(0).video.remove(0).segments
    };
    let source = timeline(1, 2, 1);
    let target = timeline(48000, 96000, 91);
    assert_eq!(source.aligned(1, &target), Some(1));
    assert_eq!(source.aligned(1, &timeline(1, 1, 1)), None);
    assert_eq!(source.aligned(1, &timeline(1, 3, 1)), None);
    assert_eq!(source.aligned(3, &target), None);
}

#[test]
fn duration_and_list_addressing() {
    let p = parse(&sample(
        r#"<SegmentTemplate duration="2" startNumber="3" media="$Number$.m4s"/>"#,
    ))
    .unwrap();
    assert_eq!(
        p.periods[0].video[0].segments.get(2).unwrap().media.path,
        "5.m4s"
    );
    let p = parse(&sample(
        r#"<SegmentList duration="6"><SegmentURL media="a" mediaRange="12-67"/></SegmentList>"#,
    ))
    .unwrap();
    assert_eq!(
        p.periods[0].video[0].segments.get(0).unwrap().media.range,
        Some((12, 67))
    );
}

#[test]
fn a_film_that_divides_evenly_has_no_segment_after_its_end() {
    let count = |length: &str, timescale: u32, duration: u32| {
        let template = format!(
            r#"<SegmentTemplate timescale="{timescale}" duration="{duration}" media="$Number$"/>"#
        );
        let xml = sample(&template).replace("PT6S", length);
        parse(&xml).unwrap().periods[0].video[0].segments.len()
    };
    // As a floating-point number, 16.1 x 1000 is a little over 16,100.
    assert_eq!(count("PT16.1S", 1000, 2300), 7);
    assert_eq!(count("PT32.2S", 90_000, 414_000), 7);
    // 250 frames at 29.97 per second, with a length rounded up.
    assert_eq!(count("PT8.341667S", 30_000, 50_050), 5);
    assert_eq!(count("PT8.342S", 30_000, 50_050), 5);
    // Anything that can hold a picture or a sound still counts.
    assert_eq!(count("PT16.11S", 1000, 2300), 8);
    assert_eq!(count("PT0.0001S", 1000, 2300), 1);
    let open = r#"<SegmentTemplate timescale="1000" media="$Time$"><SegmentTimeline><S d="2300" r="-1"/></SegmentTimeline></SegmentTemplate>"#;
    let xml = sample(open).replace("PT6S", "PT16.1S");
    let film = parse(&xml).unwrap();
    assert_eq!(film.periods[0].video[0].segments.len(), 7);
}

#[test]
fn the_same_moment_is_equal_on_every_clock() {
    // Two hours of film at 23.976 frames per second with 48 kHz sound.
    let index = |timescale: u32, duration: u32| {
        let template = format!(
            r#"<SegmentTemplate timescale="{timescale}" duration="{duration}" media="$Number$"/>"#
        );
        let xml = sample(&template).replace("PT6S", "PT2H");
        parse(&xml)
            .unwrap()
            .periods
            .remove(0)
            .video
            .remove(0)
            .segments
    };
    let (picture, sound) = (index(24_000, 96_096), index(48_000, 192_192));
    for i in 0..picture.len() {
        let segment = picture.get(i).unwrap();
        assert_eq!(picture.start(i), sound.start(i));
        assert_eq!(
            picture.start(i + 1).unwrap_or(picture.end()),
            segment.start + segment.duration
        );
    }
}

#[test]
fn a_clock_beyond_the_range_of_time_is_refused() {
    let list = |start: u64| {
        parse(&sample(&format!(
            r#"<SegmentTemplate media="$Time$"><SegmentTimeline><S t="{start}" d="2"/></SegmentTimeline></SegmentTemplate>"#
        )))
    };
    assert!(list(1_700_000_000).is_ok());
    assert!(list(u64::MAX - 2).is_err());
}

#[test]
fn reject_external_entities_protection_and_expansion_bombs() {
    for value in [
        r#"<ContentProtection/>"#,
        r#"<SegmentTemplate duration="0"/>"#,
        r#"<SegmentTemplate media="x"><SegmentTimeline><S d="1" r="9999999999"/></SegmentTimeline></SegmentTemplate>"#,
    ] {
        assert!(parse(&sample(value)).is_err());
    }
    assert!(parse("<!DOCTYPE MPD><MPD/>").is_err());
}

#[test]
fn live_clock_skips_old_segments_and_incomplete_tail() {
    for template in [
        r#"<SegmentTemplate duration="2" media="$Number$-$Time$"/>"#,
        r#"<SegmentTemplate media="$Number$-$Time$"><SegmentTimeline><S d="2" r="-1"/></SegmentTimeline></SegmentTemplate>"#,
    ] {
        let live = r#"<MPD type="dynamic" availabilityStartTime="epoch"
            timeShiftBufferDepth="PT6S" minimumUpdatePeriod="PT0.5S" "#;
        let xml = sample(template).replace("<MPD ", live);
        let xml = xml.replace(r#"mediaPresentationDuration="PT6S""#, "");
        let p = parse_at(&xml, false, |date| {
            (date == "epoch").then_some(seconds(1000001.))
        })
        .unwrap();
        assert_eq!(p.refresh, Some(Duration::from_millis(500)));
        let idx = &p.periods[0].video[0].segments;
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.get(0).unwrap().media.path, "499998-999994");
        assert_eq!(idx.end(), seconds(1000000.));
        assert!(idx.get(3).is_err());
    }
}

#[test]
fn a_live_manifest_says_when_the_clock_alone_brings_more() {
    let live = r#"<MPD type="dynamic" availabilityStartTime="epoch" "#;
    let grows = |template: &str, now| {
        let xml = sample(template).replace("<MPD ", live);
        let xml = xml.replace(r#"mediaPresentationDuration="PT6S""#, "");
        let grows = parse_at(&xml, false, |_| Some(seconds(now))).unwrap().grows;
        grows.map(Time::as_seconds)
    };
    let numbered = r#"<SegmentTemplate duration="2" media="$Number$"/>"#;
    assert_eq!(grows(numbered, 100.5), Some(1.5));
    assert_eq!(grows(numbered, 102.), Some(2.));
    let lines = |last: &str| {
        format!(
            r#"<SegmentTemplate media="$Time$" timescale="10" presentationTimeOffset="50">
            <SegmentTimeline><S t="50" d="30"/>{last}</SegmentTimeline></SegmentTemplate>"#
        )
    };
    assert_eq!(grows(&lines(r#"<S d="20" r="-1"/>"#), 100.5), Some(0.5));
    assert_eq!(grows(&lines(r#"<S d="20" r="3"/>"#), 100.5), None);

    let track = r#"<AdaptationSet mimeType="video/mp4"><Representation bandwidth="1"
        codecs="avc1"><SegmentTemplate duration="2" media="$Number$"/></Representation>
        </AdaptationSet>"#;
    let xml = format!(
        r#"{live}><Period start="PT90S" duration="PT9S">{track}</Period>
        <Period start="PT99S">{track}</Period></MPD>"#
    );
    let grows = |now| parse_at(&xml, false, |_| Some(seconds(now))).unwrap().grows;
    // Nothing whole fits into the last second of the first period.
    for (now, next) in [(97., 98.), (98.5, 99.), (99.5, 101.), (101.5, 103.)] {
        assert_eq!(grows(now), Some(seconds(next - now)), "{now}");
    }
}

#[test]
fn live_periods_keep_absolute_time_and_share_one_window() {
    let xml = r#"<MPD type="dynamic" availabilityStartTime="epoch" timeShiftBufferDepth="PT6S" suggestedPresentationDelay="PT3S">
        <Period start="PT90S" duration="PT10S">TRACK</Period>
        <Period start="PT100S">TRACK</Period>
        <Period start="PT110S">TRACK</Period></MPD>"#
        .replace("TRACK", r#"<AdaptationSet mimeType="video/mp4"><Representation bandwidth="1" codecs="avc1"><SegmentTemplate duration="2" media="$Number$"/></Representation></AdaptationSet>"#);
    let parse = |now| parse_at(&xml, false, |_| Some(seconds(now))).unwrap();
    let pending = parse(101.);
    assert_eq!(pending.periods.len(), 1);
    assert_eq!(pending.window.unwrap().end, seconds(100.));
    let p = parse(102.);
    assert_eq!(p.periods.len(), 2);
    assert_eq!(p.periods[0].video[0].segments.start(0), Some(seconds(6.)));
    assert_eq!(p.periods[1].start, seconds(100.));
    assert_eq!(
        p.window,
        Some(LiveWindow {
            start: seconds(96.),
            end: seconds(102.),
            join: seconds(99.)
        })
    );
    let p = parse(108.);
    assert_eq!(p.periods.len(), 1);
    assert_eq!(
        p.window,
        Some(LiveWindow {
            start: seconds(102.),
            end: seconds(108.),
            join: seconds(105.)
        })
    );
    let overlap = xml.replace("PT100S", "PT99S");
    assert!(parse_at(&overlap, false, |_| Some(seconds(102.))).is_err());
}

#[test]
fn consecutive_periods_infer_durations() {
    let xml = sample(r#"<SegmentTemplate duration="1" media="$Number$.m4s"/>"#);
    let period = xml
        .split_once("<Period>")
        .unwrap()
        .1
        .split_once("</Period>")
        .unwrap()
        .0;
    let xml = xml.replace(
        "</MPD>",
        &format!(r#"<Period start="PT3S">{period}</Period></MPD>"#),
    );
    let p = parse(&xml).unwrap();
    assert_eq!(p.periods.len(), 2);
    assert_eq!(p.periods[0].video[0].segments.len(), 3);
    assert_eq!(p.periods[0].end, Some(seconds(3.)));
    assert_eq!(p.periods[1].start, seconds(3.));
    assert_eq!(p.periods[1].end, p.duration);
    assert!(parse(&xml.replace("PT3S", "PT7S")).is_err());

    // A show that ended can have lost what came before.
    let late = xml.replacen("<Period>", r#"<Period start="PT1S">"#, 1);
    let p = parse(&late).unwrap();
    assert_eq!(
        (p.periods[0].start, p.duration),
        (seconds(1.), Some(seconds(6.)))
    );
    assert_eq!(p.periods[0].video[0].segments.len(), 2);
    let gap = late.replacen("PT1S\"", "PT1S\" duration=\"PT1S\"", 1);
    assert!(parse(&gap).is_err());
}

/// A film of periods, each as its attributes and what is in it.
fn periods(all: &[(&str, &str)]) -> Result<Presentation> {
    let one = |(attributes, body): &(&str, &str)| format!("<Period {attributes}>{body}</Period>");
    let all: String = all.iter().map(one).collect();
    let length = r#"mediaPresentationDuration="PT24S""#;
    parse(&format!(r#"<MPD type="static" {length}>{all}</MPD>"#))
}

const TRACK: &str = r#"<AdaptationSet mimeType="video/mp4"><Representation bandwidth="1" codecs="avc1"><SegmentTemplate duration="4" media="$Number$"/></Representation></AdaptationSet>"#;

#[test]
fn the_next_period_tells_where_one_ends() {
    let film = |length| {
        let first = format!(r#"start="PT0S" duration="{length}""#);
        let last = r#"start="PT12S" duration="PT12S""#;
        periods(&[(&first, TRACK), (last, TRACK)])
    };
    for length in ["PT11.9S", "PT11.98S", "PT12S", "PT12.02S", "PT12.1S"] {
        let film = film(length).unwrap();
        let count = |at: usize| film.periods[at].video[0].segments.len();
        assert_eq!(film.periods[0].end, Some(seconds(12.)), "{length}");
        assert_eq!(film.periods[1].start, seconds(12.), "{length}");
        assert_eq!(film.duration, Some(seconds(24.)));
        // Nobody asks for a segment that is not there.
        assert_eq!([count(0), count(1)], [3, 3], "{length}");
    }
    for length in ["PT11.89S", "PT12.11S"] {
        assert_eq!(
            film(length).err(),
            Some("Inconsistent DASH period duration.")
        );
    }
    let gap = [
        (r#"start="PT0S" duration="PT12S""#, TRACK),
        (r#"start="PT12.05S" duration="PT11.95S""#, TRACK),
    ];
    assert_eq!(periods(&gap).unwrap().periods[0].video[0].segments.len(), 3);
}

#[test]
fn an_empty_period_is_left_out() {
    let first = (r#"start="PT0S" duration="PT12S""#, TRACK);
    let last = (r#"start="PT12S" duration="PT12S""#, TRACK);
    let whole = periods(&[first, last]).unwrap();
    for body in ["", TRACK] {
        let empty = |attributes| (attributes, body);
        for film in [
            vec![first, empty(r#"start="PT12S" duration="PT0S""#), last],
            vec![first, empty(r#"duration="PT0S""#), last],
            vec![first, empty(r#"start="PT12S""#), last],
            vec![empty(r#"start="PT0S" duration="PT0S""#), first, last],
            vec![first, last, empty(r#"start="PT24S" duration="PT0S""#)],
            vec![first, last, empty(r#"start="PT24S""#)],
            // The first one does not say how long it is, and the empty one not where it starts.
            vec![
                (r#"start="PT0S""#, TRACK),
                empty(r#"duration="PT0S""#),
                last,
            ],
        ] {
            let read = periods(&film).unwrap_or_else(|error| panic!("{error} {film:?}"));
            let times = |film: &Presentation| -> Vec<_> {
                film.periods
                    .iter()
                    .map(|one| (one.start, one.end))
                    .collect()
            };
            assert_eq!(times(&read), times(&whole), "{film:?}");
            assert_eq!(read.duration, whole.duration);
        }
    }
    let empty = (r#"start="PT12S" duration="PT0S""#, "");
    // What follows still has to fit to the last real one.
    let late = (r#"start="PT13S" duration="PT11S""#, TRACK);
    assert!(periods(&[first, empty, late]).is_err());
    let backwards = (r#"start="PT12S""#, TRACK);
    let early = (r#"start="PT11S""#, TRACK);
    assert!(periods(&[first, backwards, early]).is_err());
    assert_eq!(periods(&[empty]).err(), Some("Missing DASH period."));
}

#[test]
fn a_period_on_another_server_is_told_from_one_without_tracks() {
    let ad = |attributes: &str, body| {
        let attributes = format!(r#"{attributes} start="PT0S" duration="PT12S""#);
        periods(&[(&attributes, body), (r#"start="PT12S""#, TRACK)])
    };
    // Any prefix can stand for the namespace.
    for prefix in ["xlink", "x"] {
        let remote = format!(
            r#"xmlns:{prefix}="http://www.w3.org/1999/xlink" {prefix}:href="https://ads.example.com/ad.xml""#
        );
        assert_eq!(ad(&remote, "").err(), Some(REMOTE));
        // What the manifest has in its place plays.
        assert_eq!(ad(&remote, TRACK).unwrap().periods.len(), 2);
    }
    for local in ["", r#"href="ad.xml""#] {
        let reason = ad(local, "").err();
        assert_eq!(reason, Some("No playable DASH representation."));
    }
}

/// A film of these sets, each named after its kind and what is special about it.
fn film(sets: &[&str]) -> Result<Presentation> {
    let set = |name: &&str| {
        let (kind, rest) = name.split_once(' ').unwrap();
        let codec = if kind == "video" {
            "avc1.4d401e"
        } else {
            "mp4a.40.2"
        };
        let template = r#"<SegmentTemplate duration="2" media="$Number$"/>"#;
        let inside = match rest {
            "plays" => template.to_owned(),
            "locked" => format!("<ContentProtection/>{template}"),
            "whole" => "<BaseURL>film.webm</BaseURL>".to_owned(),
            "indexless" => "<BaseURL>film.webm</BaseURL><SegmentBase/>".to_owned(),
            "none" => String::new(),
            "endless" => template.replace('2', "0"),
            "long" => template
                .replace('2', "1")
                .replace("duration", r#"timescale="90000" duration"#),
            _ => panic!("{rest}"),
        };
        format!(
            r#"<AdaptationSet contentType="{kind}" codecs="{codec}">{inside}
            <Representation id="{rest}"/></AdaptationSet>"#
        )
    };
    let sets: String = sets.iter().map(set).collect();
    parse(&format!(
        r#"<MPD mediaPresentationDuration="PT6S"><Period>{sets}</Period></MPD>"#
    ))
}

#[test]
fn a_quality_that_nobody_can_read_costs_only_itself() {
    for other in ["whole", "locked", "endless"] {
        let [video, sound] = ["video", "audio"].map(|kind| format!("{kind} {other}"));
        let p = film(&[&video, "video plays", "audio plays", &sound]).unwrap();
        let [period] = p.periods.as_slice() else {
            panic!("one period")
        };
        for tracks in [&period.video, &period.audio] {
            assert!(tracks.iter().map(|r| &*r.label).eq(["plays"]), "{other}");
        }
    }
}

#[test]
fn a_film_without_a_readable_picture_or_sound_says_why() {
    let why = |sets: &[&str]| film(sets).err().unwrap();
    // A file alone and a SegmentBase without indexRange both name the attribute.
    let whole = "DASH requires SegmentTemplate, SegmentList or a SegmentBase with indexRange.";
    assert_eq!(why(&["video whole", "video locked"]), whole);
    assert_eq!(why(&["video locked", "video whole"]), PROTECTED);
    // Nobody wants to see a film without its sound, or to hear one without its picture.
    assert_eq!(why(&["video plays", "audio locked"]), PROTECTED);
    assert_eq!(why(&["video whole", "audio plays"]), whole);
    assert_eq!(why(&["video indexless", "audio plays"]), whole);
    // A Representation with neither a file nor segments keeps the old message.
    assert_eq!(
        why(&["video none", "audio plays"]),
        "DASH requires SegmentTemplate or SegmentList."
    );
    // A quality that is left out says nothing about what is missing.
    assert_eq!(
        why(&["video whole", "video plays", "audio locked"]),
        PROTECTED
    );
}

#[test]
fn a_manifest_beyond_the_limits_is_refused_whatever_else_plays() {
    let long = film(&["video plays", "video long"]);
    assert_eq!(long.err(), Some("Too many DASH segments."));
    // Every attempt costs time, so there are only so many.
    let mut sets = vec!["video whole"; MAX_VARIANTS];
    sets.push("video plays");
    assert!(film(&sets).is_err());
    assert!(film(&sets[1..]).is_ok());

    // They take no room from the sound.
    let mut sets = vec!["video plays"];
    sets.extend(vec!["video whole"; MAX_VARIANTS]);
    sets.extend(["audio plays"; 2]);
    assert_eq!(film(&sets).unwrap().periods[0].audio.len(), 2);

    // A long timeline that is wrong at its end takes as long to read as a good one.
    let lines = r#"<S d="1"/>"#.repeat(20_000);
    let reps = r#"<Representation codecs="avc1"/>"#.repeat(20);
    let xml = format!(
        r#"<MPD mediaPresentationDuration="PT6S"><Period><AdaptationSet contentType="video">
        <SegmentTemplate media="$Time$"><SegmentTimeline>{lines}<S d="0"/></SegmentTimeline>
        </SegmentTemplate>{reps}</AdaptationSet><AdaptationSet contentType="video" codecs="avc1">
        <SegmentTemplate duration="2" media="$Number$"/><Representation/></AdaptationSet>
        </Period></MPD>"#
    );
    assert_eq!(parse(&xml).err(), Some("DASH manifest too large."));
}

#[test]
fn encrypted_previews_are_left_out() {
    let p = film(&["video plays", "image locked", "image plays"]).unwrap();
    let images = p.periods[0].images.iter();
    assert!(images.map(|r| &*r.label).eq(["plays"]));
}

#[test]
fn generated_manifest_shape() {
    let manifest = sample(r#"<SegmentTemplate duration="1" media="$Number%05d$"/>"#);
    assert_eq!(
        parse(&manifest).unwrap().periods[0].video[0].segments.len(),
        6
    );
}

fn ladder(heights: &[u32]) -> Period {
    let mut entries =
        String::from(r#"<SegmentTemplate duration="2" media="$RepresentationID$-$Number$.m4s"/>"#);
    for (id, height) in heights.iter().enumerate() {
        entries.push_str(&format!(
            r#"<Representation id="{id}" bandwidth="{height}" height="{height}"/>"#
        ));
    }
    let xml = format!(
        r#"<MPD mediaPresentationDuration="PT6S"><Period>
        <AdaptationSet contentType="video" codecs="avc1.42E01E">{entries}</AdaptationSet>
    </Period></MPD>"#
    );
    parse(&xml).unwrap().periods.remove(0)
}

#[test]
fn varying_ladders_retain_only_the_common_qualities_and_original_urls() {
    let mut p = parse(&sample(r#"<SegmentTemplate duration="2" media="s.m4s"/>"#)).unwrap();
    p.periods = vec![
        ladder(&[144, 360, 720, 1080]),
        ladder(&[144, 720, 1080]),
        ladder(&[360, 720, 1080]),
    ];
    p.align_video_ladders().unwrap();
    for period in &p.periods {
        let rates: Vec<_> = period.video.iter().map(|r| r.bandwidth).collect();
        assert_eq!(rates, [720, 1080]);
    }
    assert_eq!(
        p.periods[0].video[0].segments.get(0).unwrap().media.path,
        "2-1.m4s"
    );
    assert_eq!(
        p.periods[1].video[0].segments.get(0).unwrap().media.path,
        "1-1.m4s"
    );
}

#[test]
fn ladder_matching_does_not_duplicate_a_fallback_or_silently_change_codec() {
    let mut p = parse(&sample(r#"<SegmentTemplate duration="2" media="s.m4s"/>"#)).unwrap();
    p.periods = vec![ladder(&[144, 144, 720]), ladder(&[144])];
    p.align_video_ladders().unwrap();
    assert!(p.periods.iter().all(|period| period.video.len() == 1));
    p.periods = vec![ladder(&[144, 720]), ladder(&[144])];
    p.periods[1].video[0].mime = "video/webm".into();
    assert!(p.align_video_ladders().is_err());
}

#[test]
fn disjoint_ladders_retain_distinct_ranks_and_original_segment_identifiers() {
    let mut p = parse(&sample(r#"<SegmentTemplate duration="2" media="s.m4s"/>"#)).unwrap();
    p.periods = vec![
        ladder(&[144, 360, 720, 1080]),
        ladder(&[240, 480, 960]),
        ladder(&[180, 270, 540, 900, 1440]),
    ];
    for level in &mut p.periods[1].video {
        level.mime = r#"video/mp4; codecs="avc1.640028""#.into();
    }
    p.align_video_ladders().unwrap();
    for (period, heights) in
        p.periods
            .iter()
            .zip([[144, 360, 1080], [240, 480, 960], [180, 540, 1440]])
    {
        assert_eq!(
            period.video.iter().map(|r| r.bandwidth).collect::<Vec<_>>(),
            heights
        );
    }
    assert_eq!(
        p.periods[0].video[2].segments.get(0).unwrap().media.path,
        "3-1.m4s"
    );
    assert_eq!(
        p.periods[2].video[1].segments.get(0).unwrap().media.path,
        "2-1.m4s"
    );
}

#[test]
fn disjoint_ladders_use_the_lowest_common_codec_rank_when_only_one_survives() {
    let mut p = parse(&sample(r#"<SegmentTemplate duration="2" media="s.m4s"/>"#)).unwrap();
    p.periods = vec![ladder(&[144, 240, 720]), ladder(&[360])];
    p.periods[0].video[0].mime = r#"video/mp4; codecs="av01.0.08M.08""#.into();
    p.align_video_ladders().unwrap();
    assert!(p.periods.iter().all(|period| period.video.len() == 1));
    assert_eq!(p.periods[0].video[0].bandwidth, 240);
    assert_eq!(p.periods[1].video[0].bandwidth, 360);
}

#[test]
fn durations_follow_the_full_xml_schema_form() {
    for (text, expected) in [
        ("PT6S", 6.),
        ("PT0.5S", 0.5),
        ("PT1H2M3.5S", 3723.5),
        ("P1D", 86_400.),
        ("P1DT2H", 93_600.),
        ("P0Y0M0DT0H3M30.000S", 210.),
        ("P1M", 2_592_000.),
        ("PT1M", 60.),
        ("PT482136H12M4S", 482_136. * 3600. + 724.),
        (" PT2S ", 2.),
    ] {
        assert_eq!(time(text), Ok(seconds(expected)), "{text}");
    }
    for text in [
        "", "P", "PT", "P1DT", "6S", "T6S", "PT-6S", "-PT6S", "PT6", "PTS", "PT1S2H", "P1H",
        "PTinfS", "PT1e3S", "P200Y",
    ] {
        assert!(duration(text).is_err(), "{text}");
    }
}

#[test]
fn a_representation_without_a_codec_is_skipped_and_the_rest_play() {
    let template = r#"<SegmentTemplate duration="2" media="$RepresentationID$-$Number$.m4s" initialization="$RepresentationID$.mp4"/>"#;
    let xml = format!(
        r#"<MPD mediaPresentationDuration="P0Y0M0DT0H0M6.000S"><Period>
            <AdaptationSet contentType="video">{template}
                <Representation id="plain" bandwidth="100"/>
                <Representation id="main" bandwidth="200" codecs="avc1.42E01E"/>
            </AdaptationSet>
            <AdaptationSet contentType="audio">{template}
                <Representation id="sound" bandwidth="64"/>
            </AdaptationSet>
        </Period></MPD>"#
    );
    let p = parse(&xml).unwrap();
    assert_eq!(p.duration, Some(seconds(6.)));
    assert_eq!(p.periods[0].video.len(), 1);
    assert_eq!(p.periods[0].video[0].bandwidth, 200);
    assert!(p.periods[0].audio.is_empty());
    assert_eq!(
        parse(&xml.replace(r#" codecs="avc1.42E01E""#, "")).err(),
        Some("No playable DASH representation.")
    );
}

#[test]
fn a_viewer_goes_back_as_far_as_the_service_keeps_its_media() {
    // Five hours are over.
    let hour = 3600.;
    let window = |depth: &str, template: &str| {
        let live = format!(r#"<MPD type="dynamic" availabilityStartTime="epoch" {depth} "#);
        let xml = sample(template).replace("<MPD ", &live);
        let xml = xml.replace(r#"mediaPresentationDuration="PT6S""#, "");
        let now = Some(seconds(5. * hour));
        let window = parse_at(&xml, false, |_| now).unwrap().window.unwrap();
        (window.end - window.start).as_seconds()
    };
    let numbered = r#"<SegmentTemplate duration="2" media="$Number$"/>"#;
    let listed = r#"<SegmentTemplate media="$Time$"><SegmentTimeline><S t="0" d="2" r="8999"/>
        </SegmentTimeline></SegmentTemplate>"#;
    let open = listed.replace("8999", "-1");
    for template in [numbered, listed, &open] {
        assert_eq!(
            window(r#"timeShiftBufferDepth="PT5H""#, template),
            5. * hour
        );
        assert_eq!(
            window(r#"timeShiftBufferDepth="PT10M""#, template),
            hour / 6.
        );
    }
    assert_eq!(window("", listed), 5. * hour, "all that it lists");
    // Nobody lists these, and some services count from 1970.
    assert_eq!(window("", numbered), hour);
    assert_eq!(window("", &open), hour);
    let short = r#"<SegmentTemplate duration="1" timescale="10" media="$Number$"/>"#;
    let most = MAX_SEGMENTS as f64 / 10.;
    let near = |a: f64| (a - most).abs() < 0.001;
    assert!(near(window(r#"timeShiftBufferDepth="PT5H""#, short)));
}

#[test]
fn a_period_that_is_long_over_needs_a_list_to_count() {
    let period = |start: &str, template: &str| {
        format!(
            r#"<Period start="{start}"><AdaptationSet contentType="video" codecs="avc1">
            {template}<Representation bandwidth="1"/></AdaptationSet></Period>"#
        )
    };
    let starts = |template: &str| {
        let periods = period("PT0S", template) + &period("PT1H", template);
        let live = r#"<MPD type="dynamic" availabilityStartTime="epoch">"#;
        let xml = format!("{live}{periods}</MPD>");
        let read = parse_at(&xml, false, |_| Some(seconds(10_000.))).unwrap();
        let starts = read.periods.iter().map(|p| p.start.as_seconds());
        starts.collect::<Vec<_>>()
    };
    let numbered = r#"<SegmentTemplate duration="2" media="$Number$"/>"#;
    assert_eq!(starts(numbered), [3600.]);
    let listed = r#"<SegmentTemplate media="$Time$"><SegmentTimeline><S t="0" d="2" r="1799"/>
        </SegmentTimeline></SegmentTemplate>"#;
    assert_eq!(starts(listed), [0., 3600.]);
}

#[test]
fn the_main_sound_comes_first_and_then_what_the_manifest_lists_first() {
    let set = |id: &str, role: &str, bandwidth: u32| {
        format!(
            r#"<AdaptationSet contentType="audio" codecs="mp4a.40.2" lang="{id}">
            <Role schemeIdUri="urn:mpeg:dash:role:2011" value="{role}"/>
            <SegmentTemplate duration="2" media="$Number$"/>
            <Representation bandwidth="{bandwidth}"/></AdaptationSet>"#
        )
    };
    let sets = [("fr", "dub", 9), ("de", "dub", 1), ("en", "main", 5)];
    let sets: String = sets.map(|(id, role, rate)| set(id, role, rate)).concat();
    let video = sample(r#"<SegmentTemplate duration="2" media="$Number$"/>"#);
    let xml = video.replace("</Period>", &format!("{sets}</Period>"));
    let all = &parse(&xml).unwrap().periods[0].audio;
    let languages = all.iter().map(|r| r.language.as_str());
    assert!(languages.eq(["en", "fr", "de"]));
}

#[test]
fn a_sound_has_the_name_that_the_manifest_gives_it() {
    let names = |tags: &str, set: &str, inside: &str| {
        let xml = sample(r#"<SegmentTemplate duration="2" media="$Number$"/>"#);
        let sound = format!(
            r#"<AdaptationSet contentType="audio" codecs="mp4a.40.2" {tags}>{set}
            <SegmentTemplate duration="2" media="$Number$"/>
            <Representation id="a">{inside}</Representation></AdaptationSet></Period>"#
        );
        let film = parse(&xml.replace("</Period>", &sound)).unwrap();
        film.periods[0].audio[0].label.clone()
    };
    let (english, told) = (
        "<Label>English</Label>",
        "<Label>Director's commentary</Label>",
    );
    assert_eq!(names(r#"lang="en""#, english, ""), "English");
    assert_eq!(
        names(r#"lang="en""#, english, told),
        "Director's commentary"
    );
    assert_eq!(names(r#"lang="en""#, "<Label> </Label>", ""), "en");
    assert_eq!(names(r#"lang="en""#, "", ""), "en");
    assert_eq!(names("", "", ""), "a");
    // The name of a picture is its height.
    let video = sample(r#"<Label>Main</Label><SegmentTemplate duration="2" media="$Number$"/>"#);
    let film = parse(&video.replace("bandwidth", r#"height="720" bandwidth"#)).unwrap();
    assert_eq!(film.periods[0].video[0].label, "720p");
}

#[test]
fn a_long_ladder_plays_from_its_first_representations() {
    let mut xml = String::from(
        r#"<MPD mediaPresentationDuration="PT6S"><Period><AdaptationSet contentType="video" codecs="avc1.42E01E">
            <SegmentTemplate duration="2" media="$RepresentationID$-$Number$.m4s" initialization="$RepresentationID$.mp4"/>"#,
    );
    for index in 0..MAX_VARIANTS + 44 {
        xml += &format!(
            r#"<Representation id="r{index}" bandwidth="{}"/>"#,
            index + 1
        );
    }
    xml += "</AdaptationSet></Period></MPD>";
    let p = parse(&xml).unwrap();
    assert_eq!(p.periods[0].video.len(), MAX_VARIANTS);
    assert_eq!(
        p.periods[0].video[MAX_VARIANTS - 1].bandwidth,
        MAX_VARIANTS as u64
    );
}

#[test]
fn a_period_may_start_decades_after_availability_began() {
    let xml = r#"<MPD type="dynamic" timeShiftBufferDepth="PT30S">
        <Period start="P19900DT1H">
            <AdaptationSet contentType="video" codecs="avc1.42E01E">
                <SegmentTemplate timescale="1" media="$Time$.m4s" initialization="i.mp4">
                    <SegmentTimeline><S t="0" d="2" r="4"/></SegmentTimeline>
                </SegmentTemplate>
                <Representation id="main" bandwidth="200"/>
            </AdaptationSet>
        </Period></MPD>"#;
    let p = parse(xml).unwrap();
    assert_eq!(p.periods[0].start, seconds(19_900. * 86_400. + 3600.));
}

#[test]
fn a_padded_audio_tail_ends_with_its_period() {
    let xml = sample(
        r#"<SegmentTemplate timescale="48000" media="$Number$.m4s">
        <SegmentTimeline><S t="0" d="92168"/><S d="96256" r="1"/><S d="4096"/></SegmentTimeline>
    </SegmentTemplate>"#,
    );
    let representation = parse(&xml).unwrap().periods.remove(0).video.remove(0);
    let index = representation.segments;
    // The list says 776 ticks more.
    assert_eq!(index.end(), seconds(6.));
    assert!(!index.covered(0, Time::ZERO));
    assert!(index.covered(0, index.start(1).unwrap()));
    assert!(!index.covered(1, index.start(1).unwrap()));
    assert!(index.covered(3, index.end()));
    assert!(!index.covered(4, index.end()));
}

#[test]
fn availability_lead_opens_the_incomplete_segment_without_advertising_future_time() {
    let source = r#"<MPD type="dynamic" availabilityStartTime="clock" suggestedPresentationDelay="PT1S">
    <Period><AdaptationSet contentType="video" codecs="avc1.42E01E">
    <SegmentTemplate duration="2" initialization="init" media="$Number$.m4s"
     availabilityTimeComplete="false" availabilityTimeOffset="1.5"/>
    <Representation id="v" bandwidth="200"/>
    </AdaptationSet></Period></MPD>"#;
    let read = |s: &str| parse_at(s, false, |_| Some(seconds(4.6)));
    let p = read(source).unwrap();
    let v = &p.periods[0].video[0];
    assert!(v.chunked);
    assert_eq!(v.segments.len(), 3);
    assert_eq!(p.window.unwrap().end, seconds(4.6));
    let complete = read(&source.replace("false", "true")).unwrap();
    assert_eq!(complete.periods[0].video[0].segments.len(), 2);
    let bounded = read(&source.replace("<Period>", r#"<Period duration="PT4S">"#)).unwrap();
    assert_eq!(bounded.periods[0].video[0].segments.len(), 2);
    for lead in ["NaN", "-1", "1e60"] {
        assert!(read(&source.replace("1.5", lead)).is_err());
    }
}

#[test]
fn live_segments_use_the_lead_of_each_first_base_url() {
    let source = r#"<MPD type="dynamic" availabilityStartTime="clock">
    <BaseURL availabilityTimeComplete="false" availabilityTimeOffset="1.25">primary/</BaseURL>
    <BaseURL availabilityTimeComplete="true" availabilityTimeOffset="20">backup/</BaseURL>
    <Period><BaseURL availabilityTimeOffset="0.75">live/</BaseURL>
    <AdaptationSet contentType="video" codecs="avc1.42E01E">
    <SegmentTemplate duration="4" initialization="init" media="$Number$.m4s" availabilityTimeOffset="1"/>
    <Representation id="v" bandwidth="200"/>
    </AdaptationSet></Period></MPD>"#;
    let read = |s: &str, now| parse_at(s, false, |_| Some(seconds(now)));
    let count = |s: &str, now| read(s, now).unwrap().periods[0].video[0].segments.len();
    assert_eq!(count(source, 8.999), 2);
    let p = read(source, 9.).unwrap();
    let v = &p.periods[0].video[0];
    assert!(v.chunked);
    assert_eq!(v.segments.len(), 3);
    assert_eq!(p.window.unwrap().end, seconds(9.));
    let base_only = source
        .replace("1.25", "2.25")
        .replace(r#" availabilityTimeOffset="1""#, "");
    assert_eq!(count(&base_only, 9.), 3);
    assert_eq!(count(&source.replace("false", "true"), 9.), 2);
    let template = source
        .replace(r#"Complete="false""#, r#"Complete="true""#)
        .replace("duration=", r#"availabilityTimeComplete="0" duration="#);
    assert_eq!(count(&template, 9.), 3);
    assert!(read(&source.replace("1.25", "28.25"), 9.).is_ok());
    for bad in ["28.251", "-1", "NaN", "1e60"] {
        assert!(read(&source.replace("1.25", bad), 9.).is_err());
    }
}

#[test]
fn list_attributes_and_addresses_inherit_independently() {
    let xml = sample(
        r#"<SegmentList timescale="10">
        <Initialization range="0-99"/>
        <SegmentTimeline><S d="20" r="2"/></SegmentTimeline>
        <SegmentURL mediaRange="100-199"/><SegmentURL mediaRange="200-299"/>
        <SegmentURL mediaRange="300-399"/>
        </SegmentList>"#,
    )
    .replace(
        "<BaseURL>v/</BaseURL>",
        r#"<BaseURL>v.mp4?token=sample</BaseURL><SegmentList startNumber="11"/>"#,
    );
    let parsed = parse(&xml).unwrap();
    let track = &parsed.periods[0].video[0];
    assert_eq!(track.bases, ["../", "v.mp4?token=sample"]);
    let last = track.segments.get(2).unwrap();
    assert_eq!((last.number, last.start), (13, seconds(4.)));
    assert_eq!(last.duration, seconds(2.));
    assert_eq!(last.init.unwrap().range, Some((0, 99)));
    assert_eq!(last.media.path, "#");
    assert_eq!(last.media.range, Some((300, 399)));
    let child = xml.replace(r#"startNumber="11"/>"#, r#"startNumber="11"><SegmentURL media="a"/><SegmentURL media="b"/><SegmentURL media="c"/></SegmentList>"#);
    let parsed = parse(&child).unwrap();
    let last = parsed.periods[0].video[0].segments.get(2).unwrap();
    assert_eq!(last.media.path, "c");
    assert_eq!(last.media.range, None);
    assert!(parse(&child.replace(r#"<SegmentURL media="c"/>"#, "")).is_err());
    assert!(parse(&xml.replace("200-299", "500-100")).is_err());
}

#[test]
fn live_open_repeat_skips_the_matching_addresses() {
    let xml = sample(
        r#"<SegmentList startNumber="21">
        <SegmentTimeline><S d="2" r="-1"/></SegmentTimeline>
        <SegmentURL media="expired"/><SegmentURL media="recent"/><SegmentURL media="latest"/>
        </SegmentList>"#,
    )
    .replace(
        "<MPD ",
        r#"<MPD type="dynamic" availabilityStartTime="epoch" timeShiftBufferDepth="PT4S" "#,
    );
    let parsed = parse_at(&xml, false, |_| Some(seconds(6.))).unwrap();
    let index = &parsed.periods[0].video[0].segments;
    assert_eq!(index.len(), 2);
    let first = index.get(0).unwrap();
    assert_eq!((first.number, first.start), (22, seconds(2.)));
    assert_eq!(first.media.path, "recent");
    assert_eq!(index.get(1).unwrap().media.path, "latest");
    let missing = xml.replace(r#"<SegmentURL media="expired"/>"#, "");
    assert!(parse_at(&missing, false, |_| Some(seconds(6.))).is_err());
}

#[test]
fn explicit_join_is_relative_to_the_common_window() {
    let window = LiveWindow {
        start: seconds(60.),
        end: seconds(72.),
        join: seconds(69.),
    };
    let behind = |delay| window.join_behind(seconds(delay));
    assert_eq!(behind(9.), Some(seconds(63.)));
    assert_eq!(behind(12.), Some(seconds(60.)));
    assert_eq!(behind(0.001), Some(seconds(71.999)));
    for delay in [0., -1., 12.001] {
        assert_eq!(behind(delay), None);
    }
    assert_eq!(window.join_behind(Time::MAX), None);
}

#[test]
fn a_manifest_without_an_update_period_is_not_read_all_the_time() {
    for (period, expected) in [
        ("PT0S", 2000),
        ("PT0.1S", 250),
        ("PT5S", 5000),
        ("PT2M", 30_000),
    ] {
        let xml = format!(
            r#"<MPD type="dynamic" availabilityStartTime="x" minimumUpdatePeriod="{period}">
            <Period start="PT0S"><AdaptationSet mimeType="video/mp4" codecs="avc1.42E01E">
                <SegmentTemplate media="$Number$.m4s" initialization="i.mp4">
                    <SegmentTimeline><S t="0" d="2" r="3"/></SegmentTimeline>
                </SegmentTemplate>
                <Representation bandwidth="1" id="v"/>
            </AdaptationSet></Period></MPD>"#
        );
        let expected = Duration::from_millis(expected);
        assert_eq!(parse(&xml).unwrap().refresh, Some(expected), "{period}");
    }
}

#[test]
fn alternate_locations_keep_the_rest_of_each_address() {
    let xml = r#"<MPD type="dynamic" availabilityStartTime="x" minimumUpdatePeriod="PT2S">
        <Location>https://b.test/session/live.mpd</Location>
        <BaseURL serviceLocation="alpha">https://a.test/</BaseURL>
        <BaseURL serviceLocation="beta">https://b.test/</BaseURL>
        <ContentSteering defaultServiceLocation="beta">https://s.test/dash</ContentSteering>
        <UTCTiming schemeIdUri="urn:mpeg:dash:utc:http-xsdate:2014" value="https://t.test/?a=1&amp;b=2"/>
        <UTCTiming schemeIdUri="urn:mpeg:dash:utc:ntp:2014" value="ntp.test"/>
        <UTCTiming value='2026-12-22T10:00:00Z' schemeIdUri='urn:mpeg:dash:utc:direct:2014'/>
        <ServiceDescription id="0"><Latency target="3500" max="7000"/></ServiceDescription>
        <Period start="PT0S"><AdaptationSet mimeType="video/mp4" codecs="avc1.42E01E">
            <Representation bandwidth="1" id="v"><BaseURL>v/</BaseURL>
                <SegmentTemplate duration="2" media="$Number$.m4s" initialization="i.mp4"/>
            </Representation>
        </AdaptationSet></Period></MPD>"#;
    let live = parse_at(xml, false, |_| Some(seconds(60.))).unwrap();
    assert_eq!(live.delay, seconds(3.5));
    assert_eq!(
        live.location.as_deref(),
        Some("https://b.test/session/live.mpd")
    );
    assert_eq!(
        live.steering,
        Some(("https://s.test/dash".into(), "beta".into()))
    );
    let video = &live.periods[0].video[0];
    assert_eq!(video.bases, ["https://a.test/", "v/"]);
    let found: Vec<_> = video
        .mirrors
        .iter()
        .map(|m| (m.name.as_str(), m.bases[0].as_str(), m.bases[1].as_str()))
        .collect();
    assert_eq!(
        found,
        [
            ("alpha", "https://a.test/", "v/"),
            ("beta", "https://b.test/", "v/")
        ]
    );
    assert_eq!(
        clocks(xml),
        [
            ("http-xsdate", "https://t.test/?a=1&b=2".into()),
            ("direct", "2026-12-22T10:00:00Z".into())
        ]
    );
    // One location needs no alternatives.
    let single = xml.replace(
        r#"<BaseURL serviceLocation="beta">https://b.test/</BaseURL>"#,
        "",
    );
    let live = parse_at(&single, false, |_| Some(seconds(60.))).unwrap();
    assert!(live.periods[0].video[0].mirrors.is_empty());
}

#[test]
fn a_long_film_with_many_qualities_opens() {
    // Three hours in two-second segments whose sound alternates in length.
    let picture = (0..12).map(|n| {
        format!(
            r#"<Representation id="v{n}" bandwidth="{}" codecs="avc1.640028" height="{}"/>"#,
            (n + 1) * 500_000,
            (n + 1) * 90
        )
    });
    let sound: String = (0..5400)
        .map(|n| format!("<S d=\"{}\"/>\n", 95_744 + 512 * (n % 2)))
        .collect();
    let sounds = (0..6).map(|n| {
        format!(
            r#"<AdaptationSet contentType="audio" lang="l{n}"><SegmentTemplate timescale="48000" media="a{n}-$Time$.m4s"
            initialization="a{n}.mp4"><SegmentTimeline>{sound}</SegmentTimeline></SegmentTemplate>
            <Representation id="a{n}" bandwidth="128000" codecs="mp4a.40.2"/></AdaptationSet>"#
        )
    });
    let mpd = format!(
        r#"<MPD type="static" mediaPresentationDuration="PT3H"><Period>
        <AdaptationSet contentType="video"><SegmentTemplate timescale="1" duration="2" media="$RepresentationID$-$Number$.m4s"
        initialization="$RepresentationID$.mp4"/>{}</AdaptationSet>{}</Period></MPD>"#,
        picture.collect::<String>(),
        sounds.collect::<String>()
    );
    let parsed = parse_at(&mpd, false, |_| None).unwrap();
    let period = &parsed.periods[0];
    assert_eq!((period.video.len(), period.audio.len()), (12, 6));
    assert_eq!(period.video[11].segments.len(), 5400);
    assert_eq!(period.audio[5].segments.len(), 5400);
}

#[test]
fn scrubbing_tracks_are_no_quality_and_the_dynamic_range_is_read() {
    let set = |property: &str, id: &str, bandwidth: u32| {
        format!(
            r#"<AdaptationSet contentType="video">{property}<SegmentTemplate timescale="10" media="{id}-$Time$.m4s" initialization="{id}.mp4">
            <SegmentTimeline><S t="0" d="40"/><S t="39" d="41"/><S d="40"/></SegmentTimeline></SegmentTemplate>
            <Representation id="{id}" bandwidth="{bandwidth}" codecs="hvc1.2.4.L120.90" height="1080"/></AdaptationSet>"#
        )
    };
    let open = |sets: &str| {
        parse_at(
            &format!(
                r#"<MPD type="static" mediaPresentationDuration="PT12S"><Period>{sets}</Period></MPD>"#
            ),
            false,
            |_| None,
        )
    };
    let trick = set(
        r#"<EssentialProperty schemeIdUri="http://dashif.org/guidelines/trickmode" value="1"/>"#,
        "t",
        90_000,
    );
    let film = set(
        r#"<SupplementalProperty schemeIdUri="urn:mpeg:mpegB:cicp:TransferCharacteristics" value="16"/>"#,
        "v",
        5_000_000,
    );
    let parsed = open(&(trick.clone() + &film)).unwrap();
    let video = &parsed.periods[0].video;
    assert_eq!(video.len(), 1);
    assert_eq!(
        (video[0].bandwidth, video[0].range),
        (5_000_000, Some("PQ"))
    );
    // One tick of overlap keeps its written time in the address.
    assert_eq!(video[0].segments.get(1).unwrap().media.path, "v-39.m4s");
    assert!(open(&trick).is_err());
    assert!(open(&film.replace(r#"t="39""#, r#"t="20""#)).is_err());
}

#[test]
fn a_set_that_asks_for_something_unknown_is_never_offered() {
    let property =
        |tag: &str, scheme: &str| format!(r#"<{tag} schemeIdUri="{scheme}" value="1"/>"#);
    let film = |on_set: &str, on_rep: &str| {
        let set = |bandwidth: u32, on_set: &str, on_rep: &str| {
            format!(
                r#"<AdaptationSet mimeType="video/mp4" codecs="avc1.4d401e">{on_set}
                <SegmentTemplate duration="2" media="$Number$"/>
                <Representation bandwidth="{bandwidth}">{on_rep}</Representation></AdaptationSet>"#
            )
        };
        let sets = set(100_000, on_set, on_rep) + &set(900_000, "", "");
        let xml = format!(r#"<MPD mediaPresentationDuration="PT6S"><Period>{sets}</Period></MPD>"#);
        let video = parse(&xml).unwrap().periods.remove(0).video;
        video.into_iter().map(|r| r.bandwidth).collect::<Vec<_>>()
    };
    let unknown = property("EssentialProperty", "urn:example:must-understand");
    assert_eq!(film(&unknown, ""), [900_000]);
    assert_eq!(film("", &unknown), [900_000]);
    assert_eq!(film("<EssentialProperty/>", ""), [900_000]);
    // However many there are, they take no place from the others.
    let many = r#"</Representation><Representation bandwidth="1">"#.repeat(MAX_VARIANTS);
    assert_eq!(film(&unknown, &many), [900_000]);
    // Known, but not for a picture that plays as a film.
    for scheme in ["trickmode", "thumbnail_tile"] {
        let scheme = format!("http://dashif.org/guidelines/{scheme}");
        assert_eq!(film("", &property("EssentialProperty", &scheme)), [900_000]);
    }

    let supplemental = property("SupplementalProperty", "urn:example:must-understand");
    let colours = [
        "ColourPrimaries",
        "TransferCharacteristics",
        "MatrixCoefficients",
    ]
    .map(|name| property("EssentialProperty", &format!("urn:mpeg:mpegB:cicp:{name}")))
    .concat();
    for harmless in [supplemental, colours.clone()] {
        assert_eq!(film(&harmless, ""), [100_000, 900_000]);
        assert_eq!(film("", &harmless), [100_000, 900_000]);
    }
    assert_eq!(film(&(colours + &unknown), ""), [900_000]);
}

#[test]
fn an_unknown_property_also_leaves_out_sound_previews_and_subtitles() {
    const PICTURE: &str = r#"id="film" mimeType="video/mp4" codecs="avc1.4d401e""#;
    const SOUND: &str = r#"mimeType="audio/mp4" codecs="mp4a.40.2""#;
    const TEXT: &str = r#"mimeType="text/vtt""#;
    let set = |attributes: &str, on_set: &str, on_rep: &str| {
        format!(
            r#"<AdaptationSet {attributes}>{on_set}<SegmentTemplate duration="2" media="$Number$"/>
            <Representation>{on_rep}</Representation></AdaptationSet>"#
        )
    };
    let open = |sets: &str| {
        let xml = format!(r#"<MPD mediaPresentationDuration="PT6S"><Period>{sets}</Period></MPD>"#);
        parse(&xml).map(|mut p| p.periods.remove(0))
    };
    let unknown = r#"<EssentialProperty schemeIdUri="urn:example:must-understand" value="1"/>"#;
    let film = [PICTURE, SOUND, TEXT]
        .map(|kind| set(kind, "", ""))
        .concat();
    let trick =
        r#"<EssentialProperty schemeIdUri="http://dashif.org/guidelines/trickmode" value="film"/>"#;
    let tiles = r#"<EssentialProperty schemeIdUri="http://dashif.org/guidelines/thumbnail_tile" value="3x2"/>"#;
    for (attributes, known) in [
        (SOUND, ""),
        (r#"mimeType="video/mp4" codecs="avc1.4d401e""#, trick),
        (r#"mimeType="image/jpeg""#, tiles),
        (TEXT, ""),
    ] {
        let extra = |on_set: &str, on_rep: &str| {
            let mut other = set(attributes, &format!("{known}{on_set}"), on_rep);
            if known == trick {
                other = other.replace("media=", r#"initialization="i" media="#);
            }
            let p = open(&(film.clone() + &other)).unwrap();
            p.audio.len() + p.trick.len() + p.images.len() + p.text.len() - 2
        };
        let found = [extra("", ""), extra(unknown, ""), extra("", unknown)];
        assert_eq!(found, [1, 0, 0], "{attributes}");
    }
    for unreadable in [
        tiles.replace("3x2", "100x1"),
        tiles.replace("3x2", "junk"),
        tiles.replace("dashif", "example"),
    ] {
        let images = |on_set: &str, on_rep: &str| {
            let previews = set(r#"mimeType="image/jpeg""#, on_set, on_rep);
            open(&(film.clone() + &previews)).unwrap().images.len()
        };
        let optional = unreadable.replace("Essential", "Supplemental");
        let found = [images(&unreadable, ""), images("", &unreadable)];
        assert_eq!((found, images(&optional, "")), ([0, 0], 1), "{unreadable}");
    }
    // Without its only picture or sound, a film says why it does not play.
    for (on_picture, on_sound) in [(unknown, ""), ("", unknown)] {
        let sets = set(PICTURE, on_picture, "") + &set(SOUND, on_sound, "");
        assert_eq!(open(&sets).err(), Some(UNKNOWN));
    }
    let locked = set(PICTURE, unknown, "") + &set(PICTURE, "<ContentProtection/>", "");
    assert_eq!(open(&locked).err(), Some(PROTECTED));
}

#[test]
fn a_live_presentation_that_states_its_end_is_over_after_it() {
    let xml = r#"<MPD type="dynamic" availabilityStartTime="x" mediaPresentationDuration="PT20S"
        minimumUpdatePeriod="PT2S" timeShiftBufferDepth="PT60S"><Period start="PT0S"><AdaptationSet
        contentType="video" mimeType="video/mp4"><SegmentTemplate initialization="i" media="$Number$"
        duration="4"/><Representation id="v" bandwidth="1" codecs="avc1.4d401e"/></AdaptationSet>
        </Period></MPD>"#;
    let read = |now| parse_at(xml, false, |_| Some(seconds(now))).unwrap();
    let live = read(10.);
    assert_eq!((live.refresh.is_some(), live.duration), (true, None));
    assert_eq!(live.periods[0].video[0].segments.len(), 2);
    let over = read(33.);
    assert_eq!((over.refresh, over.duration), (None, Some(seconds(20.))));
    let segments = &over.periods[0].video[0].segments;
    assert_eq!((segments.len(), segments.end()), (5, seconds(20.)));
}

#[test]
fn listed_addresses_have_one_limit_for_all_tracks_together() {
    let urls = r#"<SegmentURL media="a"/>"#.repeat(MAX_SEGMENTS);
    let film = |tracks: usize| {
        let track = r#"<Representation id="v"/>"#.repeat(tracks);
        parse(&format!(
            r#"<MPD mediaPresentationDuration="PT{MAX_SEGMENTS}S"><Period>
            <SegmentList duration="1">{urls}</SegmentList>
            <AdaptationSet mimeType="video/mp4" codecs="avc1">{track}</AdaptationSet>
            </Period></MPD>"#
        ))
    };
    let most = MAX_ADDRESSES / MAX_SEGMENTS;
    let tracks = &film(most).unwrap().periods[0].video;
    assert!(
        tracks
            .iter()
            .all(|track| track.segments.len() == MAX_SEGMENTS)
    );
    assert_eq!(film(most + 1).err(), Some("Too many DASH segments."));
}
