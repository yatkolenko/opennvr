//! One H.264 RTSP/TCP session per worker. Only fixed reason codes cross the
//! error boundary. Retina errors can include the full request and peer address.
use bytes::Bytes;
use futures_util::StreamExt;
use rand::Rng;
use retina::{
    client::{Credentials, Demuxed, Session, SessionOptions, SetupOptions, Transport},
    codec::{CodecItem, FrameFormat, ParametersRef},
};
use std::time::Duration;
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, sleep, timeout, timeout_at},
};
use url::Url;

const IDLE: Duration = Duration::from_secs(10);
const CLOCK: u32 = 90_000;
const BACKOFF: [u64; 6] = [1, 2, 4, 8, 15, 30];

#[derive(Clone)]
pub struct Input {
    pub url: String,
    pub username: String,
    pub password: String,
}

#[derive(Clone)]
pub struct Frame {
    /// Four-byte length-prefixed H.264 NAL units, without inline SPS and PPS.
    pub data: Bytes,
    pub avcc: Bytes,
    pub width: u16,
    pub height: u16,
    /// Extended RTP presentation timestamp at 90 kHz, relative to session start.
    pub pts: i64,
    pub key: bool,
}

pub enum Event {
    Frame(Frame),
    Offline(&'static str),
}

fn classify(error: retina::Error) -> &'static str {
    match error.status_code() {
        Some(401 | 403) => "auth",
        _ => "offline",
    }
}

fn endpoint(input: &Input) -> Result<Url, &'static str> {
    let url = Url::parse(&input.url).map_err(|_| "invalid")?;
    if url.scheme() != "rtsp"
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid");
    }
    Ok(url)
}

async fn connect(input: &Input) -> Result<(Demuxed, usize), &'static str> {
    let creds = (!input.username.is_empty() || !input.password.is_empty()).then(|| Credentials {
        username: input.username.clone(),
        password: input.password.clone(),
    });
    let options = SessionOptions::default()
        .creds(creds)
        .max_message_size(256 * 1024);
    let mut session = Session::describe(endpoint(input)?, options)
        .await
        .map_err(classify)?;
    let index = session
        .streams()
        .iter()
        .position(|stream| {
            stream.media() == "video"
                && stream.encoding_name() == "h264"
                && stream.clock_rate_hz() == CLOCK
        })
        .ok_or("unsupported")?;
    let setup = SetupOptions::default()
        .transport(Transport::Tcp(Default::default()))
        .frame_format(FrameFormat::MP4);
    session.setup(index, setup).await.map_err(classify)?;
    let playing = session.play(Default::default()).await.map_err(classify)?;
    Ok((playing.demuxed().map_err(classify)?, index))
}

struct Watchdog {
    highest: Option<i64>,
    last: Option<i64>,
    deadline: Instant,
    reason: &'static str,
}

impl Watchdog {
    fn new() -> Self {
        Self {
            highest: None,
            last: None,
            deadline: Instant::now() + IDLE,
            reason: "stalled",
        }
    }

    /// The RTP clock may go backwards briefly for B pictures. Only a new
    /// high-water mark resets the watchdog, even if stale frames keep arriving.
    fn observe(&mut self, pts: i64) -> Result<bool, &'static str> {
        if let Some(high) = self.highest {
            if pts.abs_diff(high) > 2 * u64::from(CLOCK) {
                return Err("discontinuity");
            }
            if pts <= high {
                self.reason = "frozen";
                let duplicate = pts == high || self.last == Some(pts);
                self.last = Some(pts);
                return Ok(!duplicate);
            }
        }
        self.highest = Some(pts);
        self.last = Some(pts);
        self.deadline = Instant::now() + IDLE;
        self.reason = "stalled";
        Ok(true)
    }
}

