//! Local motion previews. Decode on a bounded worker, outside the recorder.
use crate::source::Frame;
use bytes::Bytes;
use jpeg_encoder::{ColorType, Encoder};
use openh264::formats::YUVSource;

#[cfg(feature = "hevc")]
mod hevc;
#[cfg(feature = "hevc")]
use hevc::Decoder;
#[cfg(not(feature = "hevc"))]
use openh264::decoder::Decoder;

const COLS: usize = 160;
const ROWS: usize = 120;
const HALF_SECOND: i64 = 45_000;
const MAX_EDGE: usize = 640;

// On some cameras an exposure jump adds different offsets to different
// parts of the picture. Only consider that case if at least 90% of the
// entire view changes in the same direction. Never fit a zone in isolation.
fn suppress_local_exposure(before: &mut [u8], after: &[u8]) {
    let mut brighter = 0;
    let mut darker = 0;
    for (&a, &b) in before.iter().zip(after) {
        let delta = i16::from(b) - i16::from(a);
        brighter += usize::from(delta >= 8);
        darker += usize::from(delta <= -8);
    }
    if brighter.max(darker) * 10 < before.len() * 9 {
        return;
    }
    let direction = if brighter > darker { 1 } else { -1 };
    const SIDE: usize = 20;
    let mut patch = [0i16; SIDE * SIDE];
    for y in (0..ROWS).step_by(SIDE) {
        for x in (0..COLS).step_by(SIDE) {
            let index = |k: usize| (y + k / SIDE) * COLS + x + k % SIDE;
            for (k, value) in patch.iter_mut().enumerate() {
                let i = index(k);
                *value = i16::from(after[i]) - i16::from(before[i]);
            }
            let half = patch.len() / 2;
            let delta = *patch.select_nth_unstable(half).1;
            if delta * direction < 8
                || patch.iter().filter(|v| v.abs_diff(delta) <= 14).count() <= half
            {
                continue;
            }
            // Only mask differences consistent with the local light shift.
            // The unmodified new picture becomes the next baseline.
            for k in 0..patch.len() {
                let i = index(k);
                if (i16::from(after[i]) - i16::from(before[i])).abs_diff(delta) <= 24 {
                    before[i] = after[i];
                }
            }
        }
    }
}

// Estimate the exposure change over the whole view, never just inside
// a small zone that a single moving object could completely cover.
fn exposure_shift(before: &[u8], after: &[u8]) -> i16 {
    let mut histogram = [0usize; 511];
    let (mut brighter, mut darker) = (0, 0);
    for (&a, &b) in before.iter().zip(after) {
        let delta = i16::from(b) - i16::from(a);
        histogram[(delta + 255) as usize] += 1;
        brighter += usize::from(delta >= 8);
        darker += usize::from(delta <= -8);
    }
    if brighter.max(darker) * 10 < before.len() * 7 {
        return 0;
    }
    let mut cumulative = 0;
    for (i, &count) in histogram.iter().enumerate() {
        cumulative += count;
        if cumulative > before.len() / 2 {
            // A broad distribution is a change of scene, not a uniform flash.
            let support: usize = histogram[i.saturating_sub(14)..=(i + 14).min(510)]
                .iter()
                .sum();
            return if support * 2 > before.len() {
                i as i16 - 255
            } else {
                0
            };
        }
    }
    0
}

struct Zone {
    indices: Box<[u16]>,
    required: usize,
}

impl Zone {
    fn new(vertices: &[[f64; 2]], sensitivity: u8) -> Option<Self> {
        if vertices.len() < 3 || !vertices.iter().flatten().all(|v| (0.0..=1.0).contains(v)) {
            return None;
        }
        let indices: Box<[u16]> = (0..COLS * ROWS)
            .filter(|&i| {
                let x = ((i % COLS) as f64 + 0.5) / COLS as f64;
                let y = ((i / COLS) as f64 + 0.5) / ROWS as f64;
                contains(vertices, x, y)
            })
            .map(|i| i as u16)
            .collect();
        if indices.is_empty() {
            return None;
        }
        let required = (indices.len() * usize::from(101 - sensitivity.min(100))).div_ceil(1000);
        Some(Self { indices, required })
    }

