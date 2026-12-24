//! One writer thread per camera. No detector, viewer or network I/O on that thread.
use crate::{
    media::{self, Sample, Writer},
    motion::Detector,
    source::{self, Event, Frame, Input},
    store::{Camera, Clip, Store, id, now},
};
use anyhow::{Result, ensure};
use bytes::Bytes;
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, broadcast, mpsc, watch},
    task::JoinHandle,
};

#[derive(Serialize, Clone)]
pub struct Status {
    #[serde(flatten)]
    pub config: Camera,
    pub status: &'static str,
    pub reason: Option<&'static str>,
    pub detector_reason: Option<&'static str>,
    /// Motion mode is preserving the main stream while analysis is unavailable
    /// or in its recovery tail. Only `recording` confirms a durable write.
    pub detector_fallback: bool,
    #[serde(skip)]
    preview_at: Option<Instant>,
    #[serde(skip)]
    pending_motion: Option<Instant>,
    #[serde(skip)]
    preview_lag: bool,
    pub recording: bool,
    pub width: u16,
    pub height: u16,
    pub codec: Option<&'static str>,
    pub detector_size: Option<[u16; 2]>,
    pub detector_codec: Option<&'static str>,
    pub last_detector_input: Option<i64>,
    pub last_frame: Option<i64>,
    pub last_saved: Option<i64>,
    pub last_detection: Option<i64>,
}
#[derive(Clone)]
pub struct Feed {
    pub state: Arc<Mutex<Status>>,
    pub preview: Arc<Mutex<Option<(i64, Bytes)>>>,
    pub live: broadcast::Sender<Option<Frame>>,
}
pub struct Service {
    pub store: Arc<Store>,
    pub feeds: Mutex<HashMap<String, Feed>>,
    // None closes admission permanently, including configuration changes
    // that outlive a disconnected HTTP client during shutdown.
    workers: tokio::sync::Mutex<Option<HashMap<String, Worker>>>,
    pub wake: watch::Sender<u64>,
    pub started: Instant,
}
type Gap = (i64, &'static str);

struct Worker {
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    writer: JoinHandle<Option<Gap>>,
}
impl Worker {
    async fn stop(self) -> Option<Gap> {
        self.stop.send_replace(true);
        for task in self.tasks {
            let _ = task.await;
        }
        self.writer.await.unwrap_or_default()
    }
}

impl Service {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            store,
            feeds: Mutex::default(),
            workers: tokio::sync::Mutex::new(Some(HashMap::new())),
            wake: watch::channel(0).0,
            started: Instant::now(),
        }
    }
    pub async fn shutdown(&self) {
        let workers = self.workers.lock().await.take().unwrap_or_default();
        for w in workers.values() {
            w.stop.send_replace(true);
        }
        for w in workers.into_values() {
            w.stop().await;
        }
    }
    // All cameras share a single WAL commit. A slow sync must never tie up
    // a camera thread just to persist the last observed frame timestamp.
    pub async fn heartbeats(&self) {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let latest: Vec<_> = self
                .feeds
                .lock()
                .unwrap()
                .iter()
                .filter_map(|(id, feed)| {
                    let at = feed.state.lock().unwrap().last_frame?;
                    Some((id.clone(), at))
                })
                .collect();
            let store = self.store.clone();
            if !matches!(
                tokio::task::spawn_blocking(move || store.heartbeat(&latest)).await,
                Ok(Ok(()))
            ) {
                eprintln!("opennvr: could not persist frame timestamps");
            }
        }
    }
    pub async fn start(&self, c: Camera) -> Result<()> {
        let mut guard = self.workers.lock().await;
        let workers = guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("recorder stopped"))?;
        let store = self.store.clone();
        let (c, ep) =
            tokio::task::spawn_blocking(move || store.endpoint(&c).map(|ep| (c, ep))).await??;
        // Reconnecting after an edit must not strand the old outage in the
        // archive. Hand it over only after the previous writer has drained.
        let gap = match workers.remove(&c.id) {
            Some(old) => old.stop().await,
            None => None,
        };
        let store = self.store.clone();
        let camera = c.id.clone();
        let last = tokio::task::spawn_blocking(move || -> Result<Option<i64>> {
            if c.paused {
                let t = now();
                store.online(&camera, t)?;
                if let Some((event, _)) = gap {
                    store.end_event(event, t)?;
                }
            }
            Ok(store.conn().query_row(
                "SELECT max(end) FROM clips WHERE camera=?",
                [&camera],
                |r| r.get(0),
            )?)
        })
        .await??;
        let feed = Feed {
            state: Arc::new(Mutex::new(Status {
                config: c.clone(),
                status: if c.paused { "paused" } else { "connecting" },
                reason: None,
                detector_reason: None,
                detector_fallback: false,
                preview_at: None,
                pending_motion: None,
                preview_lag: false,
                recording: false,
                width: 0,
                height: 0,
                codec: None,
                detector_size: None,
                detector_codec: None,
                last_detector_input: None,
                last_frame: None,
                last_saved: last,
                last_detection: None,
            })),
            preview: Default::default(),
            live: broadcast::channel(32).0,
        };
        self.feeds
            .lock()
            .unwrap()
            .insert(c.id.clone(), feed.clone());
        if c.paused {
            return Ok(());
        }
        let (stop, rx) = watch::channel(false);
        let input = Input {
            url: ep.url,
            username: ep.username,
            password: ep.password,
        };
        let (preview_tx, mut frames) = mpsc::channel(6);
        let use_sub = !ep.sub_url.is_empty() && ep.sub_url != input.url;
        let (tx, mut incoming) =
            WriterInput::new(feed.state.clone(), (!use_sub).then(|| preview_tx.clone()));
        let mut tasks = vec![tokio::spawn(source::run(
            input.clone(),
            tx,
            rx.clone(),
            self.wake.subscribe(),
        ))];
        let detector_feed = feed.clone();
        let config = c.clone();
        if use_sub {
            let tx = preview_tx;
            tasks.push(tokio::spawn(source::run(
                Input {
                    url: ep.sub_url,
                    ..input
                },
                tx,
                rx,
                self.wake.subscribe(),
            )));
        }
        tasks.push(tokio::task::spawn_blocking(move || {
            let Some(mut detector) = Detector::new(&config.zones, config.sensitivity) else {
                detector_feed.state.lock().unwrap().detector_reason = Some("detector_config");
                return;
            };
            detector.set_local_exposure(config.local_exposure);
            detector.set_headlight_filter(config.headlight_filter);
            while let Some(event) = frames.blocking_recv() {
                match event {
                    Event::Offline(reason) => {
                        detector_feed.state.lock().unwrap().detector_reason = Some(reason);
                        detector.reset();
                    }
                    Event::Frame(frame) => {
                        {
                            let mut state = detector_feed.state.lock().unwrap();
                            if frame.key || state.detector_codec.is_none() {
                                state.detector_size = Some([frame.width, frame.height]);
                                state.detector_codec = Some(codec(&frame));
                            }
                            state.last_detector_input = Some(now());
                        }
                        if let Some((jpeg, moved)) = detector.sample(&frame) {
                            let t = now();
                            *detector_feed.preview.lock().unwrap() = Some((t, jpeg));
                            let mut state = detector_feed.state.lock().unwrap();
                            state.last_detection = Some(t);
                            state.preview_at = Some(Instant::now());
                            state.detector_reason = None;
                            if moved {
                                state.pending_motion = state.preview_at;
                            }
                        }
                    }
                }
            }
        }));
        let store = self.store.clone();
        let cid = c.id.clone();
        let writer = tokio::task::spawn_blocking(move || {
            let mut r = Recorder::new(c, store, feed);
            r.gap = gap;
            while let Some((event, budget)) = incoming.blocking_recv() {
                drop(budget);
                if r.handle(event).is_err() {
                    r.failed();
                }
            }
            if r.close().is_err() {
                r.failed();
            }
            r.clear_motion(now());
            r.end_fallback(now());
            let _ = r.feed.live.send(None);
            r.gap
        });
        workers.insert(
            cid,
            Worker {
                stop,
                tasks,
                writer,
            },
        );
        Ok(())
    }
}

