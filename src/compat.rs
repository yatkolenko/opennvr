//! Narrow RTSP/1.0 compatibility path for anonymous H.264/H.265 cameras with
//! nonstandard SDP or response headers. One TCP connection, no redirects,
//! authentication, additional sessions, logging or retry loop here.
use crate::source::{Event, Frame, Input};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use bytes::Bytes;
use h264_reader::{
    nal::sps::SeqParameterSet,
    rbsp::{self, BitReader},
};
use std::time::Duration;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::{Instant, timeout, timeout_at},
};
use url::Url;

type Result<T> = std::result::Result<T, &'static str>;
const LIMIT: usize = 8 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(10);
const HEAD: usize = 16 * 1024;
const SDP: usize = 256 * 1024;

fn anonymous(url: &Url) -> bool {
    url.scheme() == "rtsp"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && !url.query_pairs().any(|(key, _)| {
            matches!(
                key.to_ascii_lowercase().as_str(),
                "user" | "username" | "password" | "passwd" | "pwd" | "auth" | "token"
            )
        })
}

// Some devices advertise an unroutable address in Content-Base or control.
// Only use its track path on the original connection.
fn control(base: &Url, value: &str) -> Result<Url> {
    if value.is_empty() || value == "*" {
        return Ok(base.clone());
    }
    let mut url = base.clone();
    if let Ok(absolute) = Url::parse(value) {
        if !anonymous(&absolute) {
            return Err("invalid");
        }
        url.set_path(absolute.path());
        url.set_query(absolute.query());
    } else {
        let (path, query) = value
            .split_once('?')
            .map_or((value, None), |(p, q)| (p, Some(q)));
        if path.starts_with('/') {
            url.set_path(path)
        } else {
            url.set_path(&format!("{}/{}", base.path().trim_end_matches('/'), path))
        }
        url.set_query(query);
    }
    if !anonymous(&url) {
        return Err("invalid");
    }
    Ok(url)
}

struct Track {
    payload: u8,
    control: String,
    video: Video,
}

fn track(body: &[u8]) -> Result<Track> {
    // Missing origin, timing, media port and Content-Type are tolerated.
    let text = String::from_utf8_lossy(body);
    let mut fallback = "no_video";
    let mut lines = text.lines().map(str::trim).peekable();
    while let Some(line) = lines.next() {
        let Some(media) = line.strip_prefix("m=video") else {
            continue;
        };
        let default = media
            .split_ascii_whitespace()
            .nth(2)
            .and_then(|s| s.parse::<u8>().ok());
        let mut payload = None;
        let mut has_map = false;
        let mut control = String::new();
        let mut fmtps = Vec::new();
        while let Some(item) = lines.next_if(|item| !item.starts_with("m=")) {
            if let Some(value) = item.strip_prefix("a=control:") {
                control = value.trim().into();
            }
            if let Some(value) = item.strip_prefix("a=rtpmap:") {
                let mut words = value.split_ascii_whitespace();
                let pt = words.next().and_then(|s| s.parse::<u8>().ok());
                let mut format = words.next().unwrap_or("").split('/');
                let name = format.next().unwrap_or("");
                let clock = format.next().unwrap_or("90000");
                has_map = true;
                match name.to_ascii_lowercase().as_str() {
                    "h264" | "h.264" => payload = pt.map(|p| (p, false)),
                    "h265" | "h.265" | "hevc" | "h265+" if cfg!(feature = "hevc") => {
                        if clock == "90000" {
                            payload = pt.map(|p| (p, true));
                        } else {
                            fallback = "h265_clock";
                        }
                    }
                    "h265" | "h.265" | "hevc" | "h265+" => fallback = "codec_h265",
                    _ => fallback = "codec_unsupported",
                }
            }
            if let Some(value) = item.strip_prefix("a=fmtp:") {
                fmtps.push(value.trim());
            }
        }
        let Some((pt, hevc)) = payload
            .or(default
                .filter(|&pt| !has_map && pt >= 96)
                .map(|p| (p, false)))
            .filter(|&(pt, _)| pt <= 127)
        else {
            continue;
        };
        let mut video = Video {
            hevc,
            ..Video::default()
        };
        for attr in fmtps {
            let Some((id, params)) = attr.split_once(char::is_whitespace) else {
                continue;
            };
            if id.parse::<u8>().ok() != Some(pt) {
                continue;
            }
            for p in params.split(';') {
                let Some((name, data)) = p.split_once('=') else {
                    continue;
                };
                let name = name.trim().to_ascii_lowercase();
                if hevc && name == "sprop-max-don-diff" && data.trim() != "0" {
                    return Err("compat_payload");
                }
                if name != "sprop-parameter-sets"
                    && !(hevc && matches!(name.as_str(), "sprop-vps" | "sprop-sps" | "sprop-pps"))
                {
                    continue;
                }
                for enc in data.split(',').map(str::trim) {
                    if let Ok(nal) = STANDARD
                        .decode(enc)
                        .or_else(|_| STANDARD_NO_PAD.decode(enc))
                        && let Some(&head) = nal.first()
                        && if hevc {
                            matches!(head >> 1, 32..=34)
                        } else {
                            matches!(head & 31, 7 | 8)
                        }
                    {
                        let _ = video.nal(&nal);
                    }
                }
            }
        }
        return Ok(Track {
            payload: pt,
            control,
            video,
        });
    }
    Err(fallback)
}

