//! Minimal MP4 muxer for one H.264 track and an optional silent AAC track.

pub const AUDIO_RATE: u32 = 48_000;
/// Samples in one AAC frame.
const AAC_FRAME: u32 = 1024;
/// One silent stereo AAC-LC frame: a channel pair with no spectral bands.
const SILENCE: [u8; 6] = [0x21, 0, 0, 0, 0, 0x1c];
/// AAC-LC, 48 kHz, stereo.
const AUDIO_CONFIG: [u8; 2] = [0x11, 0x90];
const HEADER_BYTES: u64 = 40;

/// Builds the file as it grows: `header`, chunks, then `finish`.
pub struct Muxer {
    width: u32,
    height: u32,
    timescale: u32,
    frame_ticks: u32,
    avc_config: Vec<u8>,
    audio: bool,
    offset: u64,
    video: Track,
    sound: Track,
    key_frames: Vec<u32>,
}

#[derive(Default)]
struct Track {
    sizes: Vec<u32>,
    chunk_offsets: Vec<u64>,
    chunk_samples: Vec<u32>,
}

/// Bytes to append, and the `mdat` header to patch in at `mdat_offset`.
pub struct Trailer {
    pub moov: Vec<u8>,
    pub mdat_offset: u64,
    pub mdat_header: [u8; 16],
}

impl Muxer {
    pub fn new(width: u32, height: u32, fps: f64, avc_config: Vec<u8>, audio: bool) -> Self {
        let (timescale, frame_ticks) = time_base(fps);
        Self {
            width,
            height,
            timescale,
            frame_ticks,
            avc_config,
            audio,
            offset: HEADER_BYTES,
            video: Track::default(),
            sound: Track::default(),
            key_frames: Vec::new(),
        }
    }

    /// `ftyp` plus room for either `mdat` header form.
    pub fn header(&self) -> Vec<u8> {
        let mut out = Vec::new();
        boxed(&mut out, b"ftyp", |b| b.extend(b"isom\0\0\x02\0isomavc1"));
        out.extend([0; 16]);
        debug_assert_eq!(out.len() as u64, HEADER_BYTES);
        out
    }

    /// Appends a chunk of whole frames and the sound that covers it.
    pub fn chunk(&mut self, frames: &[(Vec<u8>, bool)]) -> Vec<u8> {
        let mut out = Vec::new();
        self.video.begin_chunk(self.offset, frames.len());
        for (data, key) in frames {
            self.video.sizes.push(data.len() as u32);
            if *key {
                self.key_frames.push(self.video.sizes.len() as u32);
            }
            out.extend(data);
        }
        if self.audio {
            // Rounded down, so sound never outlasts the picture.
            let end = self.duration(AUDIO_RATE) / u64::from(AAC_FRAME);
            let count = (end.max(1) as usize).saturating_sub(self.sound.sizes.len());
            if count > 0 {
                self.sound.begin_chunk(self.offset + out.len() as u64, count);
                self.sound.sizes.extend(std::iter::repeat_n(SILENCE.len() as u32, count));
                (0..count).for_each(|_| out.extend(SILENCE));
            }
        }
        self.offset += out.len() as u64;
        out
    }

    fn duration(&self, timescale: u32) -> u64 {
        let ticks = self.video.sizes.len() as u64 * u64::from(self.frame_ticks);
        ticks * u64::from(timescale) / u64::from(self.timescale)
    }

    pub fn finish(self) -> Trailer {
        let mdat_offset = HEADER_BYTES - 16;
        let long = self.offset - mdat_offset;
        let mut mdat_header = [0; 16];
        if let Ok(short) = u32::try_from(long - 8) {
            mdat_header[..4].copy_from_slice(&8u32.to_be_bytes());
            mdat_header[4..8].copy_from_slice(b"free");
            mdat_header[8..12].copy_from_slice(&short.to_be_bytes());
            mdat_header[12..].copy_from_slice(b"mdat");
        } else {
            mdat_header[..4].copy_from_slice(&1u32.to_be_bytes());
            mdat_header[4..8].copy_from_slice(b"mdat");
            mdat_header[8..].copy_from_slice(&long.to_be_bytes());
        }
        Trailer { moov: self.moov(), mdat_offset, mdat_header }
    }