// A slow fsync must not stop RTSP reads or shift events to the time at
// which the writer resumed. Bound the same queue by count and compressed
// bytes. Semaphore permits do not allocate the idle budget.
const QUEUE_FRAMES: usize = 600;
const QUEUE_BYTES: usize = 16 * 1024 * 1024;

struct Received {
    event: Event,
    utc: i64,
    at: Instant,
    preview: Option<Instant>,
    motion: Option<Instant>,
}

type Queued = (Received, OwnedSemaphorePermit);

struct WriterInput {
    tx: mpsc::Sender<Queued>,
    budget: Arc<Semaphore>,
    state: Arc<Mutex<Status>>,
    detector: Option<mpsc::Sender<Event>>,
}

impl WriterInput {
    fn new(
        state: Arc<Mutex<Status>>,
        detector: Option<mpsc::Sender<Event>>,
    ) -> (Self, mpsc::Receiver<Queued>) {
        let (tx, rx) = mpsc::channel(QUEUE_FRAMES);
        (
            Self {
                tx,
                budget: Arc::new(Semaphore::new(QUEUE_BYTES)),
                state,
                detector,
            },
            rx,
        )
    }

    fn observe(&self, event: Event) -> Received {
        // Snapshot analysis alongside the incoming frame. Reading the latest
        // detector state while draining a backlog would lose short bursts.
        let mut state = self.state.lock().unwrap();
        let received = Received {
            utc: now(),
            at: Instant::now(),
            preview: state.preview_at,
            motion: state.pending_motion.take(),
            event,
        };
        if let Some(tx) = &self.detector {
            if state.preview_lag {
                state.preview_lag = tx.try_send(Event::Offline("lag")).is_err();
            }
            if !state.preview_lag {
                state.preview_lag = tx.try_send(received.event.clone()).is_err();
            }
        }
        received
    }
}

