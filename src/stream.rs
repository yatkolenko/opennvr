//! HTTP media delivery. A slow or disconnected viewer drops its subscription
//! without putting pressure on a camera or holding the archive mutex.
use crate::{
    media::{self, Sample},
    recorder::Feed,
    source::Frame,
};
use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use std::{convert::Infallible, io::SeekFrom, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt},
    sync::broadcast,
    time::{Instant, timeout},
};
use tokio_util::io::ReaderStream;

const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
// A healthy source can have a longer keyframe interval than the silence
// watchdog. A viewer joining mid-GOP must wait for the next random access point.
const JOIN_TIMEOUT: Duration = Duration::from_secs(15);
const ACCESS_INTERVAL: Duration = Duration::from_secs(1);

// Use the profile the camera supplied. Guessing a fixed Main profile prevents
// browsers from selecting a hardware decoder for some HEVC recordings.
fn codec_string(config: &[u8]) -> String {
    if !crate::source::is_hevc(config) {
        return format!("avc1.{:02X}{:02X}{:02X}", config[1], config[2], config[3]);
    }
    let space = ["", "A", "B", "C"][usize::from(config[1] >> 6)];
    let profile = config[1] & 31;
    let compatibility = u32::from_be_bytes(config[2..6].try_into().unwrap()).reverse_bits();
    let tier = if config[1] & 0x20 == 0 { 'L' } else { 'H' };
    let level = config[12];
    let mut result = format!("hvc1.{space}{profile}.{compatibility:X}.{tier}{level}");
    let constraints = &config[6..12];
    let last = constraints.iter().rposition(|&b| b != 0).unwrap_or(0);
    for b in &constraints[..=last] {
        result.push_str(&format!(".{b:02X}"));
    }
    result
}

pub async fn live(feed: Feed, valid: impl Fn() -> bool + Send + 'static) -> Response {
    subscribe(feed.live.subscribe(), valid).await
}

