//! Parses the MPEG-DASH manifests Tidal returns into a flat list of segments.

use anyhow::{Context, Result, bail};
use roxmltree::Document;

#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub url: String,
    /// Where this segment starts, in seconds.
    pub start: f64,
}

/// How a song is stored.
#[derive(Clone, Debug, PartialEq)]
pub struct Format {
    pub codec: String,
    /// Missing for compressed formats, which have none.
    pub bits: Option<u32>,
    pub rate: u32,
    pub kbps: u32,
}

impl Format {
    fn khz(&self) -> String {
        // 44.1 but 96, not 96.0.
        (self.rate as f64 / 1000.0).to_string()
    }

    /// "FLAC 24-bit / 96 kHz"
    pub fn quality(&self) -> String {
        let bits = self.bits.map_or(String::new(), |b| format!("{b}-bit / "));
        format!("{} {bits}{} kHz", self.codec, self.khz())
    }

    /// Together with the bitrate, which is that of the preview and so only roughly right.
    pub fn full(&self) -> String {
        format!("{}  ·  ~{} kbps", self.quality(), self.kbps)
    }

    /// "24/96"
    pub fn short(&self) -> String {
        self.bits.map_or(self.codec.clone(), |b| format!("{b}/{}", self.khz()))
    }
}

/// Reads the format from a manifest, where it looks like "FLAC_HIRES,96000,24".
pub fn format(xml: &str) -> Option<Format> {
    let doc = Document::parse(xml).ok()?;
    let rep = doc.descendants().find(|n| n.has_tag_name_local("Representation"))?;
    let codecs = rep.attribute("codecs")?;
    let codec = match codecs {
        "flac" | "fLaC" => "FLAC".to_string(),
        c if c.starts_with("mp4a") => "AAC".to_string(),
        c => c.to_uppercase(),
    };
    Some(Format {
        codec,
        bits: rep.attribute("id").and_then(|id| id.split(',').nth(2)?.parse().ok()),
        rate: rep.attribute("audioSamplingRate")?.parse().ok()?,
        kbps: rep.attribute("bandwidth")?.parse::<u32>().ok()?.div_ceil(1000),
    })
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
    fn reads_the_exact_format() {
        let f = format(MPD).unwrap();
        assert_eq!(f.full(), "FLAC 16-bit / 44.1 kHz  ·  ~900 kbps");
        let f = format(&MPD.replace("FLAC,44100,16", "FLAC_HIRES,96000,24").replace("Rate=\"44100", "Rate=\"96000")).unwrap();
        assert_eq!((f.quality().as_str(), f.short().as_str()), ("FLAC 24-bit / 96 kHz", "24/96"));
        let f = format(&MPD.replace("FLAC,44100,16", "AACLC").replace("\"flac\"", "\"mp4a.40.2\"")).unwrap();
        assert_eq!((f.quality().as_str(), f.bits), ("AAC 44.1 kHz", None));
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