impl source::Delivery for WriterInput {
    async fn send(&self, event: Event) -> Result<(), ()> {
        let bytes = match &event {
            Event::Frame(frame) => frame.data.len() + frame.avcc.len(),
            Event::Offline(_) => 0,
        };
        if bytes > QUEUE_BYTES {
            return Err(());
        }
        let received = self.observe(event);
        let budget = self
            .budget
            .clone()
            .acquire_many_owned(bytes as u32)
            .await
            .map_err(|_| ())?;
        self.tx.send((received, budget)).await.map_err(|_| ())
    }

    async fn closed(&self) {
        self.tx.closed().await
    }
}

#[derive(Clone)]
struct Stamped {
    frame: Frame,
    utc: i64,
}
// RTSP supplies presentation time, not decode time. Preserve decode order
// while estimating the frame period from adjacent presentation instants.
// A forward reference picture must not add several frame periods per B-frame.
fn set_durations(samples: &mut [Sample], previous: u32, next: Option<i64>) -> u32 {
    let mut pts: Vec<_> = samples.iter().map(|s| s.pts).collect();
    let reordered = !pts.is_sorted();
    pts.sort_unstable();
    let mut periods: Vec<_> = pts
        .windows(2)
        .map(|p| p[1] - p[0])
        .filter(|v| (90..=180_000).contains(v))
        .collect();
    periods.sort_unstable();
    let period = if periods.is_empty() {
        previous
    } else {
        periods[(periods.len() - 1) / 2] as u32
    };
    for (i, s) in samples.iter_mut().enumerate() {
        s.duration = if reordered {
            period
        } else {
            // A guessed duration at every sync drifts away from the actual
            // timestamps when the source has an uneven frame cadence.
            pts.get(i + 1)
                .copied()
                .or(next)
                .map(|t| t - pts[i])
                .filter(|d| (1..=180_000).contains(d))
                .map_or(period, |d| d as u32)
        };
    }
    period
}

struct Segment {
    clip: Clip,
    writer: Option<Writer>,
    init: Vec<u8>,
    limit: u64,
    first: i64,
    base: u64,
    sequence: u32,
    batch: Vec<Sample>,
    bytes: usize,
    written: u64,
    last_flush: Instant,
    period: u32,
}
impl Segment {
    fn open(cam: &str, s: &Stamped) -> Result<Self> {
        ensure!(s.frame.key);
        let clip = Clip {
            id: id(),
            camera: cam.into(),
            start: s.utc,
            end: 0,
            size: 0,
            protected: false,
        };
        let init = media::init(&s.frame.avcc, s.frame.width, s.frame.height);
        ensure!(!init.is_empty());
        Ok(Self {
            clip,
            writer: None,
            init,
            limit: u64::MAX,
            first: s.frame.pts,
            base: 0,
            sequence: 1,
            batch: Vec::new(),
            bytes: 0,
            written: 0,
            last_flush: Instant::now(),
            period: 4500,
        })
    }
    fn push(&mut self, frame: Frame) {
        let pts = frame.pts - self.first;
        self.bytes += frame.data.len();
        self.batch.push(Sample {
            data: frame.data,
            pts,
            key: frame.key,
            duration: self.period,
        });
    }
    fn flush(&mut self, store: &Store, feed: &Feed, next_pts: Option<i64>) -> Result<()> {
        if self.batch.is_empty() {
            return Ok(());
        }
        self.period = set_durations(
            &mut self.batch,
            self.period,
            next_pts.map(|p| p - self.first),
        );
        let frag = media::fragment(self.sequence, self.base, &self.batch);
        ensure!(!frag.is_empty());
        // Reserve a playable first fragment and its header together. A full
        // protected quota must not produce an empty part at every retry.
        let additional = (self.init.len() + frag.len()) as u64;
        let total = self.written + additional;
        self.limit = store.reserve(&self.clip.camera, total, additional)?;
        if self.writer.is_none() {
            self.writer = Some(Writer::create(&store.part(&self.clip)?, &self.init)?);
            self.init = Vec::new();
        }
        self.writer.as_mut().unwrap().append(&frag)?;
        self.written = total;
        store.committed(&self.clip.camera);
        self.base += self
            .batch
            .iter()
            .map(|f| u64::from(f.duration))
            .sum::<u64>();
        self.batch.clear();
        self.sequence += 1;
        self.bytes = 0;
        self.last_flush = Instant::now();
        let mut status = feed.state.lock().unwrap();
        status.last_saved = Some(self.clip.start + (self.base / 90) as i64);
        status.recording = true;
        Ok(())
    }

