# Data handling and publication

Only synthetic configurations, videos and interface screenshots belong in the source tree. Use a local generator and fictional names for demos. Never publish actual addresses, location data, camera names, zone boundaries, user accounts, exported files, video frames, signing keys or push subscriptions. Keep even encrypted backups outside the repository.

## Reporting a vulnerability

[Report a vulnerability privately](https://github.com/yatkolenko/opennvr/security/advisories/new) to Dmytro Yatkolenko. Include the affected revision, impact and the shortest reproduction you can provide with synthetic input. Keep security details out of public issues and pull requests. Omit private camera addresses, credentials and real footage.

## Implementation requirements

- Store instance settings, secrets and media separately. Generate keys on the device during installation. Restrict access to the dedicated service account using filesystem permissions. Support restoring keys from a separate backup and starting automatically after a power failure.
- Reference each secret by ID in the configuration. Keep connection credentials out of process arguments, browser URLs, traces, metrics, error snapshots and API responses. Log only approved fields and local identifiers.
- The installer must never create a shared account with a known password. Provide initial owner setup, local sign-in, time-limited sessions, authorization for each resource and protection for requests that change data.
- Import only allowed fields. Never run commands, follow action URLs, apply arbitrary flags or invoke handlers from imported profiles. Reject paths that escape the archive directory and prevent file overwrites through links.
- Keep photos and links containing access keys out of notifications. Verify access to the event when the web app opens.
- Include the display name only after checking the device subscription and current camera permissions. The encrypted Web Push payload includes the display name and time zone. The device may show the name on its lock screen. Disable notifications before handing a device to someone else.

## Remembered sessions

The optional 30-day login uses a persistent HttpOnly cookie scoped to the API. DSM marks it Secure. The recorder keeps a digest of the session identifier, the request verification token, the absolute expiry and an account binding in an authenticated, encrypted file under `secrets`. It rechecks the account and its camera grants on startup. A missing or unreadable file requires a new sign-in. Password and access changes revoke saved sign-ins for the affected user. Changing your own password leaves only the current session active, for at most 12 more hours.

Treat backups as sensitive. When restoring a backup to a stopped instance, exclude `secrets/sessions.bin` to avoid restoring earlier sessions. Disable background notifications separately before handing a device to someone else.

## Before publishing

1. Inspect the file list, including hidden files and media. Review Git history and the contents of the SPK package. Build releases from an explicit list of source files in a clean checkout.
2. Run a secret scanner before the first commit, in CI and before each release. Add checks for private addresses, device names and connection strings. Review build logs separately. Do not rely solely on `.gitignore` or [GitHub push protection](https://docs.github.com/en/code-security/concepts/secret-security/push-protection).
3. Confirm that the tests run without real cameras. Review the licenses for the code, icons, fonts and multimedia dependencies before publication.
4. If a secret enters Git history, stop publication, revoke or rotate the secret and scan the entire history again.
