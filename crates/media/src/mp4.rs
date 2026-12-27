//! Bounded reader for the index of an MP4 file.
//!
//! Written for this crate because the published parsers index into
//! inconsistent tables and panic, reserve memory from untrusted counts, or do
//! not recognise H.265. Only the boxes needed for verification are read.
//! Every length is checked, nothing recurses and media data is never loaded.

use std::io::{self, ErrorKind, Read, Seek, SeekFrom};

/// An hour at 60 fps needs a few megabytes.
const MAX_MOOV: u64 = 64 << 20;
const MAX_FRAMES: u32 = 4_000_000;
const MAX_TOP_LEVEL_BOXES: u32 = 100_000;

#[derive(Debug)]
pub enum ProbeError {
    Io(io::Error),
    Invalid(&'static str),
}

impl From<io::Error> for ProbeError {
    fn from(e: io::Error) -> Self {
        match e.kind() {
            ErrorKind::UnexpectedEof => Self::Invalid("the file ends inside a box"),
            _ => Self::Io(e),
        }
    }
}

type Result<T> = std::result::Result<T, ProbeError>;

fn invalid<T>(reason: &'static str) -> Result<T> {
    Err(ProbeError::Invalid(reason))
}

#[derive(Debug)]
pub struct Movie {
    pub video: VideoTrack,
    pub audio: bool,
    /// The file ends before the media data it declares.
    pub truncated: bool,
}

#[derive(Debug)]
pub struct VideoTrack {
    /// `h264`, `h265`, `av1`, `prores`, or the raw sample entry name.
    pub codec: String,
    pub width: u32,
    pub height: u32,
    pub timescale: u32,
    /// Length of the track in `timescale` units, before any edit list.
    pub ticks: u64,
    pub samples: Vec<Sample>,
    /// One-based numbers of the keyframes. `None` means every frame.
    sync: Option<Vec<u32>>,
    /// Contents of `avcC`, empty for other codecs.
    pub avc_config: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub offset: u64,
    pub size: u32,
}

impl VideoTrack {
    pub fn duration_seconds(&self) -> f64 {
        self.ticks as f64 / f64::from(self.timescale)
    }

    /// Average rate, or zero when the track has no length.
    pub fn fps(&self) -> f64 {
        if self.ticks == 0 { 0.0 } else { self.samples.len() as f64 / self.duration_seconds() }
    }