    fn finish(self, store: &Store) -> Result<()> {
        let Some(writer) = self.writer else {
            return Ok(());
        };
        match writer.finish() {
            Ok(info) => store.publish(&self.clip, info, false),
            Err(error) => {
                // A failed append can leave a torn suffix. Keep the durable
                // prefix available immediately if the volume still accepts
                // writes. Startup will retry any incomplete publication.
                if let Ok(info) = media::recover(&store.part(&self.clip)?) {
                    store.publish(&self.clip, info, true)?;
                }
                Err(error.into())
            }
        }
    }
}

// Six missed samples at the normal 2 Hz cadence. Start counting only when
// the main stream has supplied a usable keyframe. The ordinary pre-roll
// buffer covers this delay when configured for at least three seconds.
const PREVIEW_GRACE: Duration = Duration::from_secs(3);

#[derive(Default)]
enum DetectorGuard {
    #[default]
    Healthy,
    Stale,
    Recovering(Instant),
}

impl DetectorGuard {
    fn update(&mut self, since: Instant, preview: Option<Instant>, at: Instant, post: Duration) {
        let latest = preview.unwrap_or(since).max(since);
        if at.saturating_duration_since(latest) >= PREVIEW_GRACE {
            *self = Self::Stale;
        } else {
            match *self {
                Self::Stale => *self = Self::Recovering(latest),
                // A lone keyframe after a stall does not prove that the
                // detector can keep decoding the stream.
                Self::Recovering(first)
                    if latest > first && at.saturating_duration_since(first) >= post =>
                {
                    *self = Self::Healthy;
                }
                _ => {}
            }
        }
    }
}

fn codec(frame: &Frame) -> &'static str {
    if source::is_hevc(&frame.avcc) {
        "H.265"
    } else {
        "H.264"
    }
}

