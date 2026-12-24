//! One H.264 or H.265 RTSP/TCP session per worker. Only fixed reason codes cross the
//! error boundary. Retina errors can include the full request and peer address.
use bytes::Bytes;
use futures_util::StreamExt;
use rand::Rng;
use retina::{
    client::{
        Credentials, Demuxed, InitialSequenceNumberPolicy, PlayOptions, Session, SessionOptions,
        SetupOptions, Transport,
    },
    codec::{CodecItem, FrameFormat, ParametersRef},
};
use std::time::Duration;
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, sleep, timeout_at},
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
    /// Four-byte length-prefixed NAL units without inline parameter sets.
    pub data: Bytes,
    /// The avcC (H.264) or hvcC (H.265) payload, excluding the MP4 box header.
    pub avcc: Bytes,
    pub width: u16,
    pub height: u16,
    /// Extended RTP presentation timestamp at 90 kHz, relative to session start.
    pub pts: i64,
    pub key: bool,
}

/// Identify a four-byte-length HEVC decoder configuration. AVC and HEVC
/// records share a version and can even share the byte at offset four. Check
/// the reserved bits and walk the entire VPS/SPS/PPS arrays instead.
pub fn is_hevc(config: &[u8]) -> bool {
    if config.len() < 23
        || config[0] != 1
        || config[13] & 0xf0 != 0xf0
        || config[15] & 0xfc != 0xfc
        || config[16] & 0xfc != 0xfc
        || config[17] & 0xf8 != 0xf8
        || config[18] & 0xf8 != 0xf8
        || config[21] & 3 != 3
    {
        return false;
    }
    let mut arrays = &config[23..];
    let mut seen = 0;
    for _ in 0..config[22] {
        let [kind, hi, lo, rest @ ..] = arrays else {
            return false;
        };
        let ty = kind & 0x3f;
        let count = u16::from_be_bytes([*hi, *lo]);
        if kind & 0x40 != 0 || count == 0 {
            return false;
        }
        match ty {
            32..=34 => seen |= 1 << (ty - 32),
            39 | 40 => {} // Optional SEI.
            _ => return false,
        }
        arrays = rest;
        for _ in 0..count {
            let [hi, lo, rest @ ..] = arrays else {
                return false;
            };
            let size = usize::from(u16::from_be_bytes([*hi, *lo]));
            if size < 3 || size > rest.len() || rest[0] >> 1 != ty || rest[1] & 7 == 0 {
                return false;
            }
            arrays = &rest[size..];
        }
    }
    seen == 7 && arrays.is_empty()
}

#[derive(Clone)]
pub enum Event {
    Frame(Frame),
    Offline(&'static str),
}

/// Direct delivery keeps the same cancellation and backpressure deadline for
/// both RTSP clients. Only the archive writer needs a byte budget.
pub trait Delivery: Send + Sync {
    fn send(&self, event: Event) -> impl Future<Output = Result<(), ()>> + Send;
    fn closed(&self) -> impl Future<Output = ()> + Send;
}

impl Delivery for mpsc::Sender<Event> {
    async fn send(&self, event: Event) -> Result<(), ()> {
        self.send(event).await.map_err(|_| ())
    }

    async fn closed(&self) {
        self.closed().await
    }
}

#[derive(Clone, Copy)]
enum Phase {
    Describe,
    Setup,
    Play,
    Rtp,
}

// Retina only exposes the text of the underlying connect error. The DSM
// binary links musl, whose messages differ from glibc's for the same errno.
// Keep both RTSP clients on the same fixed set of public diagnostics.
pub(crate) fn connect_reason(cause: &str) -> &'static str {
    let message = cause.split_once(" (os error ").map_or(cause, |(s, _)| s);
    match message {
        "Connection refused" => "tcp_refused",
        "No route to host" | "Host is unreachable" | "Host is down" => "tcp_unreachable",
        "Network is unreachable" | "Network unreachable" | "Network is down" => "tcp_network",
        "Connection timed out" | "Operation timed out" => "tcp_timeout",
        "Permission denied" | "Operation not permitted" => "tcp_denied",
        _ if cause.starts_with("failed to lookup address") => "dns",
        _ => "tcp_connect",
    }
}

