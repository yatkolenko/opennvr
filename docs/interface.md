# Recorder interface plan

## Navigation

Use one dark interface for phones and desktops. Place Live View, Archive, Events, Alerts and System at the bottom on phones and on the left on desktops. Keep the selected camera and date visible across sections. Highlight the active section with both a color and a marker.

On phones, keep the main controls within thumb reach. Provide touch targets of at least 44 × 44 CSS pixels. Allow for screen cutouts and system gestures. On desktops, support keyboard access to every action and keep the focus indicator visible. Provide a button for every gesture.

## Live view

- Offer layouts for one, two, four or all cameras, plus a large player with thumbnails. Let users choose favorites and reorder cameras.
- Show live video in the large player and use lower-bandwidth streams or snapshots in the grid. Display the time each snapshot arrived. Pause downloads while the tab is hidden.
- Open a camera when the user selects its thumbnail. Support switching with swipes and arrow controls. Provide zoom, sound when audio is available, full screen and a shortcut to the selected camera's archive.
- Distinguish a lost server connection from an unavailable camera stream or a frozen frame. Show the time of the last frame. When connectivity returns, resume viewing if the session is still valid.

## Recordings and events

- Show each camera's recording mode as continuous, motion-triggered or off. Let users draw zones on a fresh frame, adjust sensitivity and test motion detection. Offer independent filters for exposure changes and headlight glare. Explain why the headlight filter needs a drawn zone and warn that movement during a flash can be missed.
- Combine a calendar, a day timeline, motion markers and navigation between clips in the archive. Offer 1×, 2×, 5×, 10×, 16×, 20× and 30× playback. Keep the selected speed when switching clips. Show sampled frames with their timestamps when a browser rejects a high rate.
- Place separate controls for motion starts on either side of the playback time. Follow the active camera and retain the current zoom, speed and pause state. Disable a direction with no more starts on the selected day. If footage is missing, pause at the requested marker even when automatic gap skipping is on.
- Keep all visible camera tracks on one clock. Mark missing footage on the affected tile. Offer automatic gap skipping only for a single selected camera. Keep the clock running through all gaps in a grid. Distinguish motion, loss of analysis, stream loss and recorder restarts.
- Let users enter an exact local time, including a choice of occurrence when the clock moves back. Support zoom controls, mouse wheel and pinch gestures. Keep a cursor visible when users resize the timeline.
- Highlight recordings on the timeline using the actual start and end times of the video. Leave gaps empty. Show an error if the list of recordings fails to load. In “Skip gaps” mode, advance to the next clip and show the time of the jump.
- Support searches by camera, date and tag. Hide empty tags. Clearly identify events with no available video.
- In the all-camera event list, show each camera name and filter the combined day before paging. Opening an event focuses the corresponding camera without changing the saved archive grid.
- Keep the archive available after saving an MP4 on a phone. Require a deliberate tap to open the system share sheet after the download has finished. Provide a close button during preparation and after cancellation.
- Offer persistent sign-in only on request, with a visible duration and a reminder to use a personal device.

## Installation and notifications

Support installation as a progressive web app (PWA). When offline, open the app shell and explain that the server is unavailable. Request push permission only when the user presses the notification button. Let users choose cameras, event types and quiet hours, send a test notification and unsubscribe. When a user opens a notification, verify access before opening the event at the correct camera and time.

Use the camera name as the notification title. Show the event type, local date and time to the second in the body. Use the same time zone as the event list, including daylight saving changes. For recovery, use the end of the gap. If several events are grouped, display the latest eligible event and the number of additional events.

## Acceptance tests

| Test | Expected result |
|---|---|
| Test phone widths of 320 and 390 pixels, rotate the screen and use a keyboard on desktop | Controls remain accessible and labels readable. The app retains the camera selection. Exiting full screen restores the previous layout. |
| Open the grid, select favorites, put the app in the background and return | Camera order persists. Frame downloads stop in the background. Returning does not create duplicate streams. |
| Disconnect one camera, then disconnect the client from the network | The interface shows the cause of the failure and the time of the last frame. A fresh frame appears when connectivity returns. |
| Move inside and outside a zone | In motion-triggered mode, only motion inside the selected zone creates a clip. Opening the event plays the recording. |
| Play two clips separated by a gap at ×10 | The timeline shows the actual gap. Skipping it advances the clock to the second clip and preserves the playback speed. |
| Install the PWA, deny notification permission, test push delivery and let the session expire | Users can still watch video after denying permission. Once permission is granted, a notification opens the correct event. An expired session requires sign-in first. |
