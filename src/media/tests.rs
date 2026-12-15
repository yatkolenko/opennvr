use super::*;
use bytes::Bytes;
use std::{fs, os::unix::fs::symlink, process::Command};
use tempfile::tempdir;

fn header() -> Vec<u8> {
    init(
        &[1, 66, 0, 10, 255, 225, 0, 2, 103, 1, 1, 0, 1, 104],
        128,
        96,
    )
}

fn sample(n: i64) -> Sample {
    Sample {
        data: Bytes::from(vec![0, 0, 0, 2, if n == 0 { 101 } else { 65 }, n as u8]),
        pts: n * 9000,
        duration: 9000,
        key: n == 0,
    }
}

#[test]
fn one_writer_and_no_overwrite() {
    let dir = tempdir().unwrap();
    let part = dir.path().join("clip.mp4.part");
    let target = part.with_extension("");
    let mut writer = Writer::create(&part, &header()).unwrap();
    writer.append(&fragment(1, 0, &[sample(0)])).unwrap();
    assert!(Writer::create(&part, &header()).is_err());
    assert!(recover(&part).is_err());
    fs::write(&target, b"old").unwrap();
    assert!(writer.finish().is_err());
    assert_eq!(fs::read(&target).unwrap(), b"old");
    assert_eq!(inspect(&part).unwrap().duration_ms, 100);
}

#[test]
fn reject_links_and_traversal() {
    let dir = tempdir().unwrap();
    let part = dir.path().join("clip.mp4.part");
    let link = dir.path().join("link.mp4.part");
    let mut writer = Writer::create(&part, &header()).unwrap();
    writer.append(&fragment(1, 0, &[sample(0)])).unwrap();
    drop(writer);
    symlink(&part, &link).unwrap();
    assert!(recover(&link).is_err());
    let alias = dir.path().join("alias");
    symlink(dir.path(), &alias).unwrap();
    assert!(Writer::create(&alias.join("test.mp4.part"), &header()).is_err());
    assert!(Writer::create(&dir.path().join("../test.mp4.part"), &header()).is_err());
    fs::hard_link(&part, dir.path().join("extra")).unwrap();
    assert!(recover(&part).is_err());
}

#[test]
fn recover_frame_prefix_after_torn_write() {
    let dir = tempdir().unwrap();
    let part = dir.path().join("clip.mp4.part");
    let target = part.with_extension("");
    let first = fragment(1, 0, &[sample(0), sample(1)]);
    let last = fragment(2, 18000, &[sample(2), sample(3), sample(4)]);
    // Partial moof, partial mdat header, torn first/last frame and bit rot.
    for (cut, frames) in [
        (1, 2),
        (last.len() - 20, 2),
        (last.len() - 13, 2),
        (last.len() - 8, 3),
        (last.len() - 1, 4),
        (last.len(), 4),
    ] {
        let mut bytes = [header(), first.clone(), last[..cut].to_vec()].concat();
        if cut == last.len() {
            *bytes.last_mut().unwrap() ^= 1;
        }
        fs::write(&part, bytes).unwrap();
        assert!(inspect(&part).is_err());
        let info = recover(&part).unwrap();
        assert!(!part.exists());
        assert_eq!(info.duration_ms, frames * 100);
        assert_eq!(info.size, target.metadata().unwrap().len());
        assert_eq!(inspect(&target).unwrap(), info);
        fs::remove_file(&target).unwrap();
    }
}

#[test]
fn invalid_first_fragment_never_publishes() {
    let dir = tempdir().unwrap();
    let part = dir.path().join("clip.mp4.part");
    let mut writer = Writer::create(&part, &header()).unwrap();
    assert!(writer.append(&fragment(1, 0, &[sample(1)])).is_err());
    assert!(writer.append(&fragment(1, 1, &[sample(0)])).is_err());
    assert!(writer.finish().is_err());
    assert!(recover(&part).is_err());
    assert_eq!(fs::read(&part).unwrap(), header());
}

