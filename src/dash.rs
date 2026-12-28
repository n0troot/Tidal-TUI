//! Parses the MPEG-DASH manifests Tidal returns into a flat list of segments.

use anyhow::{Context, Result, bail};
use roxmltree::Document;

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub url: String,
    /// Where this segment starts, in seconds.
    pub start: f64,
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub init_url: String,
    pub segments: Vec<Segment>,
    pub duration: f64,
}

pub fn parse(xml: &str) -> Result<Manifest> {
    let doc = Document::parse(xml).context("unreadable stream manifest")?;
    if doc.descendants().any(|n| n.has_tag_name_local("ContentProtection")) {
        bail!("this track is copy-protected and can't be played here");
    }
    let rep = doc.descendants().find(|n| n.has_tag_name_local("Representation"));
    let id = rep.and_then(|r| r.attribute("id")).unwrap_or("");
    let bandwidth = rep.and_then(|r| r.attribute("bandwidth")).unwrap_or("");
    let fill = |t: &str| t.replace("$RepresentationID$", id).replace("$Bandwidth$", bandwidth);

    let template = doc
        .descendants()
        .find(|n| n.has_tag_name_local("SegmentTemplate"))
        .context("stream manifest has no segments")?;
    let num = |n: roxmltree::Node, a: &str| n.attribute(a).and_then(|v| v.parse::<u64>().ok());
    let init_url = fill(template.attribute("initialization").context("manifest has no init segment")?);
    let media = fill(template.attribute("media").context("manifest has no media template")?);
    let timescale = num(template, "timescale").unwrap_or(1).max(1) as f64;
    let mut number = num(template, "startNumber").unwrap_or(1);

    let mut segments = Vec::new();
    let mut origin = None;
    let mut time = 0u64;
    for s in template.descendants().filter(|n| n.has_tag_name_local("S")) {
        time = num(s, "t").unwrap_or(time);
        let origin = *origin.get_or_insert(time);
        let d = num(s, "d").context("segment has no duration")?;
        for _ in 0..=num(s, "r").unwrap_or(0).min(100_000) {
            segments.push(Segment {
                url: media.replace("$Number$", &number.to_string()).replace("$Time$", &time.to_string()),
                start: (time - origin) as f64 / timescale,
            });
            number += 1;
            time += d;
        }
    }
    if segments.is_empty() {
        bail!("stream manifest lists no segments");
    }
    let duration = (time - origin.unwrap_or(0)) as f64 / timescale;
    Ok(Manifest { init_url, segments, duration })
}

impl Manifest {
    /// Index of the segment containing `secs`.
    pub fn segment_at(&self, secs: f64) -> usize {
        self.segments.partition_point(|s| s.start <= secs).saturating_sub(1)
    }
}

trait LocalName {
    fn has_tag_name_local(&self, name: &str) -> bool;
}
impl LocalName for roxmltree::Node<'_, '_> {
    fn has_tag_name_local(&self, name: &str) -> bool {
        self.is_element() && self.tag_name().name() == name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MPD: &str = r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011"><Period><AdaptationSet>
      <Representation id="FLAC,44100,16" codecs="flac" bandwidth="900000" audioSamplingRate="44100">
      <SegmentTemplate timescale="44100" initialization="https://x/0.mp4?a=1&amp;b=2" media="https://x/$Number$.mp4?a=1&amp;b=2" startNumber="1">
      <SegmentTimeline><S d="176128" r="2"/><S d="44100"/></SegmentTimeline></SegmentTemplate>
      </Representation></AdaptationSet></Period></MPD>"#;

    #[test]
    fn expands_the_segment_timeline() {
        let m = parse(MPD).unwrap();
        assert_eq!(m.init_url, "https://x/0.mp4?a=1&b=2");
        assert_eq!(m.segments.len(), 4);
        assert_eq!(m.segments[3].url, "https://x/4.mp4?a=1&b=2");
        assert!((m.duration - (176128.0 * 3.0 / 44100.0 + 1.0)).abs() < 1e-9);
    }

    #[test]
    fn finds_the_segment_for_a_time() {
        let m = parse(MPD).unwrap();
        assert_eq!(m.segment_at(0.0), 0);
        assert_eq!(m.segment_at(3.9), 0);
        assert_eq!(m.segment_at(4.0), 1);
        assert_eq!(m.segment_at(999.0), 3);
    }

    #[test]
    fn refuses_protected_streams() {
        let xml = MPD.replace("<Representation", "<ContentProtection/><Representation");
        assert!(parse(&xml).unwrap_err().to_string().contains("copy-protected"));
    }
}