struct Recorder {
    config: Camera,
    detector: DetectorGuard,
    fallback_event: Option<i64>,
    store: Arc<Store>,
    feed: Feed,
    segment: Option<Segment>,
    ring: VecDeque<Stamped>,
    buffered: usize,
    avcc: Bytes,
    active: Option<(i64, Instant)>,
    gap: Option<Gap>,
    since: Instant,
    anchor: Option<(i64, i64)>,
    retry: Option<Instant>,
}
impl Recorder {
    fn new(config: Camera, store: Arc<Store>, feed: Feed) -> Self {
        Self {
            config,
            detector: DetectorGuard::default(),
            fallback_event: None,
            store,
            feed,
            segment: None,
            ring: VecDeque::new(),
            buffered: 0,
            avcc: Bytes::new(),
            active: None,
            gap: None,
            since: Instant::now(),
            anchor: None,
            retry: None,
        }
    }
    fn close(&mut self) -> Result<()> {
        self.close_at(None)
    }
    fn close_at(&mut self, next_pts: Option<i64>) -> Result<()> {
        if let Some(mut segment) = self.segment.take() {
            let flushed = segment.flush(&self.store, &self.feed, next_pts);
            segment.finish(&self.store)?;
            flushed?;
        }
        self.feed.state.lock().unwrap().recording = false;
        Ok(())
    }
    fn clear_motion(&mut self, t: i64) {
        if let Some((event, _)) = self.active.take() {
            let _ = self.store.end_event(event, t);
        }
    }
    fn end_fallback(&mut self, t: i64) {
        if let Some(event) = self.fallback_event.take() {
            let _ = self.store.end_event(event, t);
        }
    }
    fn reset(&mut self, t: i64) {
        self.avcc = Bytes::new();
        self.anchor = None;
        self.detector = DetectorGuard::default();
        self.feed.state.lock().unwrap().detector_fallback = false;
        self.ring.clear();
        self.buffered = 0;
        self.clear_motion(t);
        self.end_fallback(t);
        let _ = self.feed.live.send(None);
    }
    fn gap(&mut self, kind: &'static str) {
        let mut state = self.feed.state.lock().unwrap();
        state.recording = false;
        state.status = kind;
        let t = state.last_frame.unwrap_or_else(now);
        drop(state);
        // A stalled stream commonly refuses the next connection. The outage
        // stays open until a usable picture arrives, with one recovery notice.
        let link = |reason: &str| matches!(reason, "stalled" | "offline");
        if self
            .gap
            .is_some_and(|(_, reason)| reason == kind || (link(reason) && link(kind)))
        {
            return;
        }
        if let Some((event, _)) = self.gap.take() {
            let _ = self.store.end_event(event, t);
        }
        if let Ok(event) = self.store.start_event(&self.config.id, kind, t) {
            self.gap = Some((event, kind));
        }
    }
    fn failed(&mut self) {
        if let Some(segment) = self.segment.take() {
            let _ = segment.finish(&self.store);
        }
        self.store.release(&self.config.id);
        self.reset(now());
        self.gap("storage");
        self.feed.state.lock().unwrap().reason = Some("storage");
        self.retry = Some(Instant::now() + Duration::from_secs(5));
    }
    fn handle(&mut self, received: Received) -> Result<()> {
        let Received {
            event,
            utc: t,
            at: arrival,
            preview,
            motion,
        } = received;
        let frame = match event {
            Event::Frame(f) => f,
            Event::Offline(reason) => {
                self.close()?;
                self.reset(t);
                self.feed.state.lock().unwrap().reason = Some(reason);
                self.gap(match reason {
                    "stalled" | "frozen" | "waiting_key" | "missing_parameters" | "rtp_timeout" => {
                        "stalled"
                    }
                    "auth" => "auth",
                    "backpressure" => "storage",
                    _ => "offline",
                });
                return Ok(());
            }
        };
        if self.retry.is_some_and(|d| Instant::now() < d) {
            return Ok(());
        }
        self.retry = None;
        if self.avcc != frame.avcc {
            self.close()?;
            self.reset(t);
            if !frame.key {
                return Ok(());
            }
            self.avcc = frame.avcc.clone();
            self.anchor = Some((frame.pts, t));
            self.since = arrival;
            self.store.online(&self.config.id, t)?;
            if let Some((event, _)) = self.gap.take() {
                self.store.end_event(event, t)?;
            }
        }
        let (pts, utc) = self.anchor.unwrap();
        let at = utc + (frame.pts - pts) / 90;
        if frame.key && t.abs_diff(at) > 5000 {
            self.close()?;
            self.ring.clear();
            self.buffered = 0;
            self.anchor = Some((frame.pts, t));
            let e = self.store.start_event(&self.config.id, "clock", t)?;
            self.store.end_event(e, t)?;
        }
        let (pts, utc) = self.anchor.unwrap();
        let stamp = Stamped {
            utc: utc + (frame.pts - pts) / 90,
            frame,
        };
        let was_healthy = matches!(self.detector, DetectorGuard::Healthy);
        {
            let mut state = self.feed.state.lock().unwrap();
            state.status = "online";
            state.reason = None;
            state.last_frame = Some(t);
            state.width = stamp.frame.width;
            state.height = stamp.frame.height;
            if stamp.frame.key || state.codec.is_none() {
                state.codec = Some(codec(&stamp.frame));
            }
            if self.config.mode == "motion" {
                self.detector.update(
                    self.since,
                    preview,
                    arrival,
                    Duration::from_secs(u64::from(self.config.post)),
                );
                state.detector_fallback = !matches!(self.detector, DetectorGuard::Healthy);
                if matches!(self.detector, DetectorGuard::Stale) && state.preview_at == preview {
                    state.detector_reason.get_or_insert("detector_timeout");
                }
            }
        }
        let _ = self.feed.live.send(Some(stamp.frame.clone()));
        // Record the cause once per interval, including the recovery tail.
        // A missing diagnostic must never prevent the fail-safe write.
        let healthy = matches!(self.detector, DetectorGuard::Healthy);
        if was_healthy && !healthy {
            self.fallback_event = self
                .store
                .start_event(&self.config.id, "detector_fallback", t)
                .ok();
        } else if !was_healthy && healthy {
            self.end_fallback(t);
        }
        if let Some(trigger) = motion.filter(|m| *m >= self.since) {
            let event = match self.active {
                Some((event, _)) => event,
                None => self.store.start_event(&self.config.id, "motion", t)?,
            };
            self.active = Some((
                event,
                trigger
                    + Duration::from_secs(u64::from(self.config.post))
                        .max(Duration::from_millis(750)),
            ));
        }
        if self.active.is_some_and(|(_, until)| arrival > until) {
            self.clear_motion(t);
        }
        let wanted = self.config.mode == "continuous"
            || (self.config.mode == "motion" && (self.active.is_some() || !healthy));
        if !wanted {
            // Closing on a dependent picture leaves the pre-roll empty until
            // the next keyframe. Save the rest of this GOP so another trigger
            // in that interval still has a decodable start. Bound the tail if
            // the encoder stops sending random access pictures.
            if !stamp.frame.key
                && self
                    .segment
                    .as_ref()
                    .is_some_and(|s| stamp.frame.pts - s.first < 60 * 90_000)
            {
                return self.write(stamp.frame);
            }
            self.close_at(Some(stamp.frame.pts))?;
            if self.config.mode == "motion" {
                self.buffer(stamp);
            }
            return Ok(());
        }
        if stamp.frame.key
            && self.segment.as_ref().is_some_and(|s| {
                stamp.frame.pts - s.first >= 30 * 90_000
                    || s.written + s.bytes as u64 >= s.limit / 2
            })
        {
            self.close_at(Some(stamp.frame.pts))?;
        }
        if self.segment.is_none() {
            if self.ring.is_empty() && !stamp.frame.key {
                return Ok(());
            }
            let start = self.ring.front().unwrap_or(&stamp);
            self.segment = Some(Segment::open(&self.config.id, start)?);
            while let Some(old) = self.ring.pop_front() {
                self.write(old.frame)?;
            }
            self.buffered = 0;
        }
        self.write(stamp.frame)
    }
    fn buffer(&mut self, s: Stamped) {
        if self.ring.is_empty() && !s.frame.key {
            return;
        }
        self.buffered += s.frame.data.len();
        let before = s.frame.pts - i64::from(self.config.pre) * 90_000;
        self.ring.push_back(s);
        while self.buffered > 24 * 1024 * 1024
            || self.ring.len() > 4096
            || self
                .ring
                .iter()
                .skip(1)
                .find(|s| s.frame.key)
                .is_some_and(|s| s.frame.pts <= before)
        {
            if self.ring.is_empty() {
                break;
            }
            loop {
                let Some(old) = self.ring.pop_front() else {
                    break;
                };
                self.buffered -= old.frame.data.len();
                if self.ring.front().is_none_or(|s| s.frame.key) {
                    break;
                }
            }
        }
    }
    fn write(&mut self, f: Frame) -> Result<()> {
        let s = self.segment.as_mut().unwrap();
        let elapsed = f.pts - s.first - s.base as i64;
        if elapsed >= 162_000
            || s.last_flush.elapsed() >= Duration::from_millis(1800)
            || s.batch.len() >= 1024
            || s.bytes + f.data.len() > 4 * 1024 * 1024
        {
            s.flush(&self.store, &self.feed, Some(f.pts))?;
        }
        s.push(f);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Delivery;
    use std::{fs, os::unix::fs::PermissionsExt};

    async fn paused_camera() -> (tempfile::TempDir, Arc<Store>, Camera, Feed) {
        use crate::store::Endpoint;

        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let db = Arc::new(Store::open(dir.path()).unwrap());
        db.conn()
            .execute("UPDATE limits SET quota=20000000,reserve=0", [])
            .unwrap();
        let c = Camera {
            id: id(),
            name: "Synthetic".into(),
            mode: "continuous".into(),
            paused: true,
            zones: vec![],
            sensitivity: 75,
            local_exposure: false,
            headlight_filter: false,
            pre: 5,
            post: 5,
            priority: 5,
            days: 0,
            secret: String::new(),
        };
        db.save_camera(&c, &Endpoint::default(), Some(1)).unwrap();
        let service = Service::new(db.clone());
        // Obtain a feed without starting a network worker.
        let saved = db.cameras().unwrap().remove(0);
        service.start(saved.clone()).await.unwrap();
        service.shutdown().await;
        assert!(service.start(saved.clone()).await.is_err());
        let feed = service.feeds.lock().unwrap()[&c.id].clone();
        (dir, db, saved, feed)
    }

    fn picture(pts: i64, data: Bytes) -> Event {
        Event::Frame(Frame {
            data,
            avcc: Bytes::from_static(&[1, 66, 0, 10, 255, 225, 0, 2, 103, 1, 1, 0, 1, 104]),
            width: 128,
            height: 96,
            key: pts % 180_000 == 0,
            pts,
        })
    }

    #[tokio::test]
    async fn repeated_connection_failures_share_a_single_gap() {
        let (_dir, db, camera, feed) = paused_camera().await;
        let mut writer = Recorder::new(camera, db.clone(), feed);
        writer.gap("stalled");
        let first = writer.gap.unwrap().0;
        writer.gap("offline");
        assert_eq!(writer.feed.state.lock().unwrap().status, "offline");
        writer.gap("stalled");
        assert_eq!(writer.gap.unwrap().0, first);
        let count: i64 = db
            .conn()
            .query_row(
                "SELECT count(*) FROM events WHERE kind IN ('stalled','offline')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);
        writer.gap("storage");
        assert_ne!(writer.gap.unwrap().0, first);
    }

    #[tokio::test]
    async fn writer_queue_bounds_bytes_and_frames_and_releases_cancelled_sends() {
        use futures_util::FutureExt;
        let (_dir, _db, _cam, feed) = paused_camera().await;
        let (input, mut queue) = WriterInput::new(feed.state, None);
        let large = picture(0, vec![0; QUEUE_BYTES / 2 - 14].into());
        let tiny = picture(0, Bytes::from_static(&[1]));
        input.send(large.clone()).await.unwrap();
        input.send(large).await.unwrap();
        assert_eq!(input.budget.available_permits(), 0);
        assert!(input.send(tiny.clone()).now_or_never().is_none());
        drop(queue.try_recv().unwrap());
        drop(queue.try_recv().unwrap());
        assert_eq!(input.budget.available_permits(), QUEUE_BYTES);

        for _ in 0..QUEUE_FRAMES {
            input.send(tiny.clone()).await.unwrap();
        }
        let left = input.budget.available_permits();
        assert!(input.send(tiny.clone()).now_or_never().is_none());
        assert_eq!(input.budget.available_permits(), left);
        assert_eq!(queue.len(), QUEUE_FRAMES);
        drop(queue);
        assert_eq!(input.budget.available_permits(), QUEUE_BYTES);
        assert!(input.send(tiny).await.is_err());
    }

    #[tokio::test]
    async fn delayed_writer_preserves_motion_and_capture_timestamps() {
        let (_dir, db, mut c, feed) = paused_camera().await;
        c.mode = "motion".into();
        c.pre = 1;
        c.post = 1;
        let (input, mut queue) = WriterInput::new(feed.state.clone(), None);
        let mut writer = Recorder::new(c.clone(), db.clone(), feed.clone());
        // Simulate an eight-second backlog with two isolated motion triggers.
        // The writer does not observe the detector until both have finished.
        let base = Instant::now() - Duration::from_secs(12);
        let utc = now() - 12_000;
        for n in 0..=16 {
            let at = base + Duration::from_millis(n * 500);
            {
                let mut status = feed.state.lock().unwrap();
                status.preview_at = Some(at);
                if matches!(n, 2 | 10) {
                    status.pending_motion = Some(at);
                }
            }
            input
                .send(picture(n as i64 * 45_000, Bytes::from_static(&[1])))
                .await
                .unwrap();
        }
        for n in 0..=16 {
            let (mut item, _) = queue.try_recv().unwrap();
            item.at = base + Duration::from_millis(n * 500);
            item.utc = utc + n as i64 * 500;
            writer.handle(item).unwrap();
        }
        assert!(writer.segment.is_none());
        let events = db.events(&c.id, 0, i64::MAX).unwrap();
        assert_eq!(events.len(), 2);
        for (event, offset) in events.iter().rev().zip([1000, 5000]) {
            assert_eq!(event.kind, "motion");
            assert_eq!(event.start, utc + offset);
            assert_eq!(event.end, Some(utc + offset + 1500));
            let clip = db.clip(event.video.as_ref().unwrap()).unwrap().unwrap();
            assert_eq!(clip.start, event.start - 1000);
            assert!(clip.end >= event.end.unwrap());
        }
        assert_eq!(feed.state.lock().unwrap().last_frame, Some(utc + 8000));
        writer
            .handle(input.observe(Event::Offline("backpressure")))
            .unwrap();
        assert_eq!(feed.state.lock().unwrap().status, "storage");
    }

    #[tokio::test]
    async fn storage_retry_keeps_synced_fragments_and_creates_no_empty_parts() {
        let (_dir, db, c, feed) = paused_camera().await;
        let mut recorder = Recorder::new(c.clone(), db.clone(), feed.clone());
        let (input, _rx) = WriterInput::new(feed.state.clone(), None);
        let frame = |pts| input.observe(picture(pts, vec![1; 600_000].into()));
        let parts = || {
            fs::read_dir(db.root.join("archive"))
                .unwrap()
                .filter(|e| e.as_ref().unwrap().path().extension().unwrap() == "part")
                .count()
        };
        recorder.handle(frame(0)).unwrap();
        assert_eq!(parts(), 0);
        recorder.handle(frame(162_000)).unwrap();
        let written = db.camera_usage().unwrap()[&c.id].1;
        assert!(written > 600_000);
        assert!(feed.state.lock().unwrap().recording);
        assert_eq!(parts(), 1);
        assert!(recorder.handle(frame(324_000)).is_err());
        recorder.failed();
        assert_eq!(parts(), 0);
        let clips = db.clips(&c.id, 0, i64::MAX).unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].size, written);
        assert_eq!(db.usage().unwrap().2, written);
        assert_eq!(
            media::inspect(&db.root.join("archive").join(clips[0].file().unwrap()))
                .unwrap()
                .size,
            written
        );
        assert_eq!(feed.state.lock().unwrap().status, "storage");
        db.conn()
            .execute("UPDATE clips SET protected=1", [])
            .unwrap();
        // Another retry cannot fit even the opening fragment.
        recorder.retry = Some(Instant::now());
        recorder.handle(frame(0)).unwrap();
        assert!(recorder.close().is_err());
        recorder.failed();
        assert_eq!(parts(), 0);
        assert_eq!(db.usage().unwrap().2, written);
        assert!(!feed.state.lock().unwrap().recording);
        // Increasing this camera's quota admits the next retry on the same
        // stream. No credential rewrite or service restart is necessary.
        db.set_camera_quota(&c.id, 3).unwrap();
        assert!(db.cameras().unwrap().first() == Some(&c));
        recorder.retry = Some(Instant::now());
        recorder.handle(frame(0)).unwrap();
        recorder.handle(frame(162_000)).unwrap();
        assert!(feed.state.lock().unwrap().recording);
        assert_eq!(feed.state.lock().unwrap().reason, None);
        recorder.close().unwrap();
        assert_eq!(parts(), 0);
        assert_eq!(db.clips(&c.id, 0, i64::MAX).unwrap().len(), 2);
    }