    /// Index of the closest keyframe at or before `index`.
    pub fn keyframe_before(&self, index: usize) -> Option<usize> {
        match &self.sync {
            None => Some(index),
            Some(numbers) => {
                numbers.iter().filter_map(|n| (*n as usize).checked_sub(1)).filter(|n| *n <= index).max()
            }
        }
    }
}

/// Reads the index of a file that is `len` bytes long.
pub fn probe(file: &mut (impl Read + Seek), len: u64) -> Result<Movie> {
    let (moov, mut truncated) = read_moov(file, len)?;
    let mut video = None;
    let mut audio = false;
    for item in Boxes(&moov) {
        let (kind, trak) = item?;
        if &kind != b"trak" {
            continue;
        }
        let mdia = require(trak, b"mdia")?;
        let mut handler = Bytes(require(mdia, b"hdlr")?);
        handler.take(8)?;
        match handler.take(4)? {
            b"soun" => audio |= sample_count(sample_table(mdia)?)? > 0,
            b"vide" if video.is_none() => video = Some(read_video(mdia)?),
            _ => {}
        }
    }
    let Some(video) = video else { return invalid("it has no video track") };
    truncated |= video.samples.iter().any(|s| s.offset.saturating_add(s.size.into()) > len);
    Ok(Movie { video, audio, truncated })
}

/// Walks the top-level boxes and loads only `moov`.
fn read_moov(file: &mut (impl Read + Seek), len: u64) -> Result<(Vec<u8>, bool)> {
    let mut at = 0;
    let mut moov = None;
    let mut truncated = false;
    for n in 0.. {
        if n == MAX_TOP_LEVEL_BOXES {
            return invalid("it has too many top-level boxes");
        }
        let left = len - at;
        if left < 8 {
            truncated |= left > 0;
            break;
        }
        file.seek(SeekFrom::Start(at))?;
        let mut head = [0; 8];
        file.read_exact(&mut head)?;
        let mut header = 8;
        let mut size = u64::from(u32::from_be_bytes([head[0], head[1], head[2], head[3]]));
        let kind = &head[4..];
        if n == 0 && kind != b"ftyp" {
            return invalid("it does not start with an MP4 header");
        }
        if size == 1 {
            let mut large = [0; 8];
            file.read_exact(&mut large)?;
            header = 16;
            size = u64::from_be_bytes(large);
        } else if size == 0 {
            size = left;
        }
        if size < header {
            return invalid("a box has an impossible size");
        }
        if size > left {
            truncated = true;
            break;
        }
        match kind {
            b"moof" => return invalid("fragmented MP4 is not supported"),
            b"moov" if moov.is_some() => return invalid("it has more than one index"),
            b"moov" => {
                if size > MAX_MOOV {
                    return invalid("its index is too large");
                }
                let mut data = vec![0; (size - header) as usize];
                file.read_exact(&mut data)?;
                moov = Some(data);
            }
            _ => {}
        }
        at += size;
    }
    match moov {
        Some(moov) => Ok((moov, truncated)),
        None if truncated => invalid("the file is incomplete and has no index"),
        None => invalid("it has no index"),
    }
}

fn read_video(mdia: &[u8]) -> Result<VideoTrack> {
    let mut mdhd = Bytes(require(mdia, b"mdhd")?);
    let wide = mdhd.u32()? >> 24 == 1;
    mdhd.take(if wide { 16 } else { 8 })?;
    let timescale = mdhd.u32()?;
    if timescale == 0 {
        return invalid("the video track has no time scale");
    }

    let stbl = sample_table(mdia)?;
    let mut stsd = Bytes(require(stbl, b"stsd")?);
    stsd.take(8)?;
    let Some(entry) = Boxes(stsd.0).next() else { return invalid("the video track has no format") };
    let (kind, entry) = entry?;
    let mut entry = Bytes(entry);
    entry.take(24)?;
    let (width, height) = (entry.u16()?, entry.u16()?);
    entry.take(50)?;
    let codec = match &kind {
        b"avc1" | b"avc3" => "h264".into(),
        b"hvc1" | b"hev1" => "h265".into(),
        b"av01" => "av1".into(),
        b"apco" | b"apcs" | b"apcn" | b"apch" | b"ap4h" | b"ap4x" => "prores".into(),
        other => other.escape_ascii().to_string(),
    };
    let avc_config =
        if codec == "h264" { find(entry.0, b"avcC")?.unwrap_or_default().to_vec() } else { Vec::new() };

    let frames = sample_count(stbl)?;
    if frames == 0 {
        return invalid("the video track has no frames");
    }
    if frames > MAX_FRAMES {
        return invalid("the video track has too many frames");
    }

    let (mut timed, mut ticks) = (0u64, 0u64);
    let mut stts = table(require(stbl, b"stts")?)?;
    while !stts.0.is_empty() {
        let (count, delta) = (u64::from(stts.u32()?), u64::from(stts.u32()?));
        timed += count;
        ticks = ticks.saturating_add(count * delta);
    }
    if timed != u64::from(frames) {
        return invalid("the frame times do not match the frame count");
    }

    let sync = match find(stbl, b"stss")? {
        Some(stss) => Some(table(stss)?.0.as_chunks::<4>().0.iter().map(|n| be_u32(n)).collect()),
        None => None,
    };
    Ok(VideoTrack {
        codec,
        width: width.into(),
        height: height.into(),
        timescale,
        ticks,
        samples: read_samples(stbl, frames)?,
        sync,
        avc_config,
    })
}

/// Combines the size, chunk and offset tables into one list.
fn read_samples(stbl: &[u8], frames: u32) -> Result<Vec<Sample>> {
    let mut stsz = Bytes(require(stbl, b"stsz")?);
    stsz.take(4)?;
    let fixed = stsz.u32()?;
    stsz.take(4)?;
    if fixed == 0 && stsz.0.len() / 4 < frames as usize {
        return invalid("the frame size table ends early");
    }
    let mut sizes = stsz.0.as_chunks::<4>().0.iter().map(|n| be_u32(n));

    let (offsets, wide) = match find(stbl, b"stco")? {
        Some(stco) => (stco, false),
        None => (require(stbl, b"co64")?, true),
    };
    let offsets = table(offsets)?.0.chunks_exact(if wide { 8 } else { 4 });
    let runs = table(require(stbl, b"stsc")?)?.0;
    let mut runs = runs.as_chunks::<12>().0.iter().map(|r| (be_u32(&r[..4]), be_u32(&r[4..8]))).peekable();

    let mut samples = Vec::with_capacity(frames as usize);
    let mut per_chunk = 0;
    for (chunk, offset) in (1u32..).zip(offsets) {
        while let Some((_, count)) = runs.next_if(|(first, _)| *first <= chunk) {
            per_chunk = count;
        }
        let mut offset =
            if wide { offset.iter().fold(0, |n, b| (n << 8) | u64::from(*b)) } else { be_u32(offset).into() };
        for _ in 0..per_chunk.min(frames - samples.len() as u32) {
            let size = if fixed == 0 { sizes.next().unwrap_or(0) } else { fixed };
            samples.push(Sample { offset, size });
            offset = offset.saturating_add(size.into());
        }
    }
    if samples.len() < frames as usize {
        return invalid("some frames have no position in the file");
    }
    Ok(samples)
}

fn sample_table(mdia: &[u8]) -> Result<&[u8]> {
    require(require(mdia, b"minf")?, b"stbl")
}

fn sample_count(stbl: &[u8]) -> Result<u32> {
    let mut stsz = Bytes(require(stbl, b"stsz")?);
    stsz.take(8)?;
    stsz.u32()
}

/// Skips version, flags and entry count. Callers read what is present.
fn table(content: &[u8]) -> Result<Bytes<'_>> {
    let mut bytes = Bytes(content);
    bytes.take(8)?;
    Ok(bytes)
}