async fn receive(
    input: &Input,
    tx: &mpsc::Sender<Event>,
    received: &mut bool,
) -> Result<(), &'static str> {
    let (mut stream, index) = timeout(IDLE, connect(input))
        .await
        .map_err(|_| "timeout")??;
    let mut watchdog = Watchdog::new();
    let mut avcc = Bytes::new();
    let mut need_key = true;
    loop {
        // Check the deadline even on a permanently readable socket.
        if Instant::now() >= watchdog.deadline {
            return Err(watchdog.reason);
        }
        let item = timeout_at(watchdog.deadline, stream.next())
            .await
            .map_err(|_| watchdog.reason)?
            .ok_or("offline")?
            .map_err(classify)?;
        let CodecItem::VideoFrame(video) = item else {
            continue;
        };
        if video.loss() != 0 {
            return Err("loss");
        }
        let key = video.is_random_access_point();
        // Wait for a clean random access point on join or parameter change.
        need_key |= video.has_new_parameters();
        if need_key && !key {
            continue;
        }
        let Some(ParametersRef::Video(params)) = stream.streams()[index].parameters() else {
            continue;
        };
        // Inter pictures before the first keyframe cannot be replayed and
        // must not keep an otherwise unusable connection alive indefinitely.
        let pts = video.timestamp().elapsed();
        if !watchdog.observe(pts)? {
            need_key = true;
            continue;
        }
        if need_key {
            avcc = Bytes::copy_from_slice(params.extra_data());
            need_key = false;
        }
        let (width, height) = params.pixel_dimensions();
        if avcc.is_empty() || width == 0 || height == 0 || video.data().len() > 8 * 1024 * 1024 {
            return Err("unsupported");
        }
        let frame = Frame {
            data: Bytes::from(video.into_data()),
            avcc: avcc.clone(),
            width: width.try_into().map_err(|_| "unsupported")?,
            height: height.try_into().map_err(|_| "unsupported")?,
            pts,
            key,
        };
        timeout_at(watchdog.deadline, tx.send(Event::Frame(frame)))
            .await
            .map_err(|_| "backpressure")?
            .map_err(|_| "closed")?;
        *received = true;
    }
}

fn jitter() -> Duration {
    Duration::from_millis(rand::thread_rng().gen_range(0..=250))
}

async fn supervise(input: Input, tx: &mpsc::Sender<Event>, mut wake: watch::Receiver<u64>) {
    let mut attempt = 0;
    let mut previous = None;
    loop {
        wake.borrow_and_update();
        let mut received = false;
        let Err(reason) = receive(&input, tx, &mut received).await else {
            return;
        };
        if received {
            attempt = 0;
            previous = None;
        }
        if previous != Some(reason) {
            if tx.send(Event::Offline(reason)).await.is_err() {
                return;
            }
            previous = Some(reason);
        }
        if matches!(reason, "auth" | "invalid") {
            // A configuration change replaces the worker. Never hammer the
            // camera with rejected credentials, including on interface changes.
            std::future::pending::<()>().await;
        }
        let wait = sleep(Duration::from_secs(BACKOFF[attempt]) + jitter());
        tokio::pin!(wait);
        tokio::select! {
            _ = &mut wait => {},
            change = wake.changed() => {
                if change.is_ok() {
                    sleep(jitter()).await;
                } else {
                    wait.await;
                }
            }
        }
        attempt = (attempt + 1).min(BACKOFF.len() - 1);
    }
}

/// Run until cancelled, the control channel is dropped or the consumer exits.
/// A network wake interrupts only a pending retry, never a healthy session.
pub async fn run(
    input: Input,
    tx: mpsc::Sender<Event>,
    mut stop: watch::Receiver<bool>,
    wake: watch::Receiver<u64>,
) {
    tokio::select! {
        biased;
        _ = stop.wait_for(|done| *done) => {},
        _ = tx.closed() => {},
        _ = supervise(input, &tx, wake) => {},
    }
}

#[cfg(test)]
mod tests;
