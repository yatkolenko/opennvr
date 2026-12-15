# OpenNVR package for DSM

These scripts build an unsigned SPK for DSM 7.2.2 and later. The target [x86_64 platform group](https://help.synology.com/developer-guide/appendix/platarchs.html) includes Apollolake. Verify compatibility with your specific NAS model in a test environment.

## Build the package

Start from a clean checkout with no local settings or recordings. On the build machine, install Rust with the `x86_64-unknown-linux-musl` target, Zig 0.14.1, Bash and Python 3.9 or later with `resvg-py`. Python and the build tools are only required on the build machine. Run the following commands from the repository root. Once Cargo has downloaded the dependencies, you can set `CARGO_NET_OFFLINE=true` for offline builds.

```sh
rustup target add x86_64-unknown-linux-musl
python3 packaging/test_package.py -v
packaging/cross.sh
python3 packaging/notices.py --output dist/NOTICE.txt
python3 packaging/build.py \
  --binary target/x86_64-unknown-linux-musl/release/opennvr \
  --notices dist/NOTICE.txt --build-number 1 --output dist/OpenNVR.spk
python3 scripts/check-public.py --history --file dist/NOTICE.txt \
  --file target/x86_64-unknown-linux-musl/release/opennvr
```

The default package accepts H.264. For H.265, build the [decoder libraries](hevc/README.md), set `OPENNVR_HEVC_DIR` to the `linux` directory and use these two commands in place of the compilation and license notice commands above.

```sh
packaging/cross.sh --features hevc
python3 packaging/notices.py --hevc-dir "$OPENNVR_HEVC_DIR" --output dist/NOTICE.txt
```

Increment the build number for every update. The build script checks the architecture, verifies that the executable has no dynamic loader, generates icons from `ui/icon.svg`, packages the files on the allowlist and prints the SHA-256 checksum. Before distribution, inspect both archives and check the binary for local paths.

```sh
tar -tvf dist/OpenNVR.spk
tar -xOf dist/OpenNVR.spk package.tgz | tar -tzvf -
```

`NOTICE.txt` includes the licenses for dependencies listed in `Cargo.lock`, the Rust standard library and Zig libraries. The script reads the workspace licenses for [retina](https://github.com/scottlamb/retina/blob/2b6b7fe0a6f6a5bf69d5e9c8d4fd785ccd090873/LICENSE-MIT.txt) and [mp4ra-rust](https://github.com/dholroyd/mp4ra-rust/blob/3fc2d3a508b7867f3aa981ca902b24260fb0223f/LICENSE-MIT) from `packaging/licenses`. For hex-slice, it uses the MIT license declaration and author listed in the manifest. For the OpenH264 wrappers, it uses BSD-2-Clause and the author listed in the README.

Review the H.264 licensing terms separately before distributing a binary package. [Cisco](https://www.openh264.org/faq.html) applies its patent agreement to its own binary module. OpenNVR builds the codec from source.

## Install on a test NAS

1. Generate a one-time code with `openssl rand -hex 16` and keep it until you create the owner account. Keep the code out of the package and repository.
2. Sign in to DSM over HTTPS. In Package Center, select **Manual Install**, choose the verified SPK and data volume, and enter the code. Enable the option to start the package after installation.
3. Open OpenNVR from the DSM menu or visit `/opennvr/` on the same HTTPS server. Enter the code and create a separate owner account. OpenNVR requires its own login even if you are signed in to DSM.
4. Use a test source to check live viewing, archive playback and recovery after a service restart. Package status reflects the state of the supervisor, which may be waiting for the volume or restarting the service. Check the final frames in the recording file itself.

The package uses a [dedicated account](https://help.synology.com/developer-guide/privilege/preface.html) and an [nginx rule for DSM](https://help.synology.com/developer-guide/resource_acquisition/web_config.html). The service listens only on `127.0.0.1:19864`. DSM blocks plain HTTP access to the application. You can use OpenNVR without exposing the DSM management interface to the internet.

## Use a dedicated HTTPS address

To access OpenNVR without specifying the DSM port, configure a reverse proxy to forward the root of a dedicated HTTPS site to `http://127.0.0.1:19864`. Use a valid certificate and keep the internal port closed to external networks. Record the rule’s previous destination before switching. After the change, verify that you can sign in, watch live video and play an archived clip. The DSM path `/opennvr/` remains available.

The browser restricts session cookies to the API path for the address you used to sign in. That path is `/api` at the site root and `/opennvr/api` on DSM. Sign in separately at each address.

## Upgrades and rollbacks

OpenNVR stores settings, keys and recordings in `instance` under the [persistent package directory](https://help.synology.com/developer-guide/integrate_dsm/fhs.html) `SYNOPKG_PKGVAR`. The upgrade and uninstall scripts leave these files in place. If the volume is unavailable, the supervisor checks again after five seconds. It waits the same interval before restarting a failed recorder process.

Before upgrading, stop the package and make a consistent backup of the entire `instance` directory, including secrets and video. Store the backup outside the installation directory and restrict access to it. In an isolated environment running the previous build, verify that you can read the backup and sign in. Then install the update over the existing package.

If you need to roll back, save all new recordings separately. Restore the previous build and its matching backup in a test environment. DSM may reject a direct downgrade. Repackage the previous code with a higher build number only after verifying schema compatibility or restoring the original state.

The packaging test simulates version changes in an isolated directory. Test the actual DSM procedure, backup restoration and archive integrity separately.