    fn changed(&self, before: &[u8], after: &[u8], shift: i16, glare: bool) -> bool {
        let (mut brighter, mut darker) = (0, 0);
        for &index in &self.indices {
            let i = usize::from(index);
            // Compensation may remove a false change but must never add
            // one in an unchanged or saturated part of the image.
            let expected = (i16::from(before[i]) + shift).clamp(0, 255) as u8;
            if before[i].abs_diff(after[i]) <= 24 || expected.abs_diff(after[i]) <= 24 {
                continue;
            }
            if after[i] > before[i] {
                brighter += 1;
            } else {
                darker += 1;
            }
            if !glare && brighter + darker >= self.required {
                return true;
            }
        }
        let changes = brighter + darker;
        // A passing beam often changes most affected pixels in one direction.
        // Keep mixed changes, including a moving silhouette that uncovers
        // background even when a much larger flash dominates the zone.
        let minority = brighter.min(darker);
        changes >= self.required && (minority * 5 > changes || minority * 3 >= self.required)
    }
}

// Evidence outside the union of the polygons can only suppress a trigger.
// Require a change across at least 6% of the entire view, spread across
// three or more tiles. A small crossing at the edge should not suffice.
fn widespread_light(outside: &[u16], before: &[u8], after: &[u8]) -> bool {
    const TILE: usize = 40;
    let mut tiles = [0usize; (COLS / TILE) * (ROWS / TILE)];
    let mut count = 0;
    for &index in outside {
        let i = usize::from(index);
        if before[i].abs_diff(after[i]) > 16 {
            tiles[(i / COLS / TILE) * (COLS / TILE) + i % COLS / TILE] += 1;
            count += 1;
        }
    }
    count * 100 >= 6 * ROWS * COLS && tiles.iter().filter(|&&n| n >= TILE * TILE / 20).count() >= 3
}

// Odd-even rule, including concave zones. A horizontal edge never crosses
// the horizontal ray, so the division below always has a nonzero denominator.
fn contains(vertices: &[[f64; 2]], x: f64, y: f64) -> bool {
    let mut inside = false;
    let [mut x0, mut y0] = vertices[vertices.len() - 1];
    for &[x1, y1] in vertices {
        if (y1 > y) != (y0 > y) && x < (x0 - x1) * (y - y1) / (y0 - y1) + x1 {
            inside = !inside;
        }
        (x0, y0) = (x1, y1);
    }
    inside
}

pub struct Detector {
    decoder: Option<Decoder>,
    avcc: Bytes,
    #[cfg(not(feature = "hevc"))]
    packet: Vec<u8>,
    last_frame: Option<i64>,
    last_sample: Option<i64>,
    local_exposure: bool,
    outside: Box<[u16]>,
    zones: Vec<Zone>,
    previous: Vec<u8>,
    current: Vec<u8>,
    pixels: Vec<u8>,
}

impl Detector {
    /// Coordinates are fractions of image width and height. An empty zone
    /// list covers the whole frame. Invalid polygons never expand coverage.
    pub fn new(zones: &[Vec<[f64; 2]>], sensitivity: u8) -> Option<Self> {
        let zones = if zones.is_empty() {
            let full = [[0., 0.], [1., 0.], [1., 1.], [0., 1.]];
            vec![Zone::new(&full, sensitivity)?]
        } else {
            zones
                .iter()
                .map(|z| Zone::new(z, sensitivity))
                .collect::<Option<_>>()?
        };
        Some(Self {
            decoder: None,
            avcc: Bytes::new(),
            #[cfg(not(feature = "hevc"))]
            packet: Vec::new(),
            last_frame: None,
            last_sample: None,
            local_exposure: false,
            outside: Box::default(),
            zones,
            previous: vec![0; COLS * ROWS],
            current: vec![0; COLS * ROWS],
            pixels: Vec::new(),
        })
    }