    fn moov(&self) -> Vec<u8> {
        const MOVIE_SCALE: u32 = 1000;
        let movie_duration = self.duration(MOVIE_SCALE);
        let mut out = Vec::new();
        boxed(&mut out, b"moov", |moov| {
            full(moov, b"mvhd", 1, 0, |b| {
                b.extend([0; 16]);
                b.extend(MOVIE_SCALE.to_be_bytes());
                b.extend(movie_duration.to_be_bytes());
                b.extend(0x0001_0000u32.to_be_bytes());
                b.extend(0x0100u16.to_be_bytes());
                b.extend([0; 10]);
                matrix(b);
                b.extend([0; 24]);
                b.extend(3u32.to_be_bytes()); // next track ID
            });
            self.track(moov, 1, movie_duration, true);
            if self.audio {
                self.track(moov, 2, movie_duration, false);
            }
        });
        out
    }

    fn track(&self, out: &mut Vec<u8>, id: u32, movie_duration: u64, video: bool) {
        let (track, timescale, delta) = if video {
            (&self.video, self.timescale, self.frame_ticks)
        } else {
            (&self.sound, AUDIO_RATE, AAC_FRAME)
        };
        boxed(out, b"trak", |trak| {
            full(trak, b"tkhd", 1, 3, |b| {
                b.extend([0; 16]);
                b.extend(id.to_be_bytes());
                b.extend([0; 4]);
                b.extend(movie_duration.to_be_bytes());
                b.extend([0; 12]);
                b.extend(if video { [0, 0] } else { [1, 0] }); // volume
                b.extend([0; 2]);
                matrix(b);
                let (w, h) = if video { (self.width, self.height) } else { (0, 0) };
                b.extend((w << 16).to_be_bytes());
                b.extend((h << 16).to_be_bytes());
            });
            boxed(trak, b"mdia", |mdia| {
                full(mdia, b"mdhd", 1, 0, |b| {
                    b.extend([0; 16]);
                    b.extend(timescale.to_be_bytes());
                    b.extend((track.sizes.len() as u64 * u64::from(delta)).to_be_bytes());
                    b.extend([0x55, 0xc4, 0, 0]); // undetermined language
                });
                full(mdia, b"hdlr", 0, 0, |b| {
                    b.extend([0; 4]);
                    b.extend(if video { b"vide" } else { b"soun" });
                    b.extend([0; 12]);
                    b.extend(b"Frameport\0");
                });
                boxed(mdia, b"minf", |minf| {
                    if video {
                        full(minf, b"vmhd", 0, 1, |b| b.extend([0; 8]));
                    } else {
                        full(minf, b"smhd", 0, 0, |b| b.extend([0; 4]));
                    }
                    boxed(minf, b"dinf", |dinf| {
                        full(dinf, b"dref", 0, 0, |b| {
                            b.extend(1u32.to_be_bytes());
                            full(b, b"url ", 0, 1, |_| {});
                        });
                    });
                    boxed(minf, b"stbl", |stbl| {
                        full(stbl, b"stsd", 0, 0, |b| {
                            b.extend(1u32.to_be_bytes());
                            if video { self.video_entry(b) } else { audio_entry(b) }
                        });
                        self.sample_tables(stbl, track, delta, video);
                    });
                });
            });
        });
    }

    fn video_entry(&self, out: &mut Vec<u8>) {
        boxed(out, b"avc1", |b| {
            b.extend([0, 0, 0, 0, 0, 0, 0, 1]);
            b.extend([0; 16]);
            b.extend((self.width as u16).to_be_bytes());
            b.extend((self.height as u16).to_be_bytes());
            b.extend(0x0048_0000u32.to_be_bytes()); // 72 dpi
            b.extend(0x0048_0000u32.to_be_bytes());
            b.extend([0; 4]);
            b.extend(1u16.to_be_bytes()); // frames per sample
            b.extend([0; 32]);
            b.extend(24u16.to_be_bytes());
            b.extend([0xff, 0xff]);
            boxed(b, b"avcC", |b| b.extend(&self.avc_config));
        });
    }

