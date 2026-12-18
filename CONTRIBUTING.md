# Contributing to OpenNVR

Open a pull request from a fork and target `main`. Describe the problem, how you reproduced it and what you tested. The repository owner reviews changes to every path, including the review rules themselves.

## Before opening a pull request

1. Reproduce the problem with the [synthetic RTSP camera](tests/rtsp_fixture.py). Never publish deployment settings, camera URLs, recordings or screenshots from a real installation. See the [security policy](SECURITY.md).
2. If you are contributing from a fork, use GitHub's noreply address for both Git email fields. The project also accepts the maintainer's published developer address. Keep changes focused. Use English for code comments, documentation and [Conventional Commits](https://www.conventionalcommits.org/en/v1.0.0/). The installed dashboard uses Russian labels. Keep the corresponding browser assertions and English demo translations in sync.
3. Run the [verification commands](README.md#verification) for the affected components. Include the build features and test results in your pull request. Note any checks you could not run.
4. Review the staged diff and run `python3 scripts/check-public.py`. Check the full branch with `python3 scripts/check-public.py --history` and `gitleaks git --redact --log-opts=--all` before pushing. Keep your local instructions and deployment files outside the commit.

## Recording and recovery changes

Use temporary directories and loopback streams. Never interrupt a production recorder, disconnect a live camera or fill a real archive volume for a test.

For changes to recording, recovery or storage, check decoded frames and timestamps as well as file presence. Test the final interrupted clip and the first clip after reconnect. Record reproducible results in the [verification report](docs/verification.md) and keep untested scenarios separate.

## Review

Discuss larger changes in an issue before implementation. Dmytro Yatkolenko reviews outside contributions and decides which changes to merge after the checks pass. Use the [private reporting instructions](SECURITY.md) for security issues. Follow the [community guidelines](CODE_OF_CONDUCT.md).

## Contribution terms

Read the [license](LICENSE) before opening a pull request. Submit only changes you have the right to contribute. You retain your copyright and allow the maintainer to adapt and publish accepted work in the official project under the same terms. Identify any third-party code or assets and include their licenses.
