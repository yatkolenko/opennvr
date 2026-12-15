use anyhow::{Result, ensure};
use opennvr::{
    api,
    recorder::Service,
    store::{Store, now},
};
use std::{
    env,
    net::SocketAddr,
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    time::sleep,
};

fn interfaces() -> Vec<String> {
    let mut list = vec![];
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for e in entries.flatten() {
            if std::fs::read_to_string(e.path().join("operstate")).is_ok_and(|s| s.trim() == "up") {
                list.push(e.file_name().to_string_lossy().to_string());
            }
        }
    }
    list.sort();
    list
}

async fn monitor(svc: Arc<Service>) {
    let mut net = interfaces();
    let mut clock = (Instant::now(), now());
    let mut next_clean = Instant::now();
    loop {
        sleep(Duration::from_secs(5)).await;
        let current = interfaces();
        if current != net {
            svc.wake.send_modify(|n| *n = n.wrapping_add(1));
            net = current;
        }
        let utc = now();
        if (utc - clock.1 - clock.0.elapsed().as_millis() as i64).abs() > 5000 {
            svc.store.clock_ok.store(false, Ordering::Relaxed);
            clock = (Instant::now(), utc);
        }
        if clock.0.elapsed() > Duration::from_secs(3600) && utc >= 1_735_689_600_000 {
            svc.store.clock_ok.store(true, Ordering::Relaxed);
        }
        if !svc.store.ready() {
            return;
        }
        if Instant::now() >= next_clean {
            let store = svc.store.clone();
            let _ = tokio::task::spawn_blocking(move || store.maintain()).await;
            next_clean = Instant::now() + Duration::from_secs(60);
        }
    }
}
async fn run() -> Result<()> {
    let dir = env::var("OPENNVR_DATA")?;
    let bind: SocketAddr = env::var("OPENNVR_BIND")
        .unwrap_or_else(|_| "127.0.0.1:19864".into())
        .parse()?;
    ensure!(bind.ip().is_loopback());
    let secure = env::var("OPENNVR_SECURE").is_ok_and(|s| s == "1");
    let listener = TcpListener::bind(bind).await?;
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let store = loop {
        if let Ok(store) = Store::open(Path::new(&dir)) {
            break Arc::new(store);
        }
        eprintln!("opennvr: waiting for writable, exclusive data directory");
        tokio::select! {_=sleep(Duration::from_secs(5))=>{},_=term.recv()=>return Ok(()),_=interrupt.recv()=>return Ok(())}
    };
    let svc = Arc::new(Service::new(store));
    for c in svc.store.cameras()? {
        if svc.start(c).await.is_err() {
            eprintln!("opennvr: camera configuration unavailable");
        }
    }
    let app = api::router(svc.clone(), secure);
    eprintln!("opennvr: ready");
    let result = tokio::select! {
        result=axum::serve(listener,app)=>result.map_err(Into::into),
        _=monitor(svc.clone())=>Err(anyhow::anyhow!("volume lost")),
        _=svc.heartbeats()=>Err(anyhow::anyhow!("heartbeat task stopped")),
        _=term.recv()=>Ok(()),
        _=interrupt.recv()=>Ok(())
    };
    svc.shutdown().await;
    result
}
#[tokio::main(worker_threads = 3)]
async fn main() -> std::process::ExitCode {
    if run().await.is_err() {
        eprintln!(
            "opennvr: service unavailable, check OPENNVR_DATA, permissions, volume and bind address"
        );
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