fn find<'a>(parent: &'a [u8], wanted: &[u8; 4]) -> Result<Option<&'a [u8]>> {
    for item in Boxes(parent) {
        let (kind, content) = item?;
        if &kind == wanted {
            return Ok(Some(content));
        }
    }
    Ok(None)
}

fn require<'a>(parent: &'a [u8], wanted: &[u8; 4]) -> Result<&'a [u8]> {
    find(parent, wanted)?.ok_or(ProbeError::Invalid("its index is missing a required table"))
}

fn be_u32(bytes: &[u8]) -> u32 {
    bytes.iter().fold(0, |n, b| (n << 8) | u32::from(*b))
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let Some((head, rest)) = self.0.split_at_checked(n) else {
            return invalid("a table in its index ends early");
        };
        self.0 = rest;
        Ok(head)
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(be_u32(self.take(2)?) as u16)
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(be_u32(self.take(4)?))
    }
}

/// Child boxes of an in-memory box. Stops after the first malformed one.
struct Boxes<'a>(&'a [u8]);

impl<'a> Iterator for Boxes<'a> {
    type Item = Result<([u8; 4], &'a [u8])>;

    fn next(&mut self) -> Option<Self::Item> {
        // Some writers end a container with a 32-bit zero.
        if self.0.len() < 8 {
            return None;
        }
        let size = be_u32(&self.0[..4]) as usize;
        let kind = [self.0[4], self.0[5], self.0[6], self.0[7]];
        if size < 8 || size > self.0.len() {
            self.0 = &[];
            return Some(invalid("a box in its index has an impossible size"));
        }
        let (item, rest) = self.0.split_at(size);
        self.0 = rest;
        Some(Ok((kind, &item[8..])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/testsrc.mp4");

    fn read(bytes: &[u8]) -> Result<Movie> {
        probe(&mut Cursor::new(bytes), bytes.len() as u64)
    }

    fn position(kind: &[u8; 4]) -> usize {
        FIXTURE.windows(4).position(|w| w == kind).unwrap()
    }

    fn reason(bytes: &[u8]) -> &'static str {
        match read(bytes).unwrap_err() {
            ProbeError::Invalid(reason) => reason,
            ProbeError::Io(e) => panic!("{e}"),
        }
    }

    #[test]
    fn reads_the_index() {
        let m = read(FIXTURE).unwrap();
        let v = &m.video;
        assert_eq!((v.codec.as_str(), v.width, v.height, v.samples.len()), ("h264", 128, 96, 10));
        assert_eq!((v.fps(), v.duration_seconds()), (10.0, 1.0));
        assert!(m.audio && !m.truncated);
        assert_eq!((v.keyframe_before(4), v.keyframe_before(9)), (Some(0), Some(5)));
        // The first frame starts right after the `mdat` header.
        assert_eq!(v.samples[0].offset as usize, position(b"mdat") + 4);
    }

    #[test]
    fn every_truncation_is_reported() {
        for len in 0..FIXTURE.len() {
            if let Ok(movie) = read(&FIXTURE[..len]) {
                assert!(movie.truncated, "{len} bytes");
            }
        }
    }

    #[test]
    fn damaged_indexes_never_panic() {
        let end = position(b"mdat") - 4;
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % below as u64) as usize
        };
        for _ in 0..100_000 {
            let mut bytes = FIXTURE.to_vec();
            for _ in 0..=random(4) {
                let value = [0, 1, 0x7f, 0x80, 0xff, random(256) as u8][random(6)];
                bytes[random(end)] = value;
            }
            let _ = read(&bytes);
        }
    }

    #[test]
    fn huge_counts_are_refused_before_allocating() {
        let mut bytes = FIXTURE.to_vec();
        let stsz = position(b"stsz") + 8;
        bytes[stsz..stsz + 8].copy_from_slice(&[0, 0, 0, 1, 0xff, 0xff, 0xff, 0xff]);
        assert_eq!(reason(&bytes), "the video track has too many frames");
    }

    #[test]
    fn other_files_are_refused() {
        assert_eq!(reason(b""), "it has no index");
        assert_eq!(reason(b"this is not a video"), "it does not start with an MP4 header");
        let mut fragmented = FIXTURE.to_vec();
        fragmented.extend(*b"\0\0\0\x08moof");
        assert_eq!(reason(&fragmented), "fragmented MP4 is not supported");
    }
}
