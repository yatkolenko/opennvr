# Development plan

## System scope

A single Rust service on the NAS handles recording, local user accounts, the archive index, the API and the web app's static files. A failure on one camera must leave the others running. Bundle fonts, icons and client libraries with the package. Recording must work without cloud services, external DNS, an open browser or an active user session.

Save the main RTSP stream without re-encoding. Use a second stream for motion detection when available. First compare a local FFmpeg process with calling the libav libraries from Rust on a test system. Measure memory and CPU use and observe how each option handles a stalled stream. Choose an approach that keeps passwords out of command-line arguments and requires no separate dependency installation. Review the licenses for the selected build and codecs before distribution.

Store metadata in SQLite on a local volume and keep video files separate. Track camera settings, the time span of each file, motion events and outages separately. For each recording, store the actual interval covered by its frames, whether the file is complete and its size. An event may span several files or have no video. Use camera clock readings for diagnostics. Store archive timestamps in UTC and display them in the selected time zone.

## Development stages

| Stage | Checks before moving on |
|---|---|
| 1. Single-camera recording | Record a synthetic RTSP stream without transcoding, shut down cleanly and read back the recorded file. Detect disconnections, stalled streams, late camera startup and gaps in the archive. |
| 2. Service lifecycle | Build a test SPK for the target architecture. Run the service without elevated privileges. Verify recovery after DSM starts, including waiting for the volume and reindexing incomplete files. Test upgrades and rollbacks without data loss. |
| 3. Archive and motion detection | Test motion-triggered recording, 24/7 recording with independent event markers and recording disabled. Verify polygonal zones, pre-roll from a ring buffer, clip extension, storage limits and protection of selected recordings. Test rotation on disposable files first. |
| 4. Viewing | Verify local sign-in without cloud access, authorization for each camera and recording, live video, byte-range requests, the timeline, synchronized playback, playback speeds, the mobile layout and PWA installation. |
| 5. Notifications | Use a separate bounded queue, group repeated alerts and report camera outages and recovery. Send a summary after a long outage. Never present old alerts as new or let delivery block recording. |
| 6. Migration | Verify that importing camera profiles does not expose their contents. Test one camera, then connect the others gradually. Stay within each device's RTSP session limit. Check the existing archive in read-only mode. |
| 7. Release | Test installation on a clean system without Docker and verify the DSM shortcut. Measure CPU, memory and disk use and recovery time under load. Complete network and power failure tests before the final switchover. |

## Acceptance criteria

- For each camera, verify the main stream resolution, watch the live feed and play a recorded clip showing actual movement. Starting the process alone is insufficient.
- For every gap, show where the available frames end and resume. Normal motion outside the selected zones must not trigger events. For borderline cases, check the wait for a keyframe and the start of the pre-roll.
- Enforce a global storage quota and a minimum free-space reserve. Set a priority and retention period for each camera. Never write to the system partition when the recording volume is unavailable.
- Run for at least 72 hours under the target load. Compare resource usage, events and recorded files. Check for leaks and stalls. Use the measurements to refine the test duration and performance limits.
- Keep the previous system available for rollback until the new recordings, archive and backup have been verified. Remove the previous software in a separate operation.

## Technical references

- [Integrating a shortcut with the DSM desktop](https://help.synology.com/developer-guide/integrate_dsm/desktopapp.html)
- [Sending Web Push notifications in Apple web apps and browsers](https://developer.apple.com/documentation/usernotifications/sending-web-push-notifications-in-web-apps-and-browsers)