    pub(crate) fn set_local_exposure(&mut self, enabled: bool) {
        self.local_exposure = enabled;
    }

    pub(crate) fn set_headlight_filter(&mut self, enabled: bool) {
        if !enabled {
            self.outside = Box::default();
            return;
        }
        let mut covered = vec![false; COLS * ROWS];
        for zone in &self.zones {
            for &i in &zone.indices {
                covered[usize::from(i)] = true;
            }
        }
        self.outside = (0..covered.len())
            .filter(|&i| !covered[i])
            .map(|i| i as u16)
            .collect();
    }

    /// Discard reference pictures after a transport or queue gap. The next
    /// keyframe sets a fresh baseline without generating a motion event.
    pub fn reset(&mut self) {
        self.decoder = None;
        self.avcc = Bytes::new();
        self.last_frame = None;
        self.last_sample = None;
    }

    /// Feed every frame in decoding order. Keep the decoder's references even
    /// when skipping JPEG encoding and motion analysis between sample times.
    pub fn sample(&mut self, f: &Frame) -> Option<(Bytes, bool)> {
        if let Some(last) = self.last_frame
            && (self.avcc != f.avcc || last.abs_diff(f.pts) > 180_000 || (f.key && f.pts <= last))
        {
            self.reset();
        }
        if self.last_frame.is_none() {
            if !f.key {
                return None;
            }
            self.last_sample = None;
        }
        if f.data.is_empty() {
            self.reset();
            return None;
        }
        #[cfg(not(feature = "hevc"))]
        if annex_b(f, &mut self.packet).is_none() {
            self.reset();
            return None;
        }
        if self.decoder.is_none() {
            #[cfg(feature = "hevc")]
            let decoder = Decoder::new(&f.avcc)?;
            #[cfg(not(feature = "hevc"))]
            let decoder = Decoder::new().ok()?;
            self.decoder = Some(decoder);
        }
        self.last_frame = Some(f.pts);
        self.avcc = f.avcc.clone();

        #[cfg(feature = "hevc")]
        {
            self.sample_video(&f.data, f.pts)
        }
        #[cfg(not(feature = "hevc"))]
        self.sample_openh264(f.pts)
    }

    #[cfg(not(feature = "hevc"))]
    fn sample_openh264(&mut self, pts: i64) -> Option<(Bytes, bool)> {
        let image = match self.decoder.as_mut()?.decode(&self.packet) {
            Ok(image) => image?,
            Err(_) => {
                self.reset();
                return None;
            }
        };
        if self
            .last_sample
            .is_some_and(|last| pts.saturating_sub(last) < HALF_SECOND)
        {
            return None;
        }
        let jpeg = preview(&image, &mut self.pixels)?;
        luma_grid(&image, &mut self.current);
        Some(self.compare(jpeg, pts))
    }

    /// Display timestamp of the most recently returned preview in 90 kHz ticks.
    pub fn sample_pts(&self) -> Option<i64> {
        self.last_sample
    }

    /// Drain the first delayed picture at the end of a short scrub
    /// request. Only call this after the final packet if sample yielded none.
    pub fn finish_sample(&mut self) -> Option<(Bytes, bool)> {
        #[cfg(feature = "hevc")]
        if self.decoder.is_some() {
            let picture = self.sample_video(&[], 0);
            let pts = self.last_sample;
            self.reset();
            self.last_sample = pts;
            return picture;
        }
        None
    }

