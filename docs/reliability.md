# Recording recovery after failures

This document defines the requirements and acceptance tests for the Rust recording service on DSM. The [test report](verification.md) covers the tests completed so far. The time limits below remain acceptance criteria.

## Startup and reconnection

- DSM starts the service when the NAS boots and restarts it after a process crash. For unattended recovery, the NAS itself must power on automatically when power returns.
- Every 5 seconds, the service checks that the volume is available and writable. If the volume is missing, never create the archive on the system partition.
- Connect to each camera independently. Close the session if the connection drops or no new frames arrive for 10 seconds. Retry after 1, 2, 4, 8 and 15 seconds, then every 30 seconds, with a small random delay. If authentication fails, warn the user and wait for corrected settings.
- Motion detection, recording and local viewing must work without internet access as long as the cameras remain reachable. External notification failures must never delay recording.

## Network outages

- Track internet access, local connectivity to each camera, packet arrival, new frames, detector health and volume availability separately. Verify that timestamps and the frame sequence advance. Comparing images alone can misclassify a static scene as a stalled stream.
- Use stable local addresses for cameras. Wake pending connection attempts as soon as the network interface comes back up. If connectivity returns without a change in the NAS interface state, continue retrying on the timer. Stagger simultaneous attempts and prevent duplicate workers for the same camera.
- Recording can continue during a router outage if a working switch keeps the cameras and NAS connected on the same network segment. Mark a gap if the video path itself fails. For cameras with onboard storage, test whether missing segments can be imported without duplicates. Do not assume this capability until verified on the hardware.
- When internet access returns, restore remote viewing, verify the session and refresh the recording list. Waiting for an external service must never block local sign-in, recording or search. The web app must start without an external request. On phones, refresh the view when the tab returns to the foreground.
- After a restart, measure delays with a monotonic clock. Log a system clock correction after internet access returns as a separate event. Suspend age-based deletion while the clock is unreliable. Continue protecting the volume from running out of space.

## Archive

For the first prototype, evaluate fragmented MP4 or TS with short, independently recoverable blocks. Initially target files of about 30 seconds and flush data to disk every 2 seconds. Measure latency with the group of pictures (GOP) length and disk cache in mind. Sync the file and its directory entry. Rename the completed file atomically on the same volume, then add it to the index. After a crash, reconcile recent files with the index, preserve the readable part of any incomplete fragment and avoid duplicates. Check older recordings in the background.

On the timeline, distinguish connection losses and write errors from periods without motion. Show the time of the last saved frame and the reason for the gap when known. If a clock correction causes segments to overlap in time, keep both versions.

## Acceptance tests

Run these tests on an isolated system with a visible frame counter. Start measuring recovery time when DSM, the volume and the relevant stream are all available again. In motion-triggered mode, generate a test movement after recovery and open the resulting clip.

| Test | Acceptance criteria |
|---|---|
| Simulate a power failure while recording to a disposable test volume. Repeat three times. | Recording resumes within 90 seconds without a user signing in. All previously completed clips open. Measure the video lost immediately before the outage. With a suitable keyframe interval and a healthy drive, the target is at most 5 seconds. |
| Reboot the NAS and delay mounting the volume. | No archive is created anywhere until the volume is available. Recording begins within 90 seconds of mounting. |
| Restart one camera, then interrupt the stream without closing the connection. | Both failures are detected. Recovery takes at most 60 seconds. Other cameras continue recording without gaps. |
| Reboot the router and interrupt local connectivity ten times. | Each camera recovers within 60 seconds after the network stabilizes. There are no concurrent recording sessions for the same camera or duplicate files. |
| Disconnect the internet for a full day while keeping the local network up. Restart the service. | Local viewing and archive access remain available. All test events are recorded. |
| Terminate the process between renaming a file and updating the index. | The service restarts automatically. The file appears in the archive exactly once and plays successfully. |
| Keep the cameras running and the local switch forwarding traffic while the router is off. | The NAS saves local recordings. Once remote access returns, the web app loads recordings from the outage period. |
| Start cameras in different orders, keep one offline for 12 hours and have another close its connection repeatedly. | All available cameras resume independently. A prolonged outage on one camera does not exhaust its retries. |
| Keep packets arriving with a frozen video timestamp. In a separate scene, keep the image still while timestamps advance. | The service restarts the first stream and keeps the second connected. |
| Move the test system clock forward and backward and fill the test volume. | Matching timestamps never cause files to be overwritten. Clock jumps do not trigger mass deletion. The service never reports recording when it cannot save video. |