struct Wire {
    io: BufReader<TcpStream>,
    cseq: u32,
    session: String,
    keepalive: Duration,
    channel: u8,
}

enum Message {
    Reply(String, Vec<u8>),
    Data(u8, Vec<u8>),
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .find_map(|(k, v)| k.trim().eq_ignore_ascii_case(name).then(|| v.trim()))
}

impl Wire {
    async fn request(&mut self, method: &str, url: &Url) -> Result<()> {
        self.cseq = self.cseq.wrapping_add(1);
        let extra = match method {
            "DESCRIBE" => "Accept: application/sdp\r\n",
            "SETUP" => "Transport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n",
            _ => "",
        };
        let request = format!(
            "{method} {url} RTSP/1.0\r\nCSeq: {}\r\nUser-Agent: OpenNVR\r\n{extra}{}\r\n",
            self.cseq, self.session
        );
        self.io
            .get_mut()
            .write_all(request.as_bytes())
            .await
            .map_err(|_| "tcp_write")
    }

    async fn read(&mut self, describe: bool) -> Result<Message> {
        let mut head = Vec::new();
        loop {
            let first = self.io.read_u8().await.map_err(|_| "compat_read")?;
            if first == b'$' {
                let channel = self.io.read_u8().await.map_err(|_| "compat_read")?;
                let size = self.io.read_u16().await.map_err(|_| "compat_read")?;
                let mut packet = vec![0; usize::from(size)];
                self.io
                    .read_exact(&mut packet)
                    .await
                    .map_err(|_| "compat_read")?;
                return Ok(Message::Data(channel, packet));
            }
            if !matches!(first, b'\r' | b'\n') {
                head.push(first);
                break;
            }
        }
        loop {
            let before = head.len();
            let n = (&mut self.io)
                .take((HEAD - before) as u64)
                .read_until(b'\n', &mut head)
                .await
                .map_err(|_| "compat_read")?;
            if n == 0 || head.len() >= HEAD {
                return Err("compat_headers");
            }
            if matches!(&head[before..], b"\r\n" | b"\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let mut words = head.split_ascii_whitespace();
        if !words
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("RTSP/1.0"))
        {
            return Err("compat_headers");
        }
        let status = words
            .next()
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or("compat_headers")?;
        match status {
            401 | 403 => return Err("auth"),
            404 => return Err("compat_404"),
            453 => return Err("compat_453"),
            461 => return Err("compat_461"),
            200..=299 => {}
            _ => return Err("compat_rejected"),
        }
        let mut body = Vec::new();
        if let Some(length) = header(&head, "Content-Length") {
            let n = length
                .parse::<usize>()
                .ok()
                .filter(|n| *n <= SDP)
                .ok_or("compat_length")?;
            body.resize(n, 0);
            self.io
                .read_exact(&mut body)
                .await
                .map_err(|_| "compat_read")?;
        } else if describe {
            // A few encoders omit the length. Nothing else has been requested
            // yet, so collect until the response goes quiet, with a hard cap.
            let mut chunk = [0; 4096];
            while let Ok(result) =
                timeout(Duration::from_millis(200), self.io.read(&mut chunk)).await
            {
                let n = result.map_err(|_| "compat_read")?;
                if n == 0 {
                    break;
                }
                if body.len() + n > SDP {
                    return Err("compat_length");
                }
                body.extend_from_slice(&chunk[..n]);
            }
        }
        Ok(Message::Reply(head, body))
    }

    async fn exchange(&mut self, method: &str, url: &Url) -> Result<(String, Vec<u8>)> {
        self.request(method, url).await?;
        loop {
            if let Message::Reply(head, body) = self.read(method == "DESCRIBE").await? {
                return Ok((head, body));
            }
        }
    }

    async fn open(url: &Url) -> Result<(Self, Track, Url)> {
        let io = TcpStream::connect((url.host_str().ok_or("invalid")?, url.port().unwrap_or(554)))
            .await
            .map_err(|e| crate::source::connect_reason(&e.to_string()))?;
        let mut wire = Self {
            io: BufReader::new(io),
            session: String::new(),
            cseq: 0,
            keepalive: Duration::from_secs(20),
            channel: 0,
        };
        let (head, body) = wire.exchange("DESCRIBE", url).await?;
        let track = track(&body)?;
        let base = control(url, header(&head, "Content-Base").unwrap_or(""))?;
        let setup = control(&base, &track.control)?;
        let (head, _) = wire.exchange("SETUP", &setup).await?;
        if let Some(info) = header(&head, "Session") {
            let mut fields = info.split(';').map(str::trim);
            let session = fields.next().unwrap_or("");
            if session.len() > 256 || !session.bytes().all(|b| b.is_ascii_graphic()) {
                return Err("compat_session");
            }
            if !session.is_empty() {
                wire.session = format!("Session: {session}\r\n");
            }
            for param in fields {
                if let Some((_, seconds)) = param
                    .split_once('=')
                    .filter(|(k, _)| k.eq_ignore_ascii_case("timeout"))
                    && let Ok(n) = seconds.parse::<u64>()
                {
                    wire.keepalive = Duration::from_secs((n / 2).clamp(1, 20));
                }
            }
        }
        if let Some(transport) = header(&head, "Transport") {
            for part in transport.split(';') {
                if let Some((_, value)) = part
                    .trim()
                    .split_once('=')
                    .filter(|(k, _)| k.trim().eq_ignore_ascii_case("interleaved"))
                {
                    wire.channel = value
                        .split('-')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .parse()
                        .map_err(|_| "compat_channel")?;
                }
            }
        }
        let (head, _) = wire.exchange("PLAY", &base).await?;
        if let Some(info) = header(&head, "Session")
            && !wire.session.is_empty()
            && !wire.session.starts_with(&format!(
                "Session: {}\r\n",
                info.split(';').next().unwrap_or("").trim()
            ))
        {
            return Err("compat_session");
        }
        Ok((wire, track, base))
    }
}

#[derive(Default)]
struct Video {
    hevc: bool,
    vps: Vec<u8>,
    sps: Vec<u8>,
    pps: Vec<u8>,
    avcc: Bytes,
    dimensions: (u16, u16),
    sample: Vec<u8>,
    fragment: Vec<u8>,
    key: bool,
    picture: bool,
    started: bool,
    sequence: Option<u16>,
    ssrc: Option<u32>,
    timestamp: Option<u32>,
    previous: Option<u32>,
    pts: i64,
    high: Option<i64>,
    frozen: bool,
}

impl Video {
    fn missing_parameters(&self) -> bool {
        self.sps.is_empty() || self.pps.is_empty() || self.hevc && self.vps.is_empty()
    }

