use super::*;
use std::io::Write;
use std::process::{Command, Stdio};

/// Generate MP4 access units in decode order, including their avcC/hvcC
/// configuration and the encoder's optional prefix SEI.
fn generate(hevc: bool, pixel_format: &str, bframes: u8) -> Vec<Frame> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.mp4");
    let (encoder, options, threads, tag, config) = if hevc {
        (
            "libx265",
            "-x265-params",
            "pools=none:frame-threads=1:log-level=error",
            "hvc1",
            b"hvcC",
        )
    } else {
        ("libx264", "-x264-params", "threads=1", "avc1", b"avcC")
    };
    // Include a five-megapixel AVC stream with a long GOP. The detector
    // must keep producing previews between the two random access points.
    let (width, height) = if !hevc && bframes == 0 {
        (2592, 1944)
    } else {
        (320, 240)
    };
    let scale = format!("scale={width}:{height}:flags=neighbor");
    let params = format!("{threads}:keyint=30:open-gop=0:scenecut=0:b-adapt=0:bframes={bframes}");
    let mut ffmpeg = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "rawvideo",
            "-s",
            "320x240",
            "-pix_fmt",
            "yuv420p",
            "-framerate",
            "10",
            "-i",
            "pipe:0",
            "-filter_threads",
            "1",
            "-vf",
            &scale,
            "-c:v",
            encoder,
            "-preset",
            "ultrafast",
            "-pix_fmt",
            pixel_format,
            options,
            &params,
            "-tag:v",
            tag,
            "-video_track_timescale",
            "90000",
        ])
        .arg(&path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stream = ffmpeg.stdin.take().unwrap();
    for index in 0..24 {
        let mut frame = vec![128; 320 * 240 * 3 / 2];
        for line in frame[..320 * 240].as_chunks_mut::<320>().0 {
            line[..160].fill(if index >= 10 { 200 } else { 35 });
            line[160..].fill(if index >= 5 { 200 } else { 35 });
        }
        stream.write_all(&frame).unwrap();
    }
    drop(stream);
    assert!(ffmpeg.wait().unwrap().success());
    let bytes = Bytes::from(std::fs::read(&path).unwrap());
    let pos = bytes.windows(4).position(|s| s == config).unwrap();
    let len = u32::from_be_bytes(bytes[pos - 4..pos].try_into().unwrap()) as usize;
    let avcc = bytes.slice(pos + 4..pos + len - 4);
    assert_eq!(crate::source::is_hevc(&avcc), hevc);
    let packets = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-of",
            "csv=p=0",
            "-show_entries",
            "packet=pts,size,pos,flags",
        ])
        .arg(&path)
        .output()
        .unwrap();
    assert!(packets.status.success());
    String::from_utf8(packets.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let fields: Vec<_> = line.split(',').collect();
            let size: usize = fields[1].parse().unwrap();
            let start: usize = fields[2].parse().unwrap();
            Frame {
                data: bytes.slice(start..start + size),
                avcc: avcc.clone(),
                pts: fields[0].parse().unwrap(),
                width,
                height,
                key: fields[3].starts_with('K'),
            }
        })
        .collect()
}

#[test]
#[ignore = "requires ffmpeg with libx264, libx265 and ffprobe"]
fn detects_on_display_timeline_and_drains_a_single_keyframe() {
    for (hevc, format, bframes) in [
        (false, "yuv420p", 0),
        (false, "yuv420p", 3),
        (true, "yuv420p", 0),
        (true, "yuv420p10le", 3),
    ] {
        let frames = generate(hevc, format, bframes);
        assert_eq!(frames.len(), 24);
        assert_eq!(frames.iter().filter(|f| f.key).count(), 1);
        if bframes != 0 {
            assert!(frames.windows(2).any(|p| p[0].pts > p[1].pts));
        }
        let zone = vec![[0., 0.], [0.5, 0.], [0.5, 1.], [0., 1.]];
        let mut detector = Detector::new(&[zone], 50).unwrap();
        let mut events = Vec::new();
        for (index, frame) in frames.iter().enumerate() {
            if let Some((jpeg, motion)) = detector.sample(frame) {
                assert!(jpeg.starts_with(&[255, 216]) && jpeg.ends_with(&[255, 217]));
                let sof = jpeg.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
                let h = u16::from_be_bytes(jpeg[sof + 5..sof + 7].try_into().unwrap());
                let w = u16::from_be_bytes(jpeg[sof + 7..sof + 9].try_into().unwrap());
                assert_eq!((w, h), (frame.width.min(640), frame.height.min(480)));
                if events.is_empty() {
                    assert!(index < 12);
                }
                events.push((detector.sample_pts().unwrap(), motion));
            }
        }
        assert!(
            events.len() >= 4,
            "expected inter-frame previews, got {events:?}"
        );
        assert_eq!(
            &events[..4],
            &[(0, false), (45000, false), (90000, true), (135000, false)]
        );
        detector.reset();
        assert_eq!(detector.sample_pts(), None);
        assert!(detector.sample(&frames[1]).is_none());
        let (_, moved) = detector
            .sample(&frames[0])
            .or_else(|| detector.finish_sample())
            .unwrap();
        assert!(!moved);
        assert_eq!(detector.sample_pts(), Some(0));
    }
}
