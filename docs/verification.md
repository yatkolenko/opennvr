# OpenNVR 0.1.0 verification

## Reproducing the tests

The [README](../README.md) lists the commands. The source in `tests/rtsp_fixture.py` encodes 100 synthetic frames at 320 × 240 with a counter and a moving square. It sends ten frames per second, starting each second with a keyframe. The tests use the loopback address and leave the host's power supply, clock and network unchanged.

| Test | Observed results |
| --- | --- |
| RTSP | Tests covered a camera coming online late, ten consecutive disconnects, an open connection with no frames, frozen timestamps, a time jump and missing keyframes. At most one session read the main stream at a time. A static scene with advancing timestamps remained available. |
| Compatibility | For cameras without authentication, tests covered parsing incomplete RTSP headers, receiving video on the negotiated channel and decoding H.264. The test with login credentials stopped before opening a network connection. After the camera was paused and the service restarted, the archive remained accessible and the service did not reconnect. |
| Detector failure | With a static scene, only the secondary stream stopped sending frames. After three seconds, the service switched to continuous recording of the main stream. Once the secondary stream recovered and the two-second post-recording period ended, FFmpeg read 78 frames. There were no false motion events or duplicate RTSP sessions. |
| H.265 | For a synthetic 320 × 240 stream, both RTSP clients produced identical frame bytes and hvcC parameters. The service recovered 19 frames after process termination. The motion detector triggered a recording, and FFmpeg decoded 61 frames without errors. Tests also covered archive previews, B-frame reordering and 10-bit input. |
| Mixed codecs | A build with `hevc` uses libavcodec for both codecs. Tests verified H.264 analysis between keyframes at 2592 × 1944. When the test simulated a missing decoder in Chrome, snapshots continued to refresh and the archive supported seeking in half-second steps. |
| Last frame timestamps | The service writes timestamps for seven sources in a single transaction. Tests covered updating all seven timestamps, rolling back on a foreign key violation and setting the clock back. |
| Stream isolation | In a test with seven synthetic streams, one source stopped sending frames. The other six continued recording. After the stream recovered and the service shut down cleanly, FFmpeg read 14 files and 2,023 frames. No temporary files remained. |
| File corruption | After the test truncated the last frame, FFmpeg decoded 19 of 20 frames. All 19 frame hashes matched the originals. In a separate clip with B-frames, all 20 hashes matched. The tests also cover corruption that leaves the file size unchanged and a partially written header. |
| Process termination | In one full run on macOS, the service received SIGKILL three times. The test opened the last fragment after each restart. It verified the next recording within 9.9, 10.3 and 8.7 seconds on the three attempts, respectively. These times are upper bounds because they include signing in again and checking the previous recording. At the end of the run, FFmpeg read seven files and 382 frames. A repeat run without a concurrent build yielded 2.0, 1.9 and 1.9 seconds. The frame count depends on system load during the test. |
| Index and permissions | The test simulated a missing SQLite entry for a file. Two restarts produced no duplicates. A byte-range request returned the MP4 signature. A viewer without permission could not access the camera, snapshot, archive or system settings. A second writer could not open the same directory. |
| Motion and retention | Tests covered changes inside and outside the detection polygon, clip creation and linking the event to the clip. Reducing the test quota left both a protected clip and an unrelated file intact. |
| Repeated motion | In a separate test, the main stream sent a keyframe every 10 seconds. Two events ended before the second keyframe. Before the fix, the second event had no video. After the fix, both event markers opened frames from the same clip, and FFmpeg decoded all 100 frames. |
| Free space reserve | The test set the free space threshold above the available capacity. Recording paused and left no empty files in the directory. Recording resumed 5.8 seconds after the test lowered the threshold. FFmpeg read 19 frames. This test does not simulate a physical drive failure. |
| Browser | In Chrome, the test opened the local live stream, resumed playback after a disconnect, played an archived clip and changed both playback speed and clip protection. Tests also covered detection zones, signing in again, the offline app shell and viewport sizes of 320 × 640, 390 × 844, 844 × 390 and 1360 × 820. |
| Notifications | Synthetic tests covered encryption, signing, filters, permissions, quiet hours, camera renames on retry and delayed summaries. HTTP tests checked subscription counts and account isolation. Browser tests exercised subscription, expired endpoints, key changes, provider errors and cancellation. Synthetic push events in a registered service worker verified the camera title, event time across midnight and daylight saving changes, summary counts, older messages and click targets. Local alerts used the same format. The tests did not measure external delivery or check a physical lock screen. |
| Installation | Tests in isolated directories checked the contents of the SPK, handling of a missing volume and automatic restart after the child process exited. They also verified that a second instance could not start, the service shut down and data survived a simulated version change. |