    fn nal(&mut self, nal: &[u8]) -> Result<()> {
        let head = *nal.first().ok_or("compat_nal")?;
        if head & 128 != 0 || nal.len() < 2 || self.hevc && (nal.len() < 3 || nal[1] & 7 == 0) {
            return Err("compat_nal");
        }
        let kind = if self.hevc { head >> 1 } else { head & 31 };
        match (self.hevc, kind) {
            (false, 7 | 8) | (true, 32..=34) => {
                if nal.len() > u16::MAX as usize {
                    return Err("compat_nal");
                }
                let target = match kind {
                    32 => &mut self.vps,
                    7 | 33 => &mut self.sps,
                    _ => &mut self.pps,
                };
                if target.as_slice() != nal {
                    *target = nal.to_vec();
                    self.avcc = Bytes::new();
                    self.started = false;
                }
            }
            (false, 1..=6) | (true, 0..=31 | 39 | 40) => {
                if self.sample.len() + 4 + nal.len() > LIMIT {
                    return Err("frame_size");
                }
                self.picture |= if self.hevc { kind <= 31 } else { kind <= 5 };
                self.key |= if self.hevc {
                    (16..=21).contains(&kind)
                } else {
                    kind == 5
                };
                self.sample
                    .extend_from_slice(&(nal.len() as u32).to_be_bytes());
                self.sample.extend_from_slice(nal);
            }
            (false, 9..=23) | (true, 35..=38 | 41..=47) => {}
            _ => return Err("compat_nal"),
        }
        Ok(())
    }