    #[cfg(feature = "hevc")]
    fn sample_video(&mut self, data: &[u8], pts: i64) -> Option<(Bytes, bool)> {
        let decoder = self.decoder.as_mut()?;
        let shown = match decoder.push(data, pts) {
            Ok(pts) => pts?,
            Err(()) => {
                self.reset();
                return None;
            }
        };
        if self
            .last_sample
            .is_some_and(|last| shown.saturating_sub(last) < HALF_SECOND)
        {
            return None;
        }
        let image = decoder.picture()?;
        let jpeg = preview(&image, &mut self.pixels)?;
        luma_grid(&image, &mut self.current);
        Some(self.compare(jpeg, shown))
    }

    fn compare(&mut self, jpeg: Bytes, pts: i64) -> (Bytes, bool) {
        let motion = self.last_sample.is_some_and(|_| {
            let shift = exposure_shift(&self.previous, &self.current);
            if self.local_exposure {
                suppress_local_exposure(&mut self.previous, &self.current);
            }
            let glare = widespread_light(&self.outside, &self.previous, &self.current);
            self.zones
                .iter()
                .any(|zone| zone.changed(&self.previous, &self.current, shift, glare))
        });
        std::mem::swap(&mut self.previous, &mut self.current);
        self.last_sample = Some(pts);
        (jpeg, motion)
    }
}

fn position(i: usize, target: usize, source: usize) -> usize {
    ((2 * i + 1) * source) / (2 * target)
}

fn luma_grid(image: &impl YUVSource, out: &mut [u8]) {
    let (width, height) = image.dimensions();
    let stride = image.strides().0;
    for (row, line) in out.as_chunks_mut::<COLS>().0.iter_mut().enumerate() {
        let start = position(row, ROWS, height) * stride;
        for (col, value) in line.iter_mut().enumerate() {
            *value = image.y()[start + position(col, COLS, width)];
        }
    }
}

fn preview(image: &impl YUVSource, pixels: &mut Vec<u8>) -> Option<Bytes> {
    let (width, height) = image.dimensions();
    if width < 2 || height < 2 || width % 2 != 0 || height % 2 != 0 {
        return None;
    }
    let scale = width.max(height).max(MAX_EDGE);
    let w = (width * MAX_EDGE / scale).max(1);
    let h = (height * MAX_EDGE / scale).max(1);
    let (ys, us, vs) = image.strides();
    pixels.clear();
    pixels.reserve(w * h * 3);
    for row in 0..h {
        let y = position(row, h, height);
        for col in 0..w {
            let x = position(col, w, width);
            let luma = image.y()[y * ys + x];
            let u = image.u()[y / 2 * us + x / 2];
            let v = image.v()[y / 2 * vs + x / 2];
            pixels.extend_from_slice(&[luma, u, v]);
        }
    }
    let mut data = Vec::new();
    Encoder::new(&mut data, 78)
        .encode(pixels, w as u16, h as u16, ColorType::Ycbcr)
        .ok()?;
    Some(data.into())
}

// Retina supplies MP4 length prefixes. OpenH264 expects Annex B start codes,
// plus parameter sets on random access pictures.
#[cfg(any(test, not(feature = "hevc")))]
fn annex_b(f: &Frame, out: &mut Vec<u8>) -> Option<()> {
    out.clear();
    if f.key {
        let config = &f.avcc;
        if *config.first()? != 1 || config.get(4)? & 3 != 3 {
            return None;
        }
        let mut sets = config.get(5..)?;
        for mask in [31, 255] {
            let (&count, rest) = sets.split_first()?;
            sets = rest;
            if count & mask == 0 {
                return None;
            }
            for _ in 0..count & mask {
                let (length, rest) = sets.split_at_checked(2)?;
                let len = usize::from(u16::from_be_bytes(length.try_into().ok()?));
                sets = append_nal(out, rest, len)?;
            }
        }
    }
    let mut data = f.data.as_ref();
    if data.is_empty() {
        return None;
    }
    while !data.is_empty() {
        let (length, rest) = data.split_at_checked(4)?;
        let len = u32::from_be_bytes(length.try_into().ok()?) as usize;
        data = append_nal(out, rest, len)?;
    }
    Some(())
}

