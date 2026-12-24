use super::*;
use std::{
    fs,
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

fn synthetic(port: u16) -> Input {
    Input {
        url: format!("rtsp://127.0.0.1:{port}/stream"),
        username: String::new(),
        password: String::new(),
    }
}

#[test]
fn classifies_connect_errors_from_dsm_and_desktop_without_exposing_details() {
    for (cause, expected) in [
        ("Host is unreachable (os error 113)", "tcp_unreachable"),
        ("No route to host (os error 65)", "tcp_unreachable"),
        ("Host is down (os error 112)", "tcp_unreachable"),
        ("Network unreachable (os error 101)", "tcp_network"),
        ("Network is unreachable (os error 51)", "tcp_network"),
        ("Operation timed out (os error 110)", "tcp_timeout"),
        ("Connection timed out (os error 110)", "tcp_timeout"),
        ("Connection refused (os error 61)", "tcp_refused"),
        ("Permission denied (os error 13)", "tcp_denied"),
        (
            "failed to lookup address information: example.invalid",
            "dns",
        ),
        ("unknown error for example.invalid:554", "tcp_connect"),
    ] {
        assert_eq!(connect_reason(cause), expected);
    }
}

#[test]
fn recognizes_hvcc_even_when_offset_four_matches_avcc() {
    let mut config = vec![
        1, 1, 0x60, 0, 0xff, 0, 0x90, 0, 0, 0, 0, 0, 60, 0xf0, 0, 0xfc, 0xfd, 0xf8, 0xf8, 0, 0, 15,
        3,
    ];
    for kind in 32..=34 {
        config.extend([128 | kind, 0, 1, 0, 3, kind << 1, 1, 0x80]);
    }
    assert!(is_hevc(&config));
    for n in 0..config.len() {
        assert!(!is_hevc(&config[..n]));
    }
    config[28] = 0x67;
    assert!(!is_hevc(&config));
}

#[test]
fn accepts_b_frames_but_rejects_jumps_and_repeated_timestamps() {
    let mut watchdog = Watchdog::new();
    assert!(watchdog.observe(0).unwrap());
    assert!(watchdog.observe(9000).unwrap());
    let deadline = watchdog.deadline;
    assert!(watchdog.observe(3000).unwrap());
    assert!(watchdog.observe(6000).unwrap());
    assert!(!watchdog.observe(6000).unwrap());
    assert!(!watchdog.observe(9000).unwrap());
    assert_eq!(deadline, watchdog.deadline);
    assert_eq!(watchdog.reason, "frozen");
    assert!(watchdog.observe(12000).unwrap());
    assert_eq!(watchdog.reason, "stalled");
    assert_eq!(watchdog.observe(900_000), Err("discontinuity"));
    assert_eq!(watchdog.observe(-900_000), Err("discontinuity"));
}

#[test]
fn rejects_inline_identity_and_wrong_protocol() {
    let mut input = synthetic(554);
    assert!(endpoint(&input).is_ok());
    input.url = input.url.replacen("//", "//demo@", 1);
    assert_eq!(endpoint(&input), Err("invalid"));
    input.url = "file:///example".into();
    assert_eq!(endpoint(&input), Err("invalid"));
}

#[tokio::test]
async fn rejected_login_pauses_even_after_network_wake() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let input = synthetic(listener.local_addr().unwrap().port());
    let (tx, mut rx) = mpsc::channel(1);
    let (cancel, stop) = watch::channel(false);
    let (network, wake) = watch::channel(0);
    let worker = tokio::spawn(run(input, tx, stop, wake));
    let (mut client, _) = timeout(Duration::from_secs(2), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut lines = tokio::io::BufReader::new(&mut client).lines();
    let mut seq = String::new();
    while let Some(line) = lines.next_line().await.unwrap() {
        if line.is_empty() {
            break;
        }
        if line.to_ascii_lowercase().starts_with("cseq:") {
            seq = line;
        }
    }
    let reply = format!(
        "RTSP/1.0 401 Unauthorized\r\n{seq}\r\nWWW-Authenticate: Basic realm=\"test\"\r\nContent-Length: 0\r\n\r\n"
    );
    client.write_all(reply.as_bytes()).await.unwrap();
    assert!(matches!(
        timeout(Duration::from_secs(2), rx.recv()).await.unwrap(),
        Some(Event::Offline("auth"))
    ));
    network.send(1).unwrap();
    assert!(
        timeout(Duration::from_millis(450), listener.accept())
            .await
            .is_err()
    );
    cancel.send(true).unwrap();
    timeout(Duration::from_secs(1), worker)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn stop_cancels_hanging_handshake() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let (tx, _rx) = mpsc::channel(1);
    let (cancel, stop) = watch::channel(false);
    let (_network, wake) = watch::channel(0);
    let input = synthetic(listener.local_addr().unwrap().port());
    let worker = tokio::spawn(run(input, tx, stop, wake));
    let _peer = timeout(Duration::from_secs(2), listener.accept())
        .await
        .unwrap()
        .unwrap();
    cancel.send(true).unwrap();
    timeout(Duration::from_secs(1), worker)
        .await
        .unwrap()
        .unwrap();
}

struct Fixture(Child);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn frame(rx: &mut mpsc::Receiver<Event>) -> Frame {
    match timeout(Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
        .unwrap()
    {
        Event::Frame(video) => video,
        Event::Offline(reason) => panic!("unexpected failure: {reason}"),
    }
}

async fn offline(rx: &mut mpsc::Receiver<Event>) -> &'static str {
    timeout(Duration::from_secs(13), async {
        loop {
            if let Event::Offline(reason) = rx.recv().await.unwrap() {
                return reason;
            }
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
#[cfg(feature = "hevc")]
#[ignore = "requires python3 and ffmpeg with libx265"]
async fn both_clients_produce_identical_hvcc_and_hevc_samples() {
    let mut fixture = Fixture(
        Command::new("python3")
            .args(["tests/rtsp_fixture.py", "--hevc", "--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(fixture.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port = line.trim().parse().expect("fixture did not start");
    let mut expected = Vec::new();
    for fallback in [false, true] {
        let input = synthetic(port);
        let (tx, mut rx) = mpsc::channel(8);
        let receiver = tokio::spawn(async move {
            let mut received = false;
            if fallback {
                crate::compat::receive(&input, &tx, &mut received).await
            } else {
                receive(&input, &tx, &mut received).await
            }
        });
        for i in 0..12 {
            let f = frame(&mut rx).await;
            assert!(is_hevc(&f.avcc));
            assert_eq!(f.key, i % 10 == 0);
            assert_eq!((f.width, f.height), (320, 240));
            assert_eq!(f.pts, i as i64 * 9000);
            if fallback {
                assert_eq!(expected[i], (f.avcc, f.data));
            } else {
                expected.push((f.avcc, f.data));
            }
        }
        receiver.abort();
        let _ = receiver.await;
    }
}

#[tokio::test]
#[ignore = "requires python3 and ffmpeg with libx264, runs for about 45 seconds"]
async fn recovers_from_synthetic_rtsp_interruptions() {
    let directory = tempfile::tempdir().unwrap();
    let mode = directory.path().join("mode");
    let stats = directory.path().join("stats");
    fs::write(&mode, "down").unwrap();
    let mut fixture = Fixture(
        Command::new("python3")
            .args(["tests/rtsp_fixture.py", "--port", "0", "--control"])
            .arg(&mode)
            .arg("--stats")
            .arg(&stats)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut first = String::new();
    BufReader::new(fixture.0.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let input = synthetic(first.trim().parse().expect("fixture did not start"));
    let (tx, mut rx) = mpsc::channel(8);
    let (cancel, stop) = watch::channel(false);
    let (network, wake) = watch::channel(0);
    let worker = tokio::spawn(run(input, tx, stop, wake));

    assert_eq!(offline(&mut rx).await, "describe_read");
    fs::write(&mode, "inter").unwrap();
    network.send(1).unwrap();
    assert_eq!(offline(&mut rx).await, "waiting_key");
    fs::write(&mode, "still").unwrap();
    network.send(2).unwrap();
    let initial = frame(&mut rx).await;
    assert!(initial.key);
    assert_eq!((initial.width, initial.height), (320, 240));
    assert_eq!(initial.avcc[0], 1);
    assert_eq!(initial.avcc[4] & 3, 3);
    assert!(!is_hevc(&initial.avcc));
    for n in 1..=105 {
        let next = frame(&mut rx).await;
        assert_eq!(next.pts - initial.pts, n * 9000);
        assert_eq!(next.data, initial.data);
    }
    for (mode_name, expected) in [
        ("freeze", "frozen"),
        ("stall", "stalled"),
        ("jump", "discontinuity"),
    ]
    .into_iter()
    .chain([("disconnect", "rtp_eof"); 10])
    {
        fs::write(&mode, mode_name).unwrap();
        let start = Instant::now();
        assert_eq!(offline(&mut rx).await, expected);
        if matches!(mode_name, "stall" | "freeze") {
            assert!(start.elapsed() >= Duration::from_secs(9));
        }
        fs::write(&mode, "live").unwrap();
        network.send_modify(|n| *n += 1);
        assert!(frame(&mut rx).await.key);
    }
    cancel.send(true).unwrap();
    timeout(Duration::from_secs(1), worker)
        .await
        .unwrap()
        .unwrap();
    let counts: serde_json::Value = serde_json::from_slice(&fs::read(stats).unwrap()).unwrap();
    assert_eq!(counts["peak"], 1);
    assert_eq!(counts["plays"], 15);
}

async fn scripted_reply(
    expected: &str,
    listener: TcpListener,
    control: String,
    mut rx: mpsc::Receiver<Event>,
) -> &'static str {
    let (mut client, _) = listener.accept().await.unwrap();
    let hevc = matches!(expected, "codec_h265" | "hevc_video");
    // Both sets of parameters come from tests/rtsp_fixture.py.
    let (codec, params) = if hevc {
        (
            "H265",
            "sprop-vps=QAEMAf//AWAAAAMAkAAAAwAAAwA8ugJA;sprop-sps=QgEBAWAAAAMAkAAAAwAAAwA8oAoIDxZbpKTC4BAAAAMAEAAAAwCggA==;sprop-pps=RAHAcYES",
        )
    } else {
        (
            "H264",
            "packetization-mode=1;sprop-parameter-sets=Z0LAC9oFB+hAAAADAEAAAAUjxQqo,aM4PyA==",
        )
    };
    let sdp = format!(
        "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=Synthetic\r\nt=0 0\r\n\
        a=control:*\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 {codec}/90000\r\n\
        a=fmtp:96 {params}\r\n\
        a=control:trackID=0\r\n"
    );
    for phase in ["DESCRIBE", "SETUP", "PLAY"] {
        let mut lines = tokio::io::BufReader::new(&mut client).lines();
        let mut cseq = String::new();
        assert!(lines.next_line().await.unwrap().unwrap().starts_with(phase));
        while let Some(line) = lines.next_line().await.unwrap() {
            if line.is_empty() {
                break;
            }
            if line.to_ascii_lowercase().starts_with("cseq:") {
                cseq = line;
            }
        }
        let status = match (phase, expected) {
            ("DESCRIBE", "describe_404") => 404,
            ("SETUP", "setup_461") => 461,
            ("PLAY", "play_455") => 455,
            _ => 200,
        };
        let headers = match phase {
            "DESCRIBE" => "Content-Type: application/sdp\r\n".to_string(),
            "SETUP" => {
                "Session: 1\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1;ssrc=00000001\r\n"
                    .into()
            }
            _ => format!("Session: 1\r\nRTP-Info: url={control};seq=1234;rtptime=1\r\n"),
        };
        let body = if phase == "DESCRIBE" {
            sdp.as_str()
        } else {
            ""
        };
        let reply = format!(
            "RTSP/1.0 {status} Synthetic\r\n{cseq}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        client.write_all(reply.as_bytes()).await.unwrap();
        if status != 200 || expected == "codec_h265" {
            break;
        }
        if phase == "PLAY" {
            // seq=7 despite the stale seq=1234 in RTP-Info. Retina
            // only needs the IDR slice header for this transport test.
            let ssrc = if expected == "rtp_ssrc" { 2 } else { 1 };
            let mut packet = vec![36, 0, 0, 16, 128, 224, 0, 7, 0, 0, 0, 1, 0, 0, 0, ssrc];
            packet.extend(if hevc {
                [0x28, 1, 0xad, 0xe0]
            } else {
                [0x65, 0x88, 0x84, 0x3a]
            });
            client.write_all(&packet).await.unwrap();
        }
    }
    match rx.recv().await.unwrap() {
        Event::Frame(frame) => {
            assert_eq!((frame.width, frame.height), (320, 240));
            if is_hevc(&frame.avcc) {
                "hevc_video"
            } else {
                "video"
            }
        }
        Event::Offline(reason) => reason,
    }
}

#[tokio::test]
async fn diagnoses_each_response_and_learns_sequence_from_packets() {
    // Serve only the handshake and a single synthetic RTP packet. Failure
    // descriptions are intentionally unrelated to the codes returned.
    for expected in [
        "describe_404",
        if cfg!(feature = "hevc") {
            "hevc_video"
        } else {
            "codec_h265"
        },
        "setup_461",
        "play_455",
        "rtp_ssrc",
        "video",
    ] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let input = synthetic(listener.local_addr().unwrap().port());
        let control = format!("{}/trackID=0", input.url);
        let (tx, rx) = mpsc::channel(2);
        let (cancel, stop) = watch::channel(false);
        let (_network, wake) = watch::channel(0);
        let worker = tokio::spawn(run(input, tx, stop, wake));
        let result = timeout(
            Duration::from_secs(3),
            scripted_reply(expected, listener, control, rx),
        )
        .await
        .unwrap();
        cancel.send(true).unwrap();
        worker.await.unwrap();
        assert_eq!(result, expected);
    }
}