    #[test]
    fn detector_guard_observes_startup_and_requires_sustained_recovery() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let post = Duration::from_secs(1);
        let mut guard = DetectorGuard::default();
        guard.update(start, None, at(2), post);
        assert!(matches!(guard, DetectorGuard::Healthy));
        guard.update(start, Some(at(2)), at(4), post);
        assert!(matches!(guard, DetectorGuard::Healthy));
        guard.update(start, Some(at(2)), at(5), post);
        assert!(matches!(guard, DetectorGuard::Stale));
        guard.update(start, Some(at(6)), at(6), post);
        guard.update(start, Some(at(6)), at(8), post);
        assert!(matches!(guard, DetectorGuard::Recovering(_)));
        guard.update(start, Some(at(6)), at(9), post);
        assert!(matches!(guard, DetectorGuard::Stale));
        guard.update(start, Some(at(10)), at(10), post);
        guard.update(start, Some(at(11)), at(11), post);
        assert!(matches!(guard, DetectorGuard::Healthy));
    }

    #[test]
    fn reordered_video_does_not_inflate_duration() {
        let mut batch: Vec<_> = [0, 3, 1, 2, 6, 4, 5]
            .iter()
            .map(|t| Sample {
                data: Bytes::new(),
                key: *t == 0,
                pts: t * 9000,
                duration: 4500,
            })
            .collect();
        assert_eq!(set_durations(&mut batch, 4500, Some(99_000)), 9000);
        assert_eq!(batch.iter().map(|s| s.duration).sum::<u32>(), 63000);
        assert_eq!(batch[1].pts, 27000);
    }

    #[test]
    fn uneven_frame_intervals_survive_sync_and_segment_boundaries() {
        let mut batch: Vec<_> = [0, 9000, 18_000, 30_600, 39_600, 43_200]
            .into_iter()
            .map(|pts| Sample {
                data: Bytes::new(),
                key: pts == 0,
                pts,
                duration: 0,
            })
            .collect();
        let mut period = 4500;
        for (samples, next) in batch.chunks_mut(2).zip([18_000, 39_600, 54_000]) {
            period = set_durations(samples, period, Some(next));
        }
        assert_eq!(batch.iter().map(|s| s.duration).sum::<u32>(), 54_000);
        assert_eq!(batch[5].duration, 10_800);
    }
}