#[cfg(any(test, not(feature = "hevc")))]
fn append_nal<'a>(out: &mut Vec<u8>, data: &'a [u8], len: usize) -> Option<&'a [u8]> {
    if len == 0 {
        return None;
    }
    let (nal, remaining) = data.split_at_checked(len)?;
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
    Some(remaining)
}

#[cfg(all(test, feature = "hevc"))]
mod hevc_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::formats::YUVBuffer;

    #[test]
    fn threshold_is_relative_to_each_zone_and_excludes_noise() {
        let half = [[0., 0.], [0.5, 0.], [0.5, 1.], [0., 1.]];
        let zone = Zone::new(&half, 100).unwrap();
        assert_eq!(zone.indices.len(), 9600);
        let before = vec![40; COLS * ROWS];
        let mut after = before.clone();
        after[80..160].fill(200);
        assert!(!zone.changed(&before, &after, 0, false));
        after[..80].fill(64);
        assert!(!zone.changed(&before, &after, 0, false));
        after[..9].fill(65);
        assert!(!zone.changed(&before, &after, 0, false));
        after[9] = 15;
        assert!(zone.changed(&before, &after, 0, false));
        assert!(
            !Zone::new(&half, 50)
                .unwrap()
                .changed(&before, &after, 0, false)
        );
    }

    #[test]
    fn exposure_changes_preserve_local_motion_and_ignore_static_regions() {
        let zone = Zone::new(&[[0., 0.], [0.2, 0.], [0.2, 1.], [0., 1.]], 1).unwrap();
        let before = vec![108; ROWS * COLS];
        for (next, offset) in [(61, -47), (146, 38)] {
            let mut after = vec![next; ROWS * COLS];
            let shifted = exposure_shift(&before, &after);
            assert_eq!(shifted, offset);
            assert!(!zone.changed(&before, &after, shifted, false));
            for &i in &zone.indices {
                after[i as usize] = 108;
            }
            assert!(!zone.changed(&before, &after, exposure_shift(&before, &after), false));
            for &i in &zone.indices[..400] {
                after[i as usize] = 220;
            }
            assert!(zone.changed(&before, &after, exposure_shift(&before, &after), false));
        }
        let mut local = before.clone();
        for &i in &zone.indices {
            local[i as usize] = 40;
        }
        assert_eq!(exposure_shift(&before, &local), 0);
        assert!(zone.changed(&before, &local, 0, false));
        let scene: Vec<u8> = (0..ROWS * COLS).map(|i| (119 + i % 100) as u8).collect();
        assert_eq!(exposure_shift(&before, &scene), 0);
        assert_eq!(exposure_shift(&[0; 10], &[255; 10]), 255);
        assert_eq!(exposure_shift(&[255; 10], &[0; 10]), -255);
    }

    #[test]
    fn optional_flash_filter_keeps_local_motion_and_clean_reference_frames() {
        let zone = vec![[0., 0.], [0.125, 0.], [0.125, 0.166], [0., 0.166]];
        let mut detector = Detector::new(&[zone], 1).unwrap();
        let dim = vec![40; COLS * ROWS];
        let mut lit = vec![90; COLS * ROWS];
        for row in lit.chunks_mut(COLS).take(20) {
            row[..20].fill(152);
        }
        let compare = |d: &mut Detector, frame: &[u8]| {
            d.current.copy_from_slice(frame);
            let pts = d.last_sample.unwrap_or(0) + HALF_SECOND;
            let result = d.compare(Bytes::new(), pts).1;
            assert_eq!(d.previous, frame);
            result
        };
        assert!(!compare(&mut detector, &dim));
        assert!(compare(&mut detector, &lit));
        detector.set_local_exposure(true);
        assert!(!compare(&mut detector, &dim));
        assert!(!compare(&mut detector, &lit));
        let mut moving = dim.clone();
        for row in moving.chunks_mut(COLS).take(8) {
            row[..8].fill(230);
        }
        assert!(compare(&mut detector, &moving));
        assert!(compare(&mut detector, &dim));
        let mut local = dim.clone();
        for row in local.chunks_mut(COLS).take(20) {
            row[..20].fill(152);
        }
        assert!(compare(&mut detector, &local));
    }

    #[test]
    fn headlights_require_widespread_changes_outside_all_zones() {
        let zone = vec![[0., 0.], [0.25, 0.], [0.25, 1.], [0., 1.]];
        let mut detector = Detector::new(std::slice::from_ref(&zone), 50).unwrap();
        let dim = vec![80; COLS * ROWS];
        let mut beam = dim.clone();
        let mut local = dim.clone();
        let mut outside = dim.clone();
        for row in 0..ROWS {
            let start = row * COLS;
            beam[start + 40..start + 56].fill(122);
            outside[start + 40..start + 56].fill(122);
            if row < 20 {
                beam[start..start + 20].fill(135);
                local[start..start + 20].fill(135);
            }
        }
        let compare = |d: &mut Detector, a: &[u8], b: &[u8]| {
            d.reset();
            d.current.copy_from_slice(a);
            assert!(!d.compare(Bytes::new(), 0).1);
            d.current.copy_from_slice(b);
            let result = d.compare(Bytes::new(), HALF_SECOND).1;
            assert_eq!(d.previous, b);
            result
        };
        assert!(compare(&mut detector, &dim, &beam));
        detector.set_headlight_filter(true);
        assert!(!compare(&mut detector, &dim, &beam));
        assert!(!compare(&mut detector, &beam, &dim));
        assert!(!compare(&mut detector, &dim, &outside));
        assert!(compare(&mut detector, &dim, &local));
        let mut mixed = beam.clone();
        // A dark silhouette crosses a much wider patch of light.
        for row in mixed.chunks_mut(COLS).take(30) {
            row[..30].fill(135);
            row[..4].fill(30);
        }
        assert!(compare(&mut detector, &dim, &mixed));
        // A localized change extending past the polygon boundary is not
        // sufficient to establish glare, even with many changed pixels.
        for row in local.chunks_mut(COLS).take(40) {
            row[40..80].fill(122);
        }
        assert!(compare(&mut detector, &dim, &local));
        detector.set_headlight_filter(false);
        assert!(compare(&mut detector, &dim, &beam));

        let other = vec![[0.25, 0.], [0.5, 0.], [0.5, 1.], [0.25, 1.]];
        let mut adjacent = Detector::new(&[zone, other], 50).unwrap();
        adjacent.set_headlight_filter(true);
        assert!(
            adjacent
                .outside
                .iter()
                .all(|i| usize::from(*i) % COLS >= 80)
        );
        assert!(compare(&mut adjacent, &dim, &beam));
        let mut full = Detector::new(&[], 50).unwrap();
        full.set_headlight_filter(true);
        assert!(full.outside.is_empty());
        assert!(compare(&mut full, &dim, &beam));
    }

    #[test]
    fn concave_polygons_exclude_the_notch() {
        let vertices = [
            [0., 0.],
            [1., 0.],
            [1., 0.4],
            [0.4, 0.4],
            [0.4, 1.],
            [0., 1.],
        ];
        assert!(!contains(&vertices, 0.8, 0.8));
        assert!(contains(&vertices, 0.2, 0.8));
        assert!(contains(&vertices, 0.8, 0.2));
        assert!(Zone::new(&[[0.; 2]; 3], 90).is_none());
        assert!(Zone::new(&[[f64::NAN; 2]; 3], 90).is_none());
        assert!(Zone::new(&[], 90).is_none());
    }

    #[test]
    fn preview_preserves_aspect_ratio_and_caps_the_long_edge() {
        let mut pixels = Vec::new();
        for (width, height, expected) in [
            (1280, 720, (640, 360)),
            (400, 800, (320, 640)),
            (320, 240, (320, 240)),
        ] {
            let frame = YUVBuffer::new(width, height);
            let jpeg = preview(&frame, &mut pixels).unwrap();
            assert!(jpeg.starts_with(&[0xff, 0xd8]));
            assert!(jpeg.ends_with(&[0xff, 0xd9]));
            let sof = jpeg.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
            let h = u16::from_be_bytes(jpeg[sof + 5..sof + 7].try_into().unwrap());
            let w = u16::from_be_bytes(jpeg[sof + 7..sof + 9].try_into().unwrap());
            assert_eq!((w, h), expected);
        }
    }

    #[test]
    fn annex_b_prepends_headers_and_rejects_truncation() {
        let mut frame = Frame {
            data: Bytes::from_static(&[0, 0, 0, 2, 0x65, 1]),
            avcc: Bytes::from_static(&[1, 66, 0, 13, 255, 225, 0, 1, 0x67, 1, 0, 1, 0x68]),
            width: 320,
            height: 240,
            pts: 0,
            key: true,
        };
        let mut out = Vec::new();
        annex_b(&frame, &mut out).unwrap();
        assert_eq!(
            out,
            [0, 0, 0, 1, 0x67, 0, 0, 0, 1, 0x68, 0, 0, 0, 1, 0x65, 1]
        );
        frame.avcc.truncate(12);
        assert!(annex_b(&frame, &mut out).is_none());
        frame.key = false;
        annex_b(&frame, &mut out).unwrap();
        assert_eq!(out, [0, 0, 0, 1, 0x65, 1]);
        frame.data.truncate(5);
        assert!(annex_b(&frame, &mut out).is_none());
    }

    // Exercise the real decoder without files or a camera. Each half can
    // change independently and every synthetic picture starts a new GOP.
    fn synthetic_key(left: u8, right: u8, pts: i64) -> Frame {
        let mut yuv = vec![128; COLS * ROWS * 3 / 2];
        for line in yuv[..COLS * ROWS].as_chunks_mut::<COLS>().0 {
            line[..COLS / 2].fill(left);
            line[COLS / 2..].fill(right);
        }
        let image = YUVBuffer::from_vec(yuv, COLS, ROWS);
        let mut encoder = openh264::encoder::Encoder::new().unwrap();
        let encoded = encoder.encode(&image).unwrap().to_vec();
        let units: Vec<_> = openh264::nal_units(&encoded).map(|nal| &nal[3..]).collect();
        let sps = units.iter().find(|nal| nal[0] & 31 == 7).unwrap();
        let pps = units.iter().find(|nal| nal[0] & 31 == 8).unwrap();
        let mut avcc = vec![1, sps[1], sps[2], sps[3], 255, 225];
        avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(sps);
        avcc.push(1);
        avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
        avcc.extend_from_slice(pps);
        let mut data = Vec::new();
        for nal in units.iter().filter(|nal| nal[0] & 31 == 5) {
            data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            data.extend_from_slice(nal);
        }
        Frame {
            data: data.into(),
            avcc: avcc.into(),
            width: COLS as u16,
            height: ROWS as u16,
            pts,
            key: true,
        }
    }

    #[test]
    fn decoder_samples_twice_a_second_and_resets_after_reconnect() {
        let left = vec![[0., 0.], [0.5, 0.], [0.5, 1.], [0., 1.]];
        let mut detector = Detector::new(&[left], 50).unwrap();
        let first = synthetic_key(30, 30, 0);
        let mut outside = synthetic_key(30, 200, 9000);
        let inside = synthetic_key(200, 200, 90000);
        assert!(!detector.sample(&first).unwrap().1);
        assert!(detector.sample(&outside).is_none());
        outside.pts = 45000;
        assert!(!detector.sample(&outside).unwrap().1);
        assert!(detector.sample(&inside).unwrap().1);
        assert!(!detector.sample(&first).unwrap().1);
    }
}