## Account and archive checks

The account tests use temporary data and separate browser sessions. They cover ownership transfer, conflicting edits, password changes, session revocation and concurrent attempts to remove the last owner. The service uses the existing role column. It keeps edit tokens in memory, so a form opened before a restart needs to reload the account list.

The sign-in tests killed the local process after a remembered login and again after sign-out. The remembered session and request verification token survived the first restart. A regular session expired. Replaying the signed-out cookie after the second restart failed. Tests also cover expiration, file corruption, a failed write, changed permissions, password changes and reuse of a deleted username. The session registry uses a separate encrypted file. The SQLite schema and browser storage model are unchanged.

The events test combines ten synthetic cameras. It checks descending time order, camera labels, filtering before pagination, a camera request failing while others succeed, and links to a single recording. A viewer with access to two cameras requested events from those two only.

In Chrome and Playwright WebKit, the phone test prepared a synthetic MP4 from the service, simulated cancelling and reopening the share sheet, and confirmed that neither action navigated away. An incomplete response could not be shared. The desktop download matched the prepared file size and name. The test substitutes the operating system share function. Saving to Photos or Files on a physical iPhone remains a manual check.

The player tests check rotation and restoration with the Fullscreen API disabled or denied. The app keeps the same video element and fills the viewport. The visible area depends on browser controls and the aspect ratio of the source.

The archive test records a synthetic counter, reuses its MP4 files at controlled times and exercises the embedded dashboard in Chrome. It checks decoded playback at 16×, 20× and 30×, including a simulated rate rejection. The single-camera checks exercise jumping to the next file and stopping on the final frame. A ten-camera selection verifies that the last page still uses the shared playback clock when only one tile is visible. The number of simultaneous streams a phone can decode depends on the device, codec and resolution.

The motion controls test uses two starts within one clip, a marker with no footage and a motion event that began the previous day. It checks the playback time, decoded frame position, zoom, pause state, gap skipping and the effect of selecting a different camera in a grid.

Motion tests compare synthetic scenes with a global brightness shift, local movement, stationary regions and both changes at once. The recorder estimates a shift only if at least 70% of the samples move in the same direction by eight or more luminance levels and over half the samples fall within 14 levels of the median change. It counts only pixels that exceed the change threshold before and after compensation. The tests do not establish a false alarm rate for a specific camera.

The optional local exposure filter runs when at least 90% of the 160 by 120 samples brighten or darken together by at least eight levels. It checks the median change in each 20 by 20 block. A block qualifies if the median has the same direction and a magnitude of at least eight, and more than half of the changes are within 14 levels of it. The detector ignores differences within 24 levels of that local median. The test checks a nonuniform flash, an object moving during the flash and a change confined to one zone.

The independent headlight filter measures changes greater than 16 luminance levels outside the union of all zones. It requires at least 6% of the full grid to change there, with at least 80 such samples in each of three or more 40 by 40 tiles. A zone that reached its motion threshold is suppressed only if at least 80% of its changed samples moved in one direction and the opposite count is below one third of the zone's trigger threshold. An unfiltered trigger in any other zone still counts. Without a drawn zone there is no outside area.