    fn sample_tables(&self, out: &mut Vec<u8>, track: &Track, delta: u32, video: bool) {
        full(out, b"stts", 0, 0, |b| {
            for v in [1, track.sizes.len() as u32, delta] {
                b.extend(v.to_be_bytes());
            }
        });
        if video {
            full(out, b"stss", 0, 0, |b| table(b, self.key_frames.iter().map(|n| n.to_be_bytes())));
        }
        full(out, b"stsc", 0, 0, |b| {
            let mut runs: Vec<[u32; 3]> = Vec::new();
            for (i, samples) in track.chunk_samples.iter().enumerate() {
                if runs.last().is_none_or(|r| r[1] != *samples) {
                    runs.push([i as u32 + 1, *samples, 1]);
                }
            }
            b.extend((runs.len() as u32).to_be_bytes());
            runs.iter().flatten().for_each(|v| b.extend(v.to_be_bytes()));
        });
        full(out, b"stsz", 0, 0, |b| {
            b.extend([0; 4]);
            table(b, track.sizes.iter().map(|n| n.to_be_bytes()));
        });
        if self.offset <= u64::from(u32::MAX) {
            full(out, b"stco", 0, 0, |b| {
                table(b, track.chunk_offsets.iter().map(|n| (*n as u32).to_be_bytes()));
            });
        } else {
            full(out, b"co64", 0, 0, |b| table(b, track.chunk_offsets.iter().map(|n| n.to_be_bytes())));
        }
    }
}

impl Track {
    fn begin_chunk(&mut self, offset: u64, samples: usize) {
        self.chunk_offsets.push(offset);
        self.chunk_samples.push(samples as u32);
    }
}

/// Timescale and ticks per frame. Exact for whole and NTSC rates.
fn time_base(fps: f64) -> (u32, u32) {
    let ntsc = fps * 1.001;
    if (ntsc - ntsc.round()).abs() < 1e-3 && (fps - fps.round()).abs() > 1e-3 {
        return (ntsc.round() as u32 * 1000, 1001);
    }
    ((fps * 1000.0).round() as u32, 1000)
}

fn audio_entry(out: &mut Vec<u8>) {
    boxed(out, b"mp4a", |b| {
        b.extend([0, 0, 0, 0, 0, 0, 0, 1]);
        b.extend([0; 8]);
        b.extend([0, 2, 0, 16, 0, 0, 0, 0]); // stereo, 16 bit
        b.extend((AUDIO_RATE << 16).to_be_bytes());
        full(b, b"esds", 0, 0, |b| {
            // ES descriptor, decoder config (AAC, audio stream), config, SL config.
            b.extend([0x03, 25, 0, 2, 0, 0x04, 17, 0x40, 0x15]);
            b.extend([0; 3]);
            b.extend(2_250u32.to_be_bytes());
            b.extend(2_250u32.to_be_bytes());
            b.extend([0x05, 2]);
            b.extend(AUDIO_CONFIG);
            b.extend([0x06, 1, 2]);
        });
    });
}

fn boxed(out: &mut Vec<u8>, kind: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend([0; 4]);
    out.extend(kind);
    body(out);
    let size = (out.len() - start) as u32;
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

fn full(out: &mut Vec<u8>, kind: &[u8; 4], version: u8, flags: u8, body: impl FnOnce(&mut Vec<u8>)) {
    boxed(out, kind, |b| {
        b.extend([version, 0, 0, flags]);
        body(b);
    });
}

fn table<const N: usize>(out: &mut Vec<u8>, items: impl ExactSizeIterator<Item = [u8; N]>) {
    out.extend((items.len() as u32).to_be_bytes());
    items.for_each(|v| out.extend(v));
}

fn matrix(out: &mut Vec<u8>) {
    for v in [0x0001_0000u32, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000] {
        out.extend(v.to_be_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_bases_are_exact() {
        assert_eq!(time_base(60.0), (60_000, 1000));
        assert_eq!(time_base(59.94), (60_000, 1001));
        assert_eq!(time_base(24000.0 / 1001.0), (24_000, 1001));
        assert_eq!(time_base(12.5), (12_500, 1000));
    }

    #[test]
    fn sound_never_outlasts_picture() {
        let mut m = Muxer::new(16, 16, 60.0, vec![], true);
        for _ in 0..4 {
            m.chunk(&vec![(vec![0; 5], true); 60]);
        }
        let sound = m.sound.sizes.len() as u64 * u64::from(AAC_FRAME);
        assert_eq!(sound / 1024, 187);
        assert!(sound <= m.duration(AUDIO_RATE));
    }
}
