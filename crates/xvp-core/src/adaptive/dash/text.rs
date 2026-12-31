//! Optional DASH text tracks. Reuse the media index for segmented subtitles,
//! including inherited templates, byte ranges and presentation time offsets.

use super::{
    Budget, Index, Inherited, MAX_REFERENCE, MAX_VARIANTS, Node, Rendition, Resource, Result,
    Timeline, Window, child, is_understood, rendition,
};
use crate::time::{Time, Timescale};

const VTT: &str = "text/vtt";
const TTML: &str = "application/ttml+xml";

// DASH-IF IOP §6.4.3. An unnumbered language list can only suggest an
// order. Use the first service when the descriptor has no value at all.
pub(super) fn closed_captions(set: Node) -> Vec<crate::adaptive::hls::ClosedCaption> {
    use crate::{adaptive::hls::ClosedCaption, captions::broadcast::Service};
    let mut list: Vec<ClosedCaption> = Vec::new();
    for tag in set.children().filter(|n| n.has_tag_name("Accessibility")) {
        let digital = match tag.attribute("schemeIdUri") {
            Some("urn:scte:dash:cc:cea-608:2015") => false,
            Some("urn:scte:dash:cc:cea-708:2015") => true,
            _ => continue,
        };
        let value = tag.attribute("value").unwrap_or_default();
        for (index, item) in value.split(';').take(63).enumerate() {
            let item = item.trim();
            let (service, language) = if let Some((id, metadata)) = item.split_once('=') {
                if digital {
                    let Some(n @ 1..=63) = id.parse().ok() else {
                        continue;
                    };
                    let lang = metadata
                        .split(',')
                        .find_map(|s| s.trim().strip_prefix("lang:"));
                    (Service::Digital(n), lang.unwrap_or_default())
                } else {
                    let Some(channel @ Service::Analog(_)) = Service::parse(id) else {
                        continue;
                    };
                    (channel, metadata)
                }
            } else if digital {
                (Service::Digital(index as u8 + 1), item)
            } else if index < 4 {
                (Service::Analog(index as u8 + 1), item)
            } else {
                continue;
            };
            if (!value.is_empty() && language.is_empty())
                || language.len() > 35
                || !language
                    .bytes()
                    .all(|c| c.is_ascii_alphabetic() || c == b'-')
                || list.iter().any(|c| c.service == service)
            {
                continue;
            }
            list.push(ClosedCaption {
                service,
                label: service.instream_id(),
                language: language.to_owned(),
            });
        }
    }
    list
}

pub(super) fn is_text(rep: Node, set: Node) -> bool {
    let attr = |name| rep.attribute(name).or_else(|| set.attribute(name));
    match attr("contentType") {
        Some("text") => return true,
        None | Some("application") => {}
        _ => return false,
    }
    match attr("mimeType") {
        Some("application/mp4") => matches!(
            attr("codecs")
                .filter(|s| s.len() <= 256)
                .and_then(|s| s.trim().split('.').next()),
            Some("wvtt" | "stpp")
        ),
        Some(mime) => mime == TTML || mime.starts_with("text/"),
        None => false,
    }
}

fn format(rep: Node, set: Node) -> Option<&'static str> {
    if !is_text(rep, set) {
        return None;
    }
    let attr = |name| rep.attribute(name).or_else(|| set.attribute(name));
    let codec = attr("codecs").unwrap_or("");
    if codec.len() > 256 {
        return None;
    }
    match (attr("mimeType")?, codec.trim()) {
        (VTT, "" | "vtt" | "webvtt") => Some(VTT),
        (TTML, "" | "ttml") => Some(TTML),
        ("application/mp4", "wvtt") => Some("wvtt"),
        ("application/mp4", "stpp" | "stpp.ttml.im1t" | "stpp.ttml.im1i") => Some("stpp"),
        _ => None,
    }
}