Synthetic tests cover a passing beam, its disappearance, a mixed change during a flash, a local change crossing the zone boundary, adjacent zones and the full frame. The filter uses brightness differences. It cannot identify vehicles or people.

## Slow storage

In `tests/slow_storage.rs`, seven synthetic cameras stream H.264 continuously. Once recording starts, the test holds the index lock for 16 seconds. With the original implementation, each camera logged a disconnect and a clock jump. With the bounded queue, all seven connections stayed open. FFmpeg decoded one continuous file per camera, each with at least 160 frames. The duration in the index matched the frame count at 10 frames per second.

The writer queue holds up to 600 frames and 16 MiB of compressed data per camera. The service timestamps frames on arrival. The buffer absorbs disk delays, but the amount of time it covers depends on the frame rate and bitrate. It cannot guarantee 16 seconds under all conditions. Any data held only in memory is lost in a power failure. When the queue reaches either limit, the source waits for space. If the wait times out, the service reports a storage problem and reconnects.

A separate test delayed access to SQLite during eight concurrent API operations. On a single Tokio thread, a timer fired, the service validated an active session and the RTSP client received 26 consecutive frames. Another test closed the browser connection while the service was saving camera settings. Once the index lock was released, the active configuration matched the saved configuration.

## Restart with all cameras unavailable

The [extended recovery test](../tests/extended_recovery.py) ran with four H.264 and three H.265 camera sessions on two local RTSP servers. The test sent SIGKILL while seven segments were open. Both fixtures then rejected RTSP sessions. After restart, the recorder recovered all seven files before any camera came back. Each file decoded and covered at least the last timestamp the recorder had reported as saved.

After ten minutes offline, the test restored H.264 first. All four cameras in that group reported a new durable write within 4.7 seconds. The test then restored H.265. All three reported a new durable write within 30.2 seconds. These times include the wait for the next retry and apply to this run. Each camera's first new segment decoded to 300 frames in 30 seconds. The restart and offline events ended at the start of that segment.

The fixtures refused sessions on loopback. The test did not interrupt a physical network or remove power.

## What remains unverified

SIGKILL leaves the kernel and disk cache running. Measuring data loss during a power failure requires a separate test system with a disposable volume. Deleting a test row from the index reproduces the on-disk state after a file rename. This test does not measure the actual time window between the rename and the index update.

Tests have yet to cover 72 hours of continuous operation under the target load, a prolonged physical network outage, importing recordings from camera memory cards, migrating an existing archive and rebooting DSM on physical hardware. For each device, verify the codec profile, keyframe frequency, simultaneous session count, motion detection and pre-recording. H.265 support requires a build with `--features hevc`. This version does not record audio tracks.

## Data ownership and migration scope

| Data owner | Change |
| --- | --- |
| OpenNVR service on the NAS and in the test environment | Each instance owns its SQLite database. The service applies migrations 001 and 002 to each new database. When upgrading from version 1, migration 002 adds `cameras.quota` and `cameras.used`, both in bytes. Existing usage comes from `clips`. The service refuses to open an unknown schema version. |
| Browser and PWA | Both use the API. Neither keeps a local copy of the tables or participates in replication. |
| Other applications and clients | OpenNVR leaves existing recorder databases unchanged. The project has no external replicas or local Designer database. |

The optional `local_exposure` and `headlight_filter` flags live inside the existing camera JSON. Missing flags default to false. An edit that omits either flag preserves its current value. The `detector_fallback` incident uses the existing text field for event types. These changes leave the SQLite schema intact. Older clips are not relabeled.

Before upgrading schema version 1, the service creates a private copy of the index named `index.v1.sqlite` and checks its integrity. The copy contains neither video nor the device key. Restoring an instance requires a consistent copy of the entire data directory made while the service is stopped. The device key is required to decrypt connection settings and subscriptions. Keep secrets and backups outside the source tree.