impl Phase {
    // Retina exposes RTSP status codes, but its transport errors are opaque.
    // Match known prefixes locally. Never return the peer's text or address.
    fn classify(self, error: retina::Error) -> &'static str {
        if let Some(status) = error.status_code() {
            return self.status(status);
        }
        let text = error.to_string();
        if let Some(cause) = text.strip_prefix("Unable to connect to RTSP server: ") {
            return connect_reason(cause);
        }
        if text.starts_with("wrong ssrc") {
            return "rtp_ssrc";
        }
        if text.starts_with("Out-of-order packet") {
            return "rtp_sequence";
        }
        if text.starts_with("corrupt RTP header") {
            return "rtp_header";
        }
        if text.starts_with("Received interleaved data on unassigned") {
            return "rtp_channel";
        }
        if text.starts_with("Error writing to RTSP peer") {
            return "tcp_write";
        }
        if text.starts_with("Error reading from RTSP peer") {
            return match self {
                Self::Describe => "describe_read",
                Self::Setup => "setup_read",
                Self::Play => "play_read",
                Self::Rtp => "rtp_read",
            };
        }
        match self {
            Self::Describe => "describe_invalid",
            Self::Setup => "setup_invalid",
            Self::Play => "play_invalid",
            Self::Rtp => "rtp_invalid",
        }
    }

    fn status(self, status: u16) -> &'static str {
        // Keep the entire diagnostic vocabulary compile-time constant.
        macro_rules! code {
            ($suffix:literal) => {
                match self {
                    Self::Describe => concat!("describe_", $suffix),
                    Self::Setup => concat!("setup_", $suffix),
                    Self::Play => concat!("play_", $suffix),
                    Self::Rtp => concat!("rtp_", $suffix),
                }
            };
        }
        match status {
            401 | 403 => "auth",
            200..=299 => match self {
                Self::Describe => "describe_sdp",
                Self::Setup => "setup_transport",
                Self::Play => "play_invalid",
                Self::Rtp => "rtp_invalid",
            },
            300..=399 => code!("redirect"),
            400 => code!("400"),
            404 => code!("404"),
            405 => code!("405"),
            408 => code!("408"),
            429 => code!("429"),
            451 => code!("451"),
            453 => code!("453"),
            454 => code!("454"),
            455 => code!("455"),
            457 => code!("457"),
            459 => code!("459"),
            460 => code!("460"),
            461 => code!("461"),
            500 => code!("500"),
            501 => code!("501"),
            502 => code!("502"),
            503 => code!("503"),
            504 => code!("504"),
            551 => code!("551"),
            _ => code!("rejected"),
        }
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
    // One deadline for the entire handshake. DESCRIBE includes the TCP dial.
    let deadline = Instant::now() + IDLE;
    let mut session = timeout_at(deadline, Session::describe(endpoint(input)?, options))
        .await
        .map_err(|_| "describe_timeout")?
        .map_err(|e| Phase::Describe.classify(e))?;
    let mut unsupported = "no_video";
    let index = session
        .streams()
        .iter()
        .position(|stream| {
            if stream.media() != "video" {
                return false;
            }
            unsupported = match stream.encoding_name() {
                "h264" if stream.clock_rate_hz() == CLOCK => return true,
                "h264" => "h264_clock",
                "h265" if cfg!(feature = "hevc") && stream.clock_rate_hz() == CLOCK => return true,
                "h265" if cfg!(feature = "hevc") => "h265_clock",
                "h265" | "hevc" | "h.265" | "h265+" => "codec_h265",
                "jpeg" | "mjpeg" => "codec_mjpeg",
                _ => "codec_unsupported",
            };
            false
        })
        .ok_or(unsupported)?;
    let hevc = session.streams()[index].encoding_name() == "h265";
    let setup = SetupOptions::default()
        .transport(Transport::Tcp(Default::default()))
        .frame_format(FrameFormat::MP4);
    timeout_at(deadline, session.setup(index, setup))
        .await
        .map_err(|_| "setup_timeout")?
        .map_err(|e| Phase::Setup.classify(e))?;
    // Some cameras advertise a stale sequence in RTP-Info. Establish the
    // initial sequence from the first packet, then enforce all subsequent gaps.
    let play = PlayOptions::default().initial_seq(InitialSequenceNumberPolicy::Ignore);
    let playing = timeout_at(deadline, session.play(play))
        .await
        .map_err(|_| "play_timeout")?
        .map_err(|e| Phase::Play.classify(e))?;
    let reason = if hevc { "h265_fmtp" } else { "h264_fmtp" };
    Ok((playing.demuxed().map_err(|_| reason)?, index))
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
            reason: "rtp_timeout",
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
    tx: &impl Delivery,
    received: &mut bool,
) -> Result<(), &'static str> {
    let (mut stream, index) = connect(input).await?;
    let hevc = stream.streams()[index].encoding_name() == "h265";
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
            .ok_or("rtp_eof")?
            .map_err(|e| Phase::Rtp.classify(e))?;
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
            if watchdog.reason == "rtp_timeout" || watchdog.reason == "stalled" {
                watchdog.reason = "waiting_key";
            }
            continue;
        }
        let Some(ParametersRef::Video(params)) = stream.streams()[index].parameters() else {
            watchdog.reason = "missing_parameters";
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
            if hevc && !is_hevc(params.extra_data()) {
                return Err("h265_fmtp");
            }
            avcc = Bytes::copy_from_slice(params.extra_data());
            need_key = false;
        }
        let (width, height) = params.pixel_dimensions();
        if avcc.is_empty() {
            return Err("missing_parameters");
        }
        if width == 0 || height == 0 {
            return Err("dimensions");
        }
        if video.data().len() > 8 * 1024 * 1024 {
            return Err("frame_size");
        }
        let frame = Frame {
            data: Bytes::from(video.into_data()),
            avcc: avcc.clone(),
            width: width.try_into().map_err(|_| "dimensions")?,
            height: height.try_into().map_err(|_| "dimensions")?,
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

async fn supervise(input: Input, tx: &impl Delivery, mut wake: watch::Receiver<u64>) {
    let mut attempt = 0;
    let mut previous = None;
    let mut compatibility = false;
    loop {
        wake.borrow_and_update();
        let mut received = false;
        let outcome = if compatibility {
            crate::compat::receive(&input, tx, &mut received).await
        } else {
            receive(&input, tx, &mut received).await
        };
        let Err(reason) = outcome else {
            return;
        };
        if received {
            attempt = 0;
            previous = None;
        }
        // Change parser on a subsequent retry, never open parallel sessions.
        // Leave authorization and ordinary TCP reachability to the primary client.
        if !received
            && (compatibility || previous == Some(reason))
            && input.username.is_empty()
            && input.password.is_empty()
            && (compatibility
                || (cfg!(feature = "hevc") && reason == "codec_h265")
                || matches!(
                    reason,
                    "describe_sdp"
                        | "describe_invalid"
                        | "describe_read"
                        | "setup_invalid"
                        | "setup_transport"
                        | "setup_404"
                        | "play_invalid"
                        | "rtp_invalid"
                        | "rtp_header"
                        | "rtp_ssrc"
                        | "rtp_sequence"
                        | "rtp_channel"
                        | "rtp_read"
                        | "rtp_eof"
                        | "rtp_timeout"
                        | "waiting_key"
                        | "missing_parameters"
                        | "h264_fmtp"
                        | "h265_fmtp"
                        | "no_video"
                        | "loss"
                ))
        {
            compatibility = !compatibility;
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
    tx: impl Delivery,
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
