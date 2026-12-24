# OpenNVR

OpenNVR records H.264 and H.265 video from RTSP cameras to local storage. A Rust service writes fragmented MP4 files, tracks gaps in SQLite and serves a Russian-language web app. Recording and playback work without a cloud account, an internet connection or Docker.

**Preview release.** OpenNVR has been tested with synthetic video. The [test report](docs/verification.md) separates measured results from pending hardware acceptance tests. Keep your existing recorder and backups until you have verified recovery on your own hardware.

![Desktop live view with four synthetic cameras](docs/demo/panel.png)

The [mobile preview](docs/demo/mobile.png) and the desktop preview use synthetic scenes and English labels. The installed dashboard is in Russian. [Render the previews locally](scripts/demo.py).

## Run locally

On Linux or macOS, use the current stable Rust toolchain, a C/C++ compiler and Python 3.9 or later. The synthetic camera needs FFmpeg with libx264. The recorder itself runs without the FFmpeg executable.

In one terminal, start the synthetic camera on the loopback interface.

```sh
python3 tests/rtsp_fixture.py --port 18554
```

In a second terminal, start the service with a new private data directory. Save the directory path to reuse the recordings after a restart.

```sh
umask 077
export OPENNVR_DATA="$(mktemp -d)"
cargo run --locked
```