pub(super) fn discover<'a, 'input>(
    period: Node<'a, 'input>,
    window: Window,
    budget: &mut Budget,
    shared: &mut Inherited<'a, 'input>,
    grows: &mut Option<Time>,
) -> Vec<Rendition> {
    let mut tracks = Vec::new();
    let protected = |node| child(node, "ContentProtection").is_some();
    if period.ancestors().any(protected) {
        return tracks;
    }
    let mut attempts = 0;
    for set in period
        .children()
        .filter(|n| n.has_tag_name("AdaptationSet"))
    {
        if protected(set) || !is_understood(set, None) {
            continue;
        }
        for rep in set.children().filter(|n| n.has_tag_name("Representation")) {
            let Some(mime) = format(rep, set) else {
                continue;
            };
            if protected(rep) || !is_understood(rep, None) {
                continue;
            }
            if attempts == MAX_VARIANTS {
                return tracks;
            }
            // Bound retries even when many invalid representations share
            // a long timeline. Only successful parses consume the MPD budget.
            attempts += 1;
            let mut trial = *budget;
            if let Ok(Some(track)) = rendition(rep, window, &mut trial, Some(mime), shared, grows) {
                let init = track.segments.init.as_ref().map_or(0, |r| r.path.len());
                if trial.charge(track.label.len() + init + mime.len()).is_err() {
                    continue;
                }
                *budget = trial;
                tracks.push(track);
            }
        }
    }
    tracks
}

pub(super) fn label<'a, 'input>(
    rep: Node<'a, 'input>,
    language: &str,
    shared: &mut Inherited<'a, 'input>,
) -> String {
    rep.ancestors()
        .take(2)
        .find_map(|n| {
            let label = shared.child(n, "Label")?;
            shared.trimmed(label).filter(|s| !s.is_empty())
        })
        .or_else(|| (!language.is_empty()).then_some(language))
        .or_else(|| rep.attribute("id"))
        .unwrap_or_default()
        .chars()
        .take(128)
        .collect()
}

pub(super) fn local_file<'a, 'input>(
    rep: Node<'a, 'input>,
    bases: &[String],
    shared: &mut Inherited<'a, 'input>,
) -> bool {
    // A reference without a path can only address a local media file,
    // never the MPD itself or an inherited directory.
    rep.ancestors()
        .take(2)
        .any(|n| shared.child(n, "BaseURL").is_some())
        && bases.last().is_some_and(|url| {
            let path = url.split(['?', '#']).next().unwrap_or("");
            !path.is_empty() && !path.ends_with('/')
        })
}

pub(super) fn standalone<'a, 'input>(
    format: &str,
    nodes: &[Node<'a, 'input>],
    local_file: bool,
    shared: &mut Inherited<'a, 'input>,
) -> Result<bool> {
    let mp4 = matches!(format, "wvtt" | "stpp");
    let mut init = false;
    for &node in nodes {
        if node.tag_name() != nodes[0].tag_name() {
            return Err("Mixed DASH text addressing.");
        }
        if node.has_attribute("indexRange") || shared.child(node, "RepresentationIndex").is_some() {
            return Err("Unsupported DASH text index.");
        }
        for key in ["media", "initialization"] {
            if let Some(template) = node.attribute(key)
                && (template.len() > MAX_REFERENCE || template.trim().is_empty())
            {
                return Err("Invalid DASH text template.");
            }
        }
        init |= node.has_attribute("initialization");
        if let Some(source) = shared.child(node, "Initialization") {
            if !local_file && !source.has_attribute("sourceURL") {
                return Err("Missing DASH text initialization source.");
            }
            init = true;
        }
    }
    if init != mp4 {
        return Err("Unsupported DASH text initialization.");
    }
    if nodes
        .first()
        .is_some_and(|n| !n.has_tag_name("SegmentBase"))
    {
        return Ok(false);
    }
    if mp4 || !local_file {
        return Err("Missing DASH text document.");
    }
    Ok(true)
}

// DASH-IF restricted timing model §15. A standalone document's zero is
// the period start, even if a presentationTimeOffset was supplied.
pub(super) fn document(window: Window, budget: &mut Budget) -> Result<Index> {
    let duration = window
        .duration
        .filter(|&d| !window.live && d > Time::ZERO)
        .ok_or("Missing DASH text period duration.")?;
    let scale = Timescale::NANOSECONDS;
    let ticks = u64::try_from(scale.ceil(duration)).unwrap_or(1);
    let mut timing = Timeline::default();
    timing.push(0, ticks, 1, 1)?;
    budget.list(1)?;
    Ok(Index {
        offset: Time::ZERO,
        until: Time::MAX,
        timing,
        first: 1,
        scale,
        init: None,
        media: String::new(),
        id: String::new(),
        bandwidth: 0,
        list: vec![Resource {
            path: String::new(),
            range: None,
        }],
    })
}

#[cfg(test)]
mod tests;