async fn subscribe(
    mut frames: broadcast::Receiver<Option<Frame>>,
    valid: impl Fn() -> bool + Send + 'static,
) -> Response {
    if !valid() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let first_key = async {
        while let Ok(Some(frame)) = frames.recv().await {
            if frame.key {
                return Some(frame);
            }
        }
        None
    };
    let Ok(Some(first)) = timeout(JOIN_TIMEOUT, first_key).await else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    if !valid() {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let init = media::init(&first.avcc, first.width, first.height);
    if init.is_empty() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let codec = codec_string(&first.avcc);
    let mut checked = Instant::now();
    let stream = async_stream::stream! {
        yield Ok::<Bytes, Infallible>(init.into());
        let origin = first.pts;
        let mut current = first;
        let mut base = 0u64;
        let mut period = 4500u32;
        // Hold one access unit to learn its duration. Flush the last good
        // frame on disconnect, but never cross a codec change or a gap.
        for seq in 1u32..=u32::MAX {
            let next = match timeout(FRAME_TIMEOUT, frames.recv()).await {
                Ok(Ok(Some(frame))) if frame.avcc == current.avcc
                    && frame.width == current.width && frame.height == current.height
                    && frame.pts >= origin
                    && (1..=180_000).contains(&frame.pts.abs_diff(current.pts)) => Some(frame),
                _ => None,
            };
            if checked.elapsed() >= ACCESS_INTERVAL {
                if !valid() {
                    break;
                }
                checked = Instant::now();
            }
            if let Some(frame) = &next {
                // For reordered pictures the next PTS may precede the
                // decode cursor. Use the running frame interval in that case.
                let elapsed = frame.pts.abs_diff(origin);
                let target = elapsed.saturating_sub(base);
                let average = elapsed / u64::from(seq);
                if (1..=180_000).contains(&target) {
                    period = target as u32;
                } else if (1..=180_000).contains(&average) {
                    period = average as u32;
                }
            }
            let sample = Sample {
                data: current.data,
                pts: current.pts - origin,
                duration: period,
                key: current.key,
            };
            let fragment = media::fragment(seq, base, &[sample]);
            if fragment.is_empty() {
                break;
            }
            yield Ok(fragment.into());
            let Some(frame) = next else { break };
            current = frame;
            base += u64::from(period);
        }
    };
    (
        [
            ("content-type", "video/mp4"),
            ("x-codec", codec.as_str()),
            ("x-accel-buffering", "no"),
            ("cache-control", "private, no-store"),
            ("x-content-type-options", "nosniff"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

// Single continuous byte ranges only, including suffix and open-ended forms.
// End is inclusive. Reject signs, negative offsets and multiple ranges.
fn byte_range(request: &str, len: u64) -> Option<(u64, u64)> {
    fn number(value: &str) -> Option<u64> {
        if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // Ranges may express an end or suffix larger than the platform limit.
        Some(value.parse().unwrap_or(u64::MAX))
    }
    let last = len.checked_sub(1)?;
    let (unit, range) = request.trim().split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (start, end) = range.split_once('-')?;
    if start.is_empty() {
        let suffix = number(end)?;
        return (suffix > 0).then_some((len.saturating_sub(suffix), last));
    }
    let start = number(start)?;
    let end = if end.is_empty() {
        last
    } else {
        number(end)?.min(last)
    };
    (start <= end).then_some((start, end))
}

/// Stream a file descriptor already opened and authorized by the archive.
/// Never re-open a filename provided by the browser or buffer a whole clip.
pub async fn video(file: std::fs::File, headers: HeaderMap) -> Response {
    let mut file = tokio::fs::File::from_std(file);
    let Ok(meta) = file.metadata().await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if !meta.is_file() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let len = meta.len();
    let mut response = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    // This endpoint does not issue validators, so an If-Range request can
    // only be answered with a complete representation.
    let mut ranges = headers.get_all(header::RANGE).iter();
    let (offset, count) = if let Some(range) = ranges.next()
        && !headers.contains_key(header::IF_RANGE)
    {
        let parsed = range.to_str().ok().and_then(|s| byte_range(s, len));
        let Some((start, end)) = parsed.filter(|_| ranges.next().is_none()) else {
            return response
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{len}"))
                .body(Body::empty())
                .unwrap();
        };
        response = response
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"));
        (start, end - start + 1)
    } else {
        (0, len)
    };
    if file.seek(SeekFrom::Start(offset)).await.is_err() {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let body = ReaderStream::with_capacity(file.take(count), 64 * 1024);
    response
        .header(header::CONTENT_TYPE, "video/mp4")
        .header(header::CONTENT_LENGTH, count)
        .body(Body::from_stream(body))
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::to_bytes, http::HeaderValue};
    use std::{
        io::Write,
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };

    #[test]
    fn parses_bounded_open_and_suffix_ranges_without_overflow() {
        for (request, expected) in [
            ("bytes=2-4", (2, 4)),
            ("bytes=0-0", (0, 0)),
            ("bytes=3-", (3, 7)),
            ("bytes=-3", (5, 7)),
            ("bytes=-800", (0, 7)),
            ("Bytes=4-18446744073709551616", (4, 7)),
        ] {
            assert_eq!(byte_range(request, 8), Some(expected));
            assert_eq!(byte_range(request, 0), None);
        }
        for request in [
            "bytes=8-",
            "bytes=-0",
            "bytes=-",
            "bytes=+1-3",
            "bytes=3-2",
            "bytes=0-1,4-5",
            "bytes=1-2-3",
            "bytes=18446744073709551616-",
            "items=0-1",
        ] {
            assert_eq!(byte_range(request, 8), None);
        }
    }

    async fn archive(ranges: &[&str]) -> Response {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"abcdefgh").unwrap();
        let mut headers = HeaderMap::new();
        for r in ranges {
            headers.append(header::RANGE, HeaderValue::from_str(r).unwrap());
        }
        video(file, headers).await
    }

    #[tokio::test]
    async fn archive_sends_only_the_requested_bytes() {
        let full = archive(&[]).await;
        assert_eq!(full.status(), StatusCode::OK);
        assert_eq!(full.headers()[header::CONTENT_TYPE], "video/mp4");
        assert_eq!(full.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(full.headers()[header::CONTENT_LENGTH], "8");
        assert_eq!(to_bytes(full.into_body(), 8).await.unwrap(), "abcdefgh");

        let partial = archive(&["bytes=3-5"]).await;
        assert_eq!(partial.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(partial.headers()[header::CONTENT_LENGTH], "3");
        assert_eq!(partial.headers()[header::CONTENT_RANGE], "bytes 3-5/8");
        assert_eq!(to_bytes(partial.into_body(), 3).await.unwrap(), "def");

        for response in [
            archive(&["bytes=8-"]).await,
            archive(&["bytes=0-1", "bytes=2-"]).await,
        ] {
            assert_eq!(response.status(), StatusCode::RANGE_NOT_SATISFIABLE);
            assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes */8");
            assert!(to_bytes(response.into_body(), 0).await.unwrap().is_empty());
        }
    }

    fn picture(pts: i64, key: bool) -> Frame {
        Frame {
            data: Bytes::from_static(&[0, 0, 0, 2, 0x65, 1]),
            avcc: Bytes::from_static(&[1, 0x42, 0xc0, 0x1e, 255, 225, 0, 1, 0x67, 1, 0, 1, 0x68]),
            width: 320,
            height: 240,
            pts,
            key,
        }
    }

    #[tokio::test]
    async fn live_starts_on_a_keyframe_and_stops_at_the_first_gap() {
        let (tx, rx) = broadcast::channel(8);
        for f in [
            Some(picture(0, false)),
            Some(picture(9000, true)),
            Some(picture(18000, false)),
            None,
            Some(picture(27000, true)),
        ] {
            assert!(tx.send(f).is_ok());
        }
        let response = subscribe(rx, || true).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-codec"], "avc1.42C01E");
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(&body[4..8], b"ftyp");
        assert_eq!(body.windows(4).filter(|s| *s == b"moof").count(), 2);
        let mut times = Vec::new();
        for (i, _) in body.windows(4).enumerate().filter(|(_, s)| *s == b"tfdt") {
            times.push(u64::from_be_bytes(body[i + 8..i + 16].try_into().unwrap()));
        }
        assert_eq!(times, [0, 9000]);
    }

    #[tokio::test]
    async fn loss_or_revocation_ends_the_subscription() {
        let (tx, rx) = broadcast::channel(1);
        assert_eq!(
            subscribe(rx, || false).await.status(),
            StatusCode::UNAUTHORIZED
        );

        let lagged = tx.subscribe();
        assert!(tx.send(Some(picture(0, true))).is_ok());
        assert!(tx.send(Some(picture(9000, false))).is_ok());
        assert_eq!(
            subscribe(lagged, || true).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );

        let rx = tx.subscribe();
        assert!(tx.send(Some(picture(0, true))).is_ok());
        let allowed = Arc::new(AtomicBool::new(true));
        let check = Arc::clone(&allowed);
        let response = subscribe(rx, move || check.load(Ordering::Acquire)).await;
        allowed.store(false, Ordering::Release);
        tokio::time::sleep(ACCESS_INTERVAL).await;
        assert!(tx.send(Some(picture(9000, false))).is_ok());
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        assert!(!body.windows(4).any(|s| s == b"moof"));
    }
}