Open [the local dashboard](http://127.0.0.1:19864/). Use the one-time setup code from `setup.token` in the data directory to create the owner account. In the system settings, add `rtsp://127.0.0.1:18554/stream` as a camera and select continuous recording. The first clip appears in the archive after about 30 seconds or when you stop the service cleanly. New installations start with a 2 GB recording quota and a 5 GB free-space reserve.

The default build supports H.264. For H.265, build the [optional HEVC decoder](packaging/hevc/README.md) and pass `--features hevc` to Cargo. This build uses libavcodec to decode both formats inside the service. On systems with limited memory, choose a lower-resolution substream for motion detection.

For Synology DSM, follow the [SPK build and installation instructions](packaging/README.md). The package targets x86-64 DSM systems. OpenNVR listens only on the loopback interface. DSM serves the dashboard over HTTPS at `/opennvr/`.

## Accounts and access

Sign-in lasts 12 hours by default and ends when the service restarts. On a personal device, choose **Remember me for 30 days** to stay signed in across browser and recorder restarts. The deadline runs from sign-in. Signing out revokes the current session on the recorder. Use a separate browser profile on shared devices.

Each user can change their password in **System → Profile**. Enter the current password and the new password twice. This signs you out on other devices and revokes push subscriptions. Sign in again and enable background delivery on each device. Camera credentials are separate and belong in the camera connection settings.

Owners manage accounts under **System → Users**. A viewer can see selected cameras or all current cameras. Only **Full access** grants ownership, including control over accounts and future cameras. Confirm ownership changes with your own password.

To inspect an existing camera, go to **System → Cameras** and select its pencil icon. Owners can see each stream's host and port, the format of the received video and whether credentials are configured. OpenNVR keeps URL paths, query strings, usernames and passwords on the recorder. Select **Change connection** only to replace a setting. Enter the full RTSP URL for each stream you want to replace. Leaving a field blank preserves its current value. Use the explicit removal controls to disable the second stream or clear credentials.

If cameras stop recording after a network restart, compare the saved addresses with the router's current DHCP leases. A phone app may still reach a camera whose local address changed. OpenNVR retries the configured address. Verify each camera's identity before sending credentials to a new address. Update both stream URLs on the existing camera to keep its archive and motion zones. Check the live image against an earlier recording and play a new clip. To keep addresses stable, reserve each camera's IP for its MAC address on the DHCP server.

To transfer ownership, create or promote a second owner and verify that account in a separate browser session. Then remove the original account or change its role. The service rejects attempts to delete or demote the last owner. Changing another user's password or access ends their sessions and revokes their subscriptions. Recordings stay with the recorder.

## Reviewing video

In **Events**, choose **All cameras** and **Motion** to see a single list ordered by time. Each row identifies the camera. Open an event to play that camera from the event time. The list covers only cameras you can view and indicates when some results could not be loaded.

| Event | What the recorder observed |
| --- | --- |
| No connection | The recorder could not open or maintain the camera stream. This can happen while your phone is still connected to the recorder. |
| Stalled frame | No usable new frame or progress in the stream timestamps for ten seconds. An unchanged view with advancing timestamps is healthy. |
| Restart | The interval from the latest known activity or recording end to the first usable frame after OpenNVR starts. This can include a software update or a wait for the camera to return. |

In **Archive**, choose a grid layout or open **Cameras** to select a group. Up to nine cameras share a playback clock on each page. The timeline shows a separate row for each camera. Select a tile to list, download or protect that camera's recordings.

Expand live video or archive playback using the full-screen button. The player follows screen rotation. Use the close button to return. Where native full screen is unavailable, the player fills the app viewport.

**Protect** keeps the selected file out of automatic cleanup. A long event can span several files. Protect each file you want to keep. Protected footage counts toward the quota. Keep a separate copy of important video.

On iPhone and iPad, choose **Save MP4**, wait for the file to load, then open the system share sheet. Choose a save destination there. Closing the sheet leaves the archive open. The browser prepares only the selected recording and uses the original codec. On desktop, the download starts directly.

The amber double arrows beside the clock jump to the previous or next motion start on the selected day. In a grid, select a camera to follow its markers. All tiles move together. If the recording is missing, playback pauses at the marker. The single arrows beside Play still switch clips.

With one camera selected, **Skip gaps** jumps to the next available recording. It keeps footage before and after motion and includes recordings made while analysis was unavailable. The setting is off by default. With multiple cameras selected, time always advances through gaps, even on a page with only one camera. **Return to playhead** brings the current playback time back into view after you pan a zoomed timeline. It does not seek the video.

Choose 1×, 2×, 5×, 10×, 16×, 20× or 30×. When the browser rejects a playback rate, OpenNVR samples frames from the MP4 at intervals. The time shown on a sampled frame can trail the timeline, especially on a slow connection.

Select the displayed time to enter hours, minutes and seconds. Use the timeline buttons, a mouse wheel or a two-finger pinch to zoom from a full day down to ten seconds. Drag the time ruler to scroll or select a position on a recording track to seek. The selected time zone determines the day boundaries and defaults to the browser's time zone.

## How recording works

- Each camera has its own RTSP/TCP session, inactivity watchdog and reconnect timer. A failed camera login pauses retries until the configuration changes.
- Owners can set a recording quota for each camera from the camera list in the system settings. The dashboard shows archive usage in decimal MB, including data already written to open segments. Set the quota to zero to disable the individual limit. When a camera reaches its quota, OpenNVR deletes that camera’s oldest unprotected recordings first. The shared quota and free-space reserve still apply across all cameras. To allocate independent budgets, keep the sum of the individual quotas within the shared quota.
- Owners can pause a camera in the system settings and keep its archive. Connection diagnostics report separately on the recording and analysis streams. If an anonymous source sends nonstandard RTSP replies, the service can try a second parser on the next connection.
- The recorder copies compressed access units directly to a video-only MP4 track. Each file starts on a keyframe. The recorder normally syncs data to disk in batches every 1.8 seconds. On restart, it verifies frame checksums and makes the intact portion of each interrupted recording available. If a failure occurred between a file rename and the database commit, it reindexes the file.
- Motion detection samples luminance twice per second and can use a separate stream. The detector estimates uniform brightness changes across the frame before evaluating each polygon independently. This reduces triggers from abrupt exposure changes. Local light sources, shadows and moving objects can still trigger recordings. For each camera, OpenNVR buffers up to 24 MiB or 4,096 frames of pre-event video, whichever limit it reaches first. The actual duration depends on bitrate and keyframe spacing.
- The optional light filter in **Motion zones** estimates changes in smaller areas when nearly the entire picture brightens or darkens together. Enable it per camera if abrupt exposure changes cause false alarms. It may suppress movement during a flash. It is off by default and does not change the zone boundaries or sensitivity.
- **Filter headlights** is a separate option for cameras with drawn zones. It checks for widespread changes outside all the zones when a zone mostly brightens or darkens. This can reduce recordings from passing headlights. Movement during a flash may also be missed. The option starts off. Check the preview and review recordings at the entrance before relying on it.
- After motion stops, the recorder saves the configured post-roll and finishes the current group of pictures. A second event before the next keyframe can use the same video. If keyframes stop arriving, this extension ends at most 60 seconds after the current file began.
- In motion mode, if previews stop for three seconds while the main stream remains healthy, OpenNVR starts recording that stream continuously. A separate analysis failure marker covers this interval and its recovery tail. It does not generate a motion alert. Motion mode resumes once previews return and the configured post-roll interval elapses. The usual quota still applies, so a prolonged detector outage can shorten archive retention.
- Continuous recording, motion recording and live-only viewing share the same camera access controls. The archive supports byte-range requests, displays gaps on the timeline and lets you protect recordings. Live playback uses Media Source Extensions and the browser’s decoder for the original codec. If the browser lacks that decoder, the dashboard refreshes live previews and lets you seek through still frames from recordings or download the original MP4.
- Web Push is optional. Delivery requires a supported provider and network access. The recorder keeps a local event history. The progressive web app caches only public interface assets.

On [iOS or iPadOS 16.4 or later](https://webkit.org/blog/13878/web-push-for-web-apps-on-ios-and-ipados/), add the HTTPS dashboard to the Home Screen, launch it from its icon and sign in. In **Notifications**, allow alerts, enable background delivery and send a delivery test. Check the selected cameras, event types and quiet hours. A local notification test alone does not verify background delivery. Disable alerts on a shared device before signing out, since a background subscription can outlive a session.

Alerts show the camera name, event type and event date and time in the dashboard's selected time zone. A recovery alert shows when the stream returned. A grouped alert shows the latest event and how many others it covers. Tap the alert to open the corresponding camera and time in **Events**. Camera names can appear on the lock screen if the device allows notification previews.

The panel checks the current browser's subscription with the recorder. It shows how many subscriptions the signed-in account has, including Apple browsers. That count can include a Mac. Provider acceptance of a test message does not confirm that the phone displayed it. Check notification permissions and Focus on the device. If a subscription has expired, enable background delivery again.

## Verification

Run these checks from the repository root. You need FFmpeg, ffprobe and a font available to the drawtext filter. Browser tests use Playwright for Python and a local Chrome installation. Packaging tests use resvg-py.

```sh
cargo build --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --offline -- --include-ignored
python3 tests/system.py
python3 tests/isolation.py
python3 tests/detector_fallback.py
python3 tests/retrigger.py
python3 tests/reserve.py
python3 tests/panel.py
python3 tests/accounts.py
python3 tests/account_panel.py
python3 tests/notification_panel.py
python3 tests/camera_panel.py
python3 tests/archive_panel.py
python3 tests/events_panel.py
python3 tests/mobile_panel.py
python3 packaging/test_package.py -v
```

For a build with the optional decoder, run both commands below. FFmpeg needs libx265 as well as libx264.

```sh
python3 tests/hevc.py
python3 tests/extended_recovery.py
```

The second test kills the local recorder while seven streams are writing. It restarts the recorder with both RTSP fixtures unavailable, verifies the interrupted files and brings the streams back in two groups. Allow about 12 minutes. Use `--seconds 5` for the shorter CI check.

The system test creates an isolated directory and a loopback video source. It kills only the test process and decodes each recovered file. It leaves the host network, power supply and cameras undisturbed. The first Rust build fetches dependencies. Once Cargo has cached them, you can build with `CARGO_NET_OFFLINE=true`.

[Architecture](docs/plan.md) · [Failure scenarios](docs/reliability.md) · [Interface](docs/interface.md) · [Security and publication](SECURITY.md) · [Contributing](CONTRIBUTING.md)

## Project information

Created and maintained by [Dmytro Yatkolenko](mailto:dmitry.yatkolenko.work@gmail.com).

[Report a vulnerability privately](https://github.com/yatkolenko/opennvr/security/advisories/new) · [Release history](CHANGELOG.md) · [Community guidelines](CODE_OF_CONDUCT.md)

## License

You can build and run the official project for personal, noncommercial use free of charge. To suggest a change, submit a pull request from your fork. Independent redistribution and commercial use require separate permission. Contact [Dmytro Yatkolenko](https://github.com/yatkolenko) for a written commercial agreement before using the project to earn revenue. See the [full terms](LICENSE). Third-party licenses still apply.
