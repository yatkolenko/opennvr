//! Hold the test index while loopback RTSP is still sending video. This
//! reproduces writer backpressure without slowing a real disk or camera.
use opennvr::{
    recorder::Service,
    store::{Camera, Endpoint, Store, id},
};
use std::{
    io::{BufRead, BufReader},
    os::unix::fs::PermissionsExt,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::time::sleep;

struct Fixture(Child);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires Python 3, FFmpeg"]
async fn delayed_index_keeps_continuous_recordings_intact() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let stats = dir.path().join("stats.json");
    let mut source = Fixture(
        Command::new("python3")
            .args(["tests/rtsp_fixture.py", "--port", "0", "--stats"])
            .arg(&stats)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(source.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let port: u16 = line.trim().parse().unwrap();
    let endpoint = Endpoint {
        url: format!("rtsp://127.0.0.1:{port}/stream"),
        ..Endpoint::default()
    };
    let store = Arc::new(Store::open(dir.path()).unwrap());
    store
        .conn()
        .execute("UPDATE limits SET reserve=1000000", [])
        .unwrap();
    for i in 0..7 {
        let camera = Camera {
            id: id(),
            name: format!("Synthetic {i}"),
            mode: "continuous".into(),
            paused: false,
            zones: vec![],
            sensitivity: 90,
            local_exposure: false,
            headlight_filter: false,
            pre: 5,
            post: 2,
            priority: 5,
            days: 0,
            secret: String::new(),
        };
        store.save_camera(&camera, &endpoint, None).unwrap();
    }
    let service = Service::new(store.clone());
    let cameras = store.cameras().unwrap();
    for c in &cameras {
        service.start(c.clone()).await.unwrap();
    }
    let ready = |min| {
        service
            .feeds
            .lock()
            .unwrap()
            .values()
            .all(|f| f.state.lock().unwrap().last_saved.is_some_and(|t| t >= min))
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ready(1) && Instant::now() < deadline {
        sleep(Duration::from_millis(100)).await;
    }
    let started = ready(1);
    // Longer than the old 24-frame queue plus the ten-second RTSP watchdog.
    let locked = store.clone();
    tokio::task::spawn_blocking(move || {
        let _guard = locked.conn();
        std::thread::sleep(Duration::from_secs(16));
    })
    .await
    .unwrap();
    let resume = opennvr::store::now();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready(resume) && Instant::now() < deadline {
        sleep(Duration::from_millis(100)).await;
    }
    let caught_up = ready(resume);
    service.shutdown().await;
    assert!(started && caught_up);
    let counts: serde_json::Value = serde_json::from_slice(&std::fs::read(stats).unwrap()).unwrap();
    let mut faults = vec![];
    for c in &cameras {
        for event in store.events(&c.id, 0, i64::MAX).unwrap() {
            if event.kind != "motion" {
                faults.push((c.name.clone(), event.kind));
            }
        }
    }
    assert!(faults.is_empty(), "unexpected events: {faults:?}");
    assert_eq!(counts["plays"], cameras.len());
    for c in cameras {
        let clips = store.clips(&c.id, 0, i64::MAX).unwrap();
        assert_eq!(clips.len(), 1);
        let path = dir.path().join("archive").join(clips[0].file().unwrap());
        let decoded = Command::new("ffmpeg")
            .args(["-v", "error", "-xerror", "-i"])
            .arg(path)
            .args(["-f", "framemd5", "-"])
            .output()
            .unwrap();
        assert!(decoded.status.success());
        let data = String::from_utf8(decoded.stdout).unwrap();
        let frames = data.lines().filter(|l| !l.starts_with('#')).count();
        assert!(frames >= 160, "only {frames} frames survived the stall");
        assert_eq!(clips[0].end - clips[0].start, frames as i64 * 100);
    }
}
