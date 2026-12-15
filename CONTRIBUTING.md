# Contributing to OpenNVR

Open a pull request from a fork and target `main`. Describe the problem, how you reproduced it and what you tested. The repository owner reviews changes to every path, including the review rules themselves.

## Before opening a pull request

1. Reproduce the problem with the [synthetic RTSP camera](tests/rtsp_fixture.py). Never publish deployment settings, camera URLs, recordings or screenshots from a real installation. See the [security policy](SECURITY.md).
2. Keep changes focused. Use English for code comments, documentation and [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/). The installed dashboard uses Russian labels. Keep the corresponding browser assertions and English demo translations in sync.
3. Run the [verification commands](README.md#verification) for the affected components. Include the build features and test results in your pull request. Note any checks you could not run.
4. Review the staged diff and run `python3 scripts/check-public.py`. Check the full branch with `python3 scripts/check-public.py --history` and `gitleaks git --redact --log-opts=--all` before pushing. Keep your local instructions and deployment files outside the commit.

## Recording and recovery changes

Use temporary directories and loopback streams. Never interrupt a production recorder, disconnect a live camera or fill a real archive volume for a test.

For changes to recording, recovery or storage, check decoded frames and timestamps as well as file presence. Test the final interrupted clip and the first clip after reconnect. Record reproducible results in the [verification report](docs/verification.md) and keep untested scenarios separate.
