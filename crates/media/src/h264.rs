//! Built-in H.264 decoding with OpenH264, so a worker needs no other tools.

use crate::mp4::{Sample, VideoTrack};
use openh264::{
    OpenH264API,
    decoder::{Decoder, DecoderConfig, Flush},
    formats::YUVSource,
};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

/// Larger than any frame a renderer writes.
const MAX_SAMPLE: u32 = 64 << 20;
const OUT_OF_MEMORY: i64 = 0x4000;
const START_CODE: [u8; 4] = [0, 0, 0, 1];
const NAL_IDR: u8 = 5;

pub enum Fault {
    /// This decoder cannot judge the stream.
    Unsupported(&'static str),
    /// Which frame failed.
    Damaged(&'static str),
    Stopped,
    Io(io::Error),
}

impl From<io::Error> for Fault {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Decodes the first frame, the keyframe closest before the middle, and
/// everything from the last keyframe to the end. Returns the picture size.
pub fn decode(file: &mut File, track: &VideoTrack, stop: &dyn Fn() -> bool) -> Result<(u32, u32), Fault> {
    let config = Config::parse(&track.avc_config)
        .ok_or(Fault::Unsupported("the stream setup is not in the MP4 index"))?;
    let last = track.samples.len() - 1;
    let mut size = (0, 0);
    let mut previous = None;
    for (name, target, end) in [("first", 0, Some(0)), ("middle", last / 2, None), ("last", last, Some(last))]
    {
        let Some(start) = track.keyframe_before(target) else { return Err(Fault::Damaged(name)) };
        let end = end.unwrap_or(start);
        if previous == Some((start, end)) {
            continue;
        }
        previous = Some((start, end));
        size = decode_run(file, &config, &track.samples[start..=end], name, stop)?;
    }
    Ok(size)
}

fn decode_run(
    file: &mut File,
    config: &Config,
    samples: &[Sample],
    name: &'static str,
    stop: &dyn Fn() -> bool,
) -> Result<(u32, u32), Fault> {
    let options = DecoderConfig::new().flush_after_decode(Flush::NoFlush);
    let mut decoder = Decoder::with_api_config(OpenH264API::from_source(), options)
        .map_err(|_| Fault::Unsupported("the built-in decoder did not start"))?;
    // Interlaced, 10-bit and 4:4:4 streams are turned down here.
    decoder
        .decode(&config.parameter_sets)
        .map_err(|_| Fault::Unsupported("the built-in decoder does not support this H.264 profile"))?;

    let failed = |e: openh264::Error| match e.native_code() {
        OUT_OF_MEMORY => Fault::Unsupported("the built-in decoder ran out of memory"),
        _ => Fault::Damaged(name),
    };
    let mut size = None;
    let mut data = Vec::new();
    for (i, sample) in samples.iter().enumerate() {
        if stop() {
            return Err(Fault::Stopped);
        }
        if sample.size > MAX_SAMPLE {
            return Err(Fault::Unsupported("a frame is too large for the built-in decoder"));
        }
        file.seek(SeekFrom::Start(sample.offset))?;
        data.resize(sample.size as usize, 0);
        file.read_exact(&mut data)?;
        let (stream, idr) = annex_b(&data, config.length_size).ok_or(Fault::Damaged(name))?;
        if i == 0 && !idr {
            return Err(Fault::Unsupported("the built-in decoder cannot start at this kind of keyframe"));
        }
        if let Some(picture) = decoder.decode(&stream).map_err(failed)? {
            size = Some(picture.dimensions());
        }
    }
    if let Some(picture) = decoder.flush_remaining().map_err(failed)?.last() {
        size = Some(picture.dimensions());
    }
    let (width, height) = size.ok_or(Fault::Damaged(name))?;
    Ok((width as u32, height as u32))
}

struct Config {
    length_size: usize,
    parameter_sets: Vec<u8>,
}

impl Config {
    /// Reads an `avcC` box. `None` if it holds no complete parameter sets.
    fn parse(avcc: &[u8]) -> Option<Self> {
        let length_size = usize::from(avcc.get(4)? & 3) + 1;
        let mut rest = avcc.get(5..)?;
        let mut parameter_sets = Vec::new();
        for mask in [0x1f, 0xff] {
            let (count, tail) = rest.split_first()?;
            rest = tail;
            if count & mask == 0 {
                return None;
            }
            for _ in 0..count & mask {
                let (len, tail) = rest.split_first_chunk::<2>()?;
                let (set, tail) = tail.split_at_checked(u16::from_be_bytes(*len).into())?;
                parameter_sets.extend(START_CODE);
                parameter_sets.extend(set);
                rest = tail;
            }
        }
        Some(Self { length_size, parameter_sets })
    }
}

/// Replaces length prefixes with start codes and reports whether the frame is
/// a clean entry point. `None` if the lengths do not add up.
fn annex_b(mut sample: &[u8], length_size: usize) -> Option<(Vec<u8>, bool)> {
    let mut stream = Vec::with_capacity(sample.len() + 16);
    let mut idr = false;
    while !sample.is_empty() {
        let (len, tail) = sample.split_at_checked(length_size)?;
        let len = len.iter().fold(0, |n, b| (n << 8) | usize::from(*b));
        let (nal, tail) = tail.split_at_checked(len)?;
        idr |= nal.first()? & 0x1f == NAL_IDR;
        stream.extend(START_CODE);
        stream.extend(nal);
        sample = tail;
    }
    Some((stream, idr))
}
