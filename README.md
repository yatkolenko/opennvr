# OpenNVR

OpenNVR is an independent project to build a local network video recorder in Rust for Synology DSM. The first release aims to preserve the original video quality and resume recording automatically after network or power outages. The planned deployment uses a single SPK package without Docker. Phones and computers will share a responsive web interface.

**OpenNVR is in the design phase.** No working server or installable package is available yet.

## Getting started

1. [Architecture and development plan](docs/plan.md)
2. [Failure recovery and acceptance tests](docs/reliability.md)
3. [Interface requirements](docs/interface.md)
4. [Data handling and publication guidelines](SECURITY.md)

The first testable build must record a test stream without internet access, recover from an interruption and open the recovered recording after a restart. The test uses synthetic video with a frame counter. You can develop OpenNVR without real camera addresses or access to cameras.