    fn config(&mut self) -> Result<()> {
        if self.hevc {
            // Reuse Retina's SPS/PPS validation, crop calculation and hvcC
            // generator also when parameter sets arrived only in-band.
            use retina::codec::{Depacketizer, ParametersRef};
            let fmtp = format!(
                "sprop-vps={};sprop-sps={};sprop-pps={}",
                STANDARD.encode(&self.vps),
                STANDARD.encode(&self.sps),
                STANDARD.encode(&self.pps),
            );
            let decoder = Depacketizer::new("video", "h265", 90_000, None, Some(&fmtp))
                .map_err(|_| "h265_fmtp")?;
            let Some(ParametersRef::Video(params)) = decoder.parameters() else {
                return Err("h265_fmtp");
            };
            if !crate::source::is_hevc(params.extra_data()) {
                return Err("h265_fmtp");
            }
            let (w, h) = params.pixel_dimensions();
            if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) || w * h > 16_777_216 {
                return Err("dimensions");
            }
            self.dimensions = (w as u16, h as u16);
            self.avcc = Bytes::copy_from_slice(params.extra_data());
            return Ok(());
        }
        if self.sps.len() < 4 || self.pps.len() < 2 {
            return Err("missing_parameters");
        }
        let rbsp = rbsp::decode_nal(&self.sps).map_err(|_| "compat_sps")?;
        let sps =
            SeqParameterSet::from_bits(BitReader::new(&rbsp[..])).map_err(|_| "compat_sps")?;
        let (w, h) = sps.pixel_dimensions().map_err(|_| "dimensions")?;
        if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) || w * h > 16_777_216 {
            return Err("dimensions");
        }
        self.dimensions = (w as u16, h as u16);
        let mut bytes = vec![1, self.sps[1], self.sps[2], self.sps[3], 255, 225];
        bytes.extend_from_slice(&(self.sps.len() as u16).to_be_bytes());
        bytes.extend_from_slice(&self.sps);
        bytes.push(1);
        bytes.extend_from_slice(&(self.pps.len() as u16).to_be_bytes());
        bytes.extend_from_slice(&self.pps);
        self.avcc = bytes.into();
        Ok(())
    }

    fn finish(&mut self) -> Result<Option<Frame>> {
        let key = std::mem::take(&mut self.key);
        if !std::mem::take(&mut self.picture) || !key && !self.started {
            self.sample.clear();
            return Ok(None);
        }
        if self.avcc.is_empty() {
            if self.missing_parameters() {
                self.sample.clear();
                return Ok(None);
            }
            self.config()?;
        }
        let stamp = self.timestamp.ok_or("compat_rtp")?;
        if let Some(prev) = self.previous {
            let delta = i64::from(stamp.wrapping_sub(prev) as i32);
            if delta == 0 {
                self.sample.clear();
                self.frozen = true;
                self.started = false;
                return Ok(None);
            }
            if delta.abs() > 180_000 {
                return Err("discontinuity");
            }
            self.pts += delta;
        }
        self.previous = Some(stamp);
        self.started = true;
        self.frozen = self.high.is_some_and(|p| self.pts <= p);
        if !self.frozen {
            self.high = Some(self.pts);
        }
        Ok(Some(Frame {
            data: std::mem::take(&mut self.sample).into(),
            avcc: self.avcc.clone(),
            width: self.dimensions.0,
            height: self.dimensions.1,
            key,
            pts: self.pts,
        }))
    }

    fn payload(&mut self, data: &[u8]) -> Result<()> {
        let first = *data.first().ok_or("compat_rtp")?;
        // RFC 6184 FU-A and RFC 7798 FU have the same start/end flags,
        // with different NAL headers. HEVC interleaving with DONL is excluded
        // at SDP negotiation so both aggregation formats use plain lengths.
        let (kind, header_size, fu, ap) = if self.hevc {
            if data.len() < 3 || data[1] & 7 == 0 {
                return Err("compat_payload");
            }
            (first >> 1, 2, 49, 48)
        } else {
            (first & 31, 1, 28, 24)
        };
        if first & 128 != 0 || kind != fu && !self.fragment.is_empty() {
            return Err("compat_fu");
        }
        match kind {
            k if k < ap => self.nal(data),
            k if k == ap => {
                let mut rest = &data[header_size..];
                while !rest.is_empty() {
                    let (len, body) = rest.split_at_checked(2).ok_or("compat_stap")?;
                    let n = usize::from(u16::from_be_bytes([len[0], len[1]]));
                    let (nal, next) = body.split_at_checked(n).ok_or("compat_stap")?;
                    self.nal(nal)?;
                    rest = next;
                }
                Ok(())
            }
            k if k == fu && data.len() > header_size + 1 => {
                let flags = data[header_size];
                let start = flags & 128 != 0;
                let end = flags & 64 != 0;
                let kind = flags & if self.hevc { 63 } else { 31 };
                let header = if self.hevc {
                    [(first & 1) | (kind << 1), data[1]]
                } else {
                    [(first & 0xe0) | kind, 0]
                };
                let header = &header[..header_size];
                if start && end || kind >= ap || !self.hevc && kind == 0 {
                    return Err("compat_fu");
                }
                if start {
                    if !self.fragment.is_empty() {
                        return Err("compat_fu");
                    }
                    self.fragment.extend_from_slice(header);
                } else if self.fragment.is_empty() && !self.started {
                    // A join may land in the middle of a fragmented NAL.
                    return Ok(());
                } else if !self.fragment.starts_with(header) {
                    return Err("compat_fu");
                }
                if self.fragment.len() + self.sample.len() + data.len() > LIMIT {
                    return Err("frame_size");
                }
                self.fragment.extend_from_slice(&data[header_size + 1..]);
                if end {
                    let nal = std::mem::take(&mut self.fragment);
                    self.nal(&nal)?;
                }
                Ok(())
            }
            _ => Err("compat_payload"),
        }
    }

    // Consume a complete interleaved RTP packet. Some senders omit the marker
    // bit. In that case the timestamp change closes the previous picture.
    fn packet(&mut self, data: &[u8], pt: u8) -> Result<[Option<Frame>; 2]> {
        if data.len() < 12 || data[0] >> 6 != 2 {
            return Err("compat_rtp");
        }
        if data[1] & 127 != pt {
            return Ok([None, None]);
        }
        let seq = u16::from_be_bytes([data[2], data[3]]);
        let stamp = u32::from_be_bytes(data[4..8].try_into().unwrap());
        let ssrc = u32::from_be_bytes(data[8..12].try_into().unwrap());
        if self.ssrc.replace(ssrc).is_some_and(|old| old != ssrc) {
            return Err("rtp_ssrc");
        }
        if let Some(prev) = self.sequence.replace(seq) {
            if prev == seq {
                return Ok([None, None]);
            }
            if prev.wrapping_add(1) != seq {
                return Err("loss");
            }
        }
        let mut start = 12 + 4 * usize::from(data[0] & 15);
        if data[0] & 16 != 0 {
            let ext = data.get(start + 2..start + 4).ok_or("compat_rtp")?;
            start += 4 + 4 * usize::from(u16::from_be_bytes([ext[0], ext[1]]));
        }
        let mut end = data.len();
        if data[0] & 32 != 0 {
            let padding = usize::from(data[end - 1]);
            if padding == 0 || padding >= end {
                return Err("compat_rtp");
            }
            end -= padding;
        }
        let body = data.get(start..end).ok_or("compat_rtp")?;
        let mut frames = [None, None];
        if self.timestamp.is_some_and(|t| t != stamp) {
            if !self.fragment.is_empty() {
                return Err("compat_fu");
            }
            frames[0] = self.finish()?;
        }
        self.timestamp = Some(stamp);
        self.payload(body)?;
        if data[1] & 128 != 0 && self.fragment.is_empty() && self.picture {
            frames[1] = self.finish()?;
        }
        Ok(frames)
    }
}

