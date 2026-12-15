//! Single-track fragmented MP4, 90 kHz timescale, AVC or HEVC in decode order.
//! Both the initialization segment and media segments can go directly to MSE.
//! A trailing `free` box inside moov/moof holds integrity checks ignored by players.

use bytes::{BufMut, Bytes};

pub(super) const TIMESCALE: u32 = 90_000;
pub(super) const MAX_SAMPLES: usize = 4096;
pub(super) const MAX_INIT: usize = 1024 * 1024;
pub(super) const TABLE: usize = 88; // offset in moof to the first trun entry
pub(super) const STRIDE: usize = 16;
pub(super) const SYNC: u32 = 0x0200_0000;
const DEPENDENT: u32 = 0x0101_0000;
const MATRIX: [u32; 9] = [65536, 0, 0, 0, 65536, 0, 0, 0, 1 << 30];

#[derive(Clone, Debug)]
pub struct Sample {
    /// An H.264 or H.265 access unit with a four-byte length before each NAL.
    pub data: Bytes,
    /// Presentation timestamp relative to the file, in 90 kHz ticks.
    pub pts: i64,
    pub duration: u32,
    pub key: bool,
}

fn atom(out: &mut Vec<u8>, name: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.put_u32(0);
    out.put_slice(name);
    body(out);
    let len = out.len() - start;
    patch(out, start, len as u32);
}

pub(super) fn patch(out: &mut [u8], at: usize, n: u32) {
    out[at..at + 4].copy_from_slice(&n.to_be_bytes());
}

fn words(out: &mut Vec<u8>, values: &[u32]) {
    for &n in values {
        out.put_u32(n);
    }
}

pub(super) fn seal(out: &mut [u8]) {
    let end = out.len() - 4;
    patch(out, end, crc32fast::hash(&out[..end]));
}

fn integrity(out: &mut Vec<u8>, samples: &[Sample]) {
    atom(out, b"free", |o| {
        o.put_slice(b"ONV1");
        for s in samples {
            o.put_u32(crc32fast::hash(&s.data));
        }
        o.put_u32(0); // CRC over all preceding bytes, filled once sizes are known
    });
}

/// Build a video initialization segment. Returns an empty buffer on invalid input.
pub fn init(avcc: &[u8], width: u16, height: u16) -> Vec<u8> {
    let hevc = crate::source::is_hevc(avcc);
    if avcc.len() < 7
        || avcc.len() > MAX_INIT - 1024
        || avcc[0] != 1
        || (!hevc && avcc[4] & 3 != 3)
        || width == 0
        || height == 0
    {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(640 + avcc.len());
    atom(&mut out, b"ftyp", |o| {
        o.put_slice(b"iso6\0\0\0\x01iso6isom");
        o.put_slice(if hevc { b"hvc1" } else { b"avc1" });
        o.put_slice(b"mp41");
    });
    atom(&mut out, b"moov", |o| {
        atom(o, b"mvhd", |o| {
            words(o, &[0, 0, 0, TIMESCALE, 0, 65536, 0x0100_0000, 0, 0]);
            words(o, &MATRIX);
            words(o, &[0, 0, 0, 0, 0, 0, 2]);
        });
        atom(o, b"trak", |o| {
            atom(o, b"tkhd", |o| {
                words(o, &[7, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
                words(o, &MATRIX);
                words(o, &[(width as u32) << 16, (height as u32) << 16]);
            });
            atom(o, b"mdia", |o| {
                atom(o, b"mdhd", |o| {
                    words(o, &[0, 0, 0, TIMESCALE, 0, 0x55c4_0000])
                });
                atom(o, b"hdlr", |o| {
                    words(o, &[0, 0]);
                    o.put_slice(b"vide");
                    words(o, &[0; 3]);
                    o.put_slice(b"Video\0");
                });
                atom(o, b"minf", |o| {
                    atom(o, b"vmhd", |o| words(o, &[1, 0, 0]));
                    atom(o, b"dinf", |o| {
                        atom(o, b"dref", |o| {
                            words(o, &[0, 1]);
                            atom(o, b"url ", |o| o.put_u32(1));
                        })
                    });
                    atom(o, b"stbl", |o| sample_table(o, avcc, width, height));
                });
            });
        });
        atom(o, b"mvex", |o| {
            atom(o, b"trex", |o| words(o, &[0, 1, 1, 0, 0, 0]))
        });
        integrity(o, &[]);
    });
    seal(&mut out);
    out
}

fn sample_table(out: &mut Vec<u8>, avcc: &[u8], width: u16, height: u16) {
    let hevc = crate::source::is_hevc(avcc);
    atom(out, b"stsd", |o| {
        words(o, &[0, 1]);
        atom(o, if hevc { b"hvc1" } else { b"avc1" }, |o| {
            words(o, &[0, 1, 0, 0, 0, 0]);
            o.put_u16(width);
            o.put_u16(height);
            words(o, &[72 << 16, 72 << 16, 0]);
            o.put_u16(1);
            o.put_bytes(0, 32);
            o.put_u16(24);
            o.put_u16(0xffff);
            atom(o, if hevc { b"hvcC" } else { b"avcC" }, |o| {
                o.put_slice(avcc)
            });
        });
    });
    for name in [b"stts", b"stsc", b"stco"] {
        atom(out, name, |o| words(o, &[0, 0]));
    }
    atom(out, b"stsz", |o| words(o, &[0, 0, 0]));
}

/// Mux one batch. `base` is decode time in 90 kHz ticks. A recording starts
/// at zero with a random access frame. An empty result means invalid input.
pub fn fragment(seq: u32, base: u64, samples: &[Sample]) -> Vec<u8> {
    if samples.is_empty() || samples.len() > MAX_SAMPLES {
        return Vec::new();
    }
    let mut bytes = 0usize;
    let mut dts = i128::from(base);
    let mut entries = Vec::with_capacity(STRIDE * samples.len());
    for s in samples {
        let Ok(offset) = i32::try_from(i128::from(s.pts) - dts) else {
            return Vec::new();
        };
        if s.duration == 0 || s.data.is_empty() || s.data.len() > (u32::MAX as usize - 8 - bytes) {
            return Vec::new();
        }
        bytes += s.data.len();
        words(
            &mut entries,
            &[
                s.duration,
                s.data.len() as u32,
                if s.key { SYNC } else { DEPENDENT },
                offset as u32,
            ],
        );
        dts += i128::from(s.duration);
    }
    let mut out = Vec::with_capacity(TABLE + 24 + 20 * samples.len() + bytes);
    atom(&mut out, b"moof", |o| {
        atom(o, b"mfhd", |o| words(o, &[0, seq]));
        atom(o, b"traf", |o| {
            atom(o, b"tfhd", |o| words(o, &[0x0002_0000, 1]));
            atom(o, b"tfdt", |o| {
                o.put_u32(1 << 24);
                o.put_u64(base);
            });
            atom(o, b"trun", |o| {
                // Version 1 allows signed composition offsets for B frames.
                words(o, &[0x0100_0f01, samples.len() as u32, 0]);
                o.put_slice(&entries);
            });
        });
        integrity(o, samples);
    });
    let data_offset = out.len() + 8;
    patch(&mut out, TABLE - 4, data_offset as u32);
    seal(&mut out);
    atom(&mut out, b"mdat", |o| {
        for s in samples {
            o.put_slice(&s.data);
        }
    });
    out
}