fn run(cmd: &mut Command) -> String {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn decoded(path: &Path) -> Vec<String> {
    run(Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(path)
        .args(["-vsync", "0", "-f", "framemd5", "-"]))
    .lines()
    .filter(|s| !s.starts_with('#'))
    .map(|s| s.rsplit(',').next().unwrap().trim().to_owned())
    .collect()
}

#[test]
#[ignore = "requires ffmpeg with libx264 and drawtext, and ffprobe"]
fn decode_recovered_frames() {
    verify_recording("libx264", b"avcC");
}

#[test]
#[cfg(feature = "hevc")]
#[ignore = "requires ffmpeg with libx265 and drawtext, and ffprobe"]
fn decode_recovered_hevc_frames() {
    verify_recording("libx265", b"hvcC");
}

fn verify_recording(codec: &str, config: &[u8; 4]) {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source.mp4");
    let part = dir.path().join("clip.mp4.part");
    let mp4 = part.with_extension("");
    let font = if cfg!(target_os = "macos") {
        "fontfile=/System/Library/Fonts/Supplemental/Arial.ttf:"
    } else {
        ""
    };
    let input = format!(
        "testsrc2=size=128x96:rate=10,drawtext={font}text='%{{n}}':fontsize=24:x=8:y=8:fontcolor=white"
    );
    for bframes in ["0", "2"] {
        let mut command = Command::new("ffmpeg");
        command.args([
            "-v",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            &input,
            "-frames:v",
            "20",
            "-c:v",
            codec,
            "-video_track_timescale",
            "90000",
            "-g",
            "10",
            "-bf",
            bframes,
            "-sc_threshold",
            "0",
        ]);
        if codec == "libx265" {
            command.args([
                "-x265-params",
                &format!("pools=none:frame-threads=1:log-level=error:open-gop=0:keyint=10:scenecut=0:b-adapt=0:bframes={bframes}"),
            ]);
        }
        run(command.arg(&source));
        let input = fs::read(&source).unwrap();
        let pos = input.windows(4).position(|s| s == config).unwrap();
        let len = u32::from_be_bytes(input[pos - 4..pos].try_into().unwrap()) as usize;
        let init = init(&input[pos + 4..pos + len - 4], 128, 96);
        assert_eq!(
            &init[24..28],
            if codec == "libx265" { b"hvc1" } else { b"avc1" }
        );
        let packets = run(Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-of",
                "csv=p=0",
                "-show_entries",
                "packet=pts,duration,size,pos,flags",
            ])
            .arg(&source));
        let frames: Vec<_> = packets
            .lines()
            .map(|line| {
                let fields: Vec<_> = line.split(',').collect();
                let start: usize = fields[3].parse().unwrap();
                let len: usize = fields[2].parse().unwrap();
                Sample {
                    data: Bytes::copy_from_slice(&input[start..start + len]),
                    pts: fields[0].parse().unwrap(),
                    duration: fields[1].parse().unwrap(),
                    key: fields[4].starts_with('K'),
                }
            })
            .collect();
        let expected = decoded(&source);
        assert_eq!(expected.len(), 20);
        assert_eq!(frames.iter().map(|s| s.pts).is_sorted(), bframes == "0");
        let mut writer = Writer::create(&part, &init).unwrap();
        writer.append(&fragment(1, 0, &frames[..10])).unwrap();
        let last = fragment(2, 90000, &frames[10..]);
        let count = if bframes == "0" {
            drop(writer);
            let mut file = fs::OpenOptions::new().append(true).open(&part).unwrap();
            file.write_all(&last[..last.len() - 1]).unwrap();
            drop(file);
            recover(&part).unwrap();
            19
        } else {
            writer.append(&last).unwrap();
            writer.finish().unwrap();
            20
        };
        assert_eq!(inspect(&mp4).unwrap().duration_ms, count * 100);
        assert_eq!(decoded(&mp4), expected[..count as usize]);
        let (offset, jpeg) = snapshot(File::open(&mp4).unwrap(), 600).unwrap();
        assert!(offset.abs_diff(600) <= 500 && jpeg.starts_with(&[255, 216]));
        fs::remove_file(&mp4).unwrap();
    }
}