pub async fn receive(
    input: &Input,
    tx: &impl crate::source::Delivery,
    received: &mut bool,
) -> Result<()> {
    let url = Url::parse(&input.url).map_err(|_| "invalid")?;
    if !input.username.is_empty() || !input.password.is_empty() || !anonymous(&url) {
        return Err("invalid");
    }
    let (mut wire, mut track, base) = timeout(IDLE, Wire::open(&url))
        .await
        .map_err(|_| "compat_timeout")??;
    let mut next_keepalive = Instant::now() + wire.keepalive;
    let mut deadline = Instant::now() + IDLE;
    let mut reason = "rtp_timeout";
    loop {
        if Instant::now() >= deadline {
            return Err(reason);
        }
        if Instant::now() >= next_keepalive {
            timeout_at(deadline, wire.request("OPTIONS", &base))
                .await
                .map_err(|_| reason)??;
            next_keepalive = Instant::now() + wire.keepalive;
        }
        let Message::Data(channel, data) = timeout_at(deadline, wire.read(false))
            .await
            .map_err(|_| reason)??
        else {
            continue;
        };
        if channel != wire.channel {
            continue;
        }
        let old = track.video.high;
        let frames = track.video.packet(&data, track.payload)?;
        if track.video.high != old {
            deadline = Instant::now() + IDLE;
        }
        reason = if track.video.frozen {
            "frozen"
        } else if track.video.started {
            "stalled"
        } else if track.video.missing_parameters() {
            "missing_parameters"
        } else {
            "waiting_key"
        };
        for frame in frames.into_iter().flatten() {
            timeout_at(deadline, tx.send(Event::Frame(frame)))
                .await
                .map_err(|_| "backpressure")?
                .map_err(|_| "closed")?;
            *received = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{net::TcpListener, sync::mpsc};

    const SPS: &str = "Z0LAC9oFB+hAAAADAEAAAAUjxQqo";
    const PPS: &str = "aM4PyA==";
    fn rtsp(port: u16) -> Input {
        Input {
            url: format!("rtsp://127.0.0.1:{port}/stream"),
            username: String::new(),
            password: String::new(),
        }
    }

    fn packet(seq: u16, stamp: u32, marker: bool, body: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0x80, 96 | if marker { 128 } else { 0 }];
        bytes.extend_from_slice(&seq.to_be_bytes());
        bytes.extend_from_slice(&stamp.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(body);
        bytes
    }

    #[test]
    fn in_band_parameter_sets_and_fu_a_survive_sequence_and_clock_wrap() {
        let mut v = Video::default();
        let mut stap = vec![24];
        for set in [SPS, PPS] {
            let bytes = STANDARD.decode(set).unwrap();
            stap.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
            stap.extend_from_slice(&bytes);
        }
        let tick = u32::MAX - 4499;
        let mut feed = |seq, t, m, p: &[u8]| v.packet(&packet(seq, t, m, p), 96);
        assert!(feed(65534, tick, false, &stap).unwrap()[1].is_none());
        assert!(feed(65535, tick, false, &[0x7c, 0x85, 0x88, 0x84]).unwrap()[1].is_none());
        let frame = feed(0, tick, true, &[0x7c, 0x45, 0x3a]).unwrap()[1]
            .take()
            .unwrap();
        assert_eq!((frame.width, frame.height, frame.pts), (320, 240, 0));
        assert!(frame.key);
        assert_eq!(&frame.data[..], &[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x3a]);
        assert_eq!(
            feed(1, 4500, true, &[0x41, 0x80]).unwrap()[1]
                .as_ref()
                .unwrap()
                .pts,
            9000
        );
        assert!(feed(1, 4500, true, &[0x41, 0x80]).unwrap()[1].is_none());
        assert_eq!(feed(3, 13500, true, &[0x41, 0x80]).err(), Some("loss"));
    }

    #[test]
    #[cfg(feature = "hevc")]
    fn hevc_in_band_and_sdp_parameters_match_with_fragmented_idr() {
        let sets = [
            "QAEMAf//AWAAAAMAkAAAAwAAAwA8ugJA",
            "QgEBAWAAAAMAkAAAAwAAAwA8oAoIDxZbpKTC4BAAAAMAEAAAAwCggA==",
            "RAHAcYES",
        ];
        let mut ap = vec![48 << 1, 1];
        for set in sets {
            let bytes = STANDARD.decode(set).unwrap();
            ap.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
            ap.extend(bytes);
        }
        let mut config = None;
        for in_band in [true, false] {
            let mut sdp = "m=video 0 RTP/AVP 96\na=rtpmap:96 HEVC/90000\n".to_string();
            if !in_band {
                sdp.push_str(&format!(
                    "a=fmtp:96 sprop-vps={};sprop-sps={};sprop-pps={}\n",
                    sets[0], sets[1], sets[2]
                ));
            }
            let mut v = track(sdp.as_bytes()).unwrap().video;
            if in_band {
                v.payload(&ap).unwrap();
            }
            assert!(!v.missing_parameters());
            let mut feed = |seq, m, p: &[u8]| v.packet(&packet(seq, 1, m, p), 96);
            assert!(feed(7, false, &[98, 1, 0x94, 0xad]).unwrap()[1].is_none());
            let frame = feed(8, true, &[98, 1, 0x54, 0xe0]).unwrap()[1]
                .take()
                .unwrap();
            assert_eq!((frame.width, frame.height), (320, 240));
            assert!(frame.key && crate::source::is_hevc(&frame.avcc));
            assert_eq!(&frame.data[..], &[0, 0, 0, 4, 0x28, 1, 0xad, 0xe0]);
            assert_eq!(config.get_or_insert(frame.avcc.clone()), &frame.avcc);
            assert_eq!(v.payload(&[96, 1, 0, 10, 0]), Err("compat_stap"));
            assert_eq!(v.payload(&[98, 1, 0xd4, 1]), Err("compat_fu"));
            assert_eq!(v.payload(&[98, 0, 0x94, 1]), Err("compat_payload"));
        }
    }

    #[test]
    fn malformed_lengths_and_foreign_streams_are_rejected() {
        let mut v = Video::default();
        assert_eq!(v.payload(&[24, 0, 9, 7]), Err("compat_stap"));
        assert_eq!(v.payload(&[0x7c, 0xc5, 0x42]), Err("compat_fu"));
        assert_eq!(v.packet(&[0; 11], 96).err(), Some("compat_rtp"));
        let h265 = track(b"m=video 0 RTP/AVP 96\na=rtpmap:96 H265/90000");
        if cfg!(feature = "hevc") {
            assert!(h265.unwrap().video.hevc);
        } else {
            assert_eq!(h265.err(), Some("codec_h265"));
        }
        let base = Url::parse(&rtsp(8554).url).unwrap();
        assert_eq!(
            control(&base, "trackID=1").unwrap().path(),
            "/stream/trackID=1"
        );
        assert_eq!(control(&base, "").unwrap(), base);
    }

    #[tokio::test]
    async fn private_inputs_never_reach_the_wire() {
        let mut input = rtsp(8554);
        let (tx, _rx) = mpsc::channel(1);
        let mut received = false;
        input.username = "demo".into();
        assert_eq!(receive(&input, &tx, &mut received).await, Err("invalid"));
        input.username.clear();
        input.password = "demo".into();
        assert_eq!(receive(&input, &tx, &mut received).await, Err("invalid"));
        input.password.clear();
        input.url = input.url.replacen("//", "//demo@", 1);
        assert_eq!(receive(&input, &tx, &mut received).await, Err("invalid"));
    }

    #[tokio::test]
    async fn nonstandard_handshake_and_negotiated_video_channel() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let input = rtsp(listener.local_addr().unwrap().port());
        let (tx, mut rx) = mpsc::channel(2);
        let source = tokio::spawn(async move {
            let mut received = false;
            receive(&input, &tx, &mut received).await
        });
        let (client, _) = listener.accept().await.unwrap();
        let mut io = BufReader::new(client);
        let sdp = format!(
            "m=video 0 RTP/AVP 96\na=rtpmap:96 H264/90000\na=fmtp:96 sprop-parameter-sets={SPS},{PPS}\na=control:trackID=1\n"
        );
        for (method,reply) in [
            ("DESCRIBE",format!("RTSP/1.0 200 OK\n\n{sdp}")),
            ("SETUP","RTSP/1.0 200 OK\nSession: test;timeout=30\nTransport: RTP/AVP/TCP;interleaved=2-3\n\n".into()),
            ("PLAY","RTSP/1.0 200 OK\nRTP-Info: unknown;seq=5888\n\n".into())
        ]{
            let mut line=String::new();
            io.read_line(&mut line).await.unwrap();
            assert!(line.starts_with(method));
            if method=="SETUP" {assert!(line.contains("/stream/trackID=1 "));}
            loop {
                line.clear();
                assert_ne!(io.read_line(&mut line).await.unwrap(),0);
                if line.trim().is_empty(){break}
            }
            io.get_mut().write_all(reply.as_bytes()).await.unwrap();
        }
        let data = packet(7, 9000, true, &[0x65, 0x88, 0x84, 0x3a]);
        io.get_mut()
            .write_all(&[36, 2, 0, data.len() as u8])
            .await
            .unwrap();
        io.get_mut().write_all(&data).await.unwrap();
        let Some(Event::Frame(first)) = timeout(Duration::from_secs(2), rx.recv()).await.unwrap()
        else {
            panic!("missing synthetic frame")
        };
        assert_eq!((first.width, first.height), (320, 240));
        drop(io);
        assert_eq!(source.await.unwrap(), Err("compat_read"));
    }

    #[tokio::test]
    #[ignore = "requires python3 and ffmpeg with libx264"]
    async fn synthetic_stream_decodes() {
        use std::{
            io::{BufRead, BufReader as Reader},
            process::{Command, Stdio},
        };
        let mut fixture = Command::new("python3")
            .args(["tests/rtsp_fixture.py", "--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        Reader::new(fixture.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let input = rtsp(line.trim().parse().unwrap());
        let (tx, mut rx) = mpsc::channel(8);
        let source = tokio::spawn(async move {
            let mut received = false;
            receive(&input, &tx, &mut received).await
        });
        let mut detector = crate::motion::Detector::new(&[], 100).unwrap();
        let output = timeout(Duration::from_secs(5), async {
            let mut decoded = 0;
            for _ in 0..12 {
                let Some(Event::Frame(frame)) = rx.recv().await else {
                    break;
                };
                if detector.sample(&frame).is_some() {
                    decoded += 1;
                }
            }
            decoded
        })
        .await;
        let _ = fixture.kill();
        let _ = fixture.wait();
        source.abort();
        assert_eq!(output.unwrap(), 3);
    }
}
