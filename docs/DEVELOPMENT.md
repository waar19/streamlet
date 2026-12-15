# Development

Requires macOS 14 or later and stable Rust. A Linux port is in progress: see [Linux](#linux-work-in-progress).

```sh
cargo run --release          # run
cargo test                   # tests, including UI tests in a headless window (run them in debug)
./scripts/bundle.sh          # build dist/Midulive.app, sign it and install it in /Applications
./scripts/make-icon.py       # regenerate the pixel-art icon (resources/AppIcon.icns)
./scripts/licenses.sh        # regenerate THIRD_PARTY_LICENSES.md after changing dependencies
./scripts/release.sh 0.2.0   # publish a release (see below)
```

`bundle.sh` signs with the **Developer ID Application** certificate in your keychain, or else the first code-signing identity (or `MIDULIVE_SIGN_IDENTITY`), so macOS keeps camera, mic and screen permissions between builds. If Midulive is open, the new build is installed as soon as you quit it.

## Linux (work in progress)

The Linux port captures, composites, encodes, streams and records. It runs on Ubuntu (Wayland or X11). Tested on Ubuntu 26.04 with an AMD Radeon 780M and an NVIDIA RTX 4060.

What works:

- Cameras (V4L2), screens and windows (the xdg-desktop-portal ScreenCast portal and PipeWire), the microphone and system audio (PipeWire), and images.
- A GPU compositor with wgpu (Vulkan, or OpenGL without it), with the same layers and effects as the Metal one (except the ones listed below), and the preview.
- Text, countdowns, the highlighted chat message, the chat feed and Twitch alerts, with the system fonts and color emoji.
- Video files as sources, decoded with NVDEC or VA-API when the GPU supports the codec, with their audio in the mix.
- H.264 and HEVC encoding with NVENC, VA-API (AMD, Intel) or x264, AAC with FFmpeg's encoder, and streaming (RTMP, Enhanced RTMP) and recording (MP4).

Not yet: browser sources, background removal, and zero-copy encoding (frames go through system memory).

```sh
sudo apt install build-essential pkg-config libxcb1-dev libxkbcommon-dev libxkbcommon-x11-dev libfontconfig-dev libfreetype-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev \
  gstreamer1.0-plugins-good gstreamer1.0-plugins-ugly gstreamer1.0-plugins-bad gstreamer1.0-plugins-extra \
  gstreamer1.0-libav gstreamer1.0-pipewire
cargo run
```

Which package each piece needs at run time:

| Piece | GStreamer element | Package |
| --- | --- | --- |
| Camera | `v4l2src`, `jpegdec` | gstreamer1.0-plugins-good |
| Screen, window, microphone | `pipewiresrc` | gstreamer1.0-pipewire |
| System audio | `pulsesrc` | gstreamer1.0-plugins-good |
| AAC | `avenc_aac` | gstreamer1.0-libav |
| NVENC | `nvh264enc`, `nvh265enc` | gstreamer1.0-plugins-bad |
| VA-API | `vah264enc`, `vah265enc` | gstreamer1.0-plugins-extra (gstreamer1.0-plugins-bad on older releases) |
| x264 | `x264enc` | gstreamer1.0-plugins-ugly |

`cargo run -- --selftest --list` prints the cameras and the detected video hardware. `cargo run -- --selftest rtmp://127.0.0.1:1935/live key --secs 10` streams a test scene and records it; add `--software` for x264 or `--hevc` for HEVC. To receive the stream locally: `ffmpeg -listen 1 -i rtmp://127.0.0.1:1935/live/key -c copy out.flv`.

The tests that need a camera, a microphone or a GPU are ignored by default. Run them on your machine with `cargo test -p midulive-platform -- --ignored --nocapture` and `cargo test --bin midulive -- --ignored composes_a_camera camera_reaches linux_encodes`. The video file tests write their own short MP4 with GStreamer (`x264enc`, `avenc_aac`), so they run without ignoring. `captures_a_screen_and_reopens_without_asking` opens the desktop's screen picker, so someone has to choose a screen.

How it is split:

- `crates/platform/src/linux/` has the same API as the macOS modules the rest of the app uses (process info, CPU-memory pixel buffers, display and mouse stubs), plus the Linux-only modules:
  - `camera`: lists V4L2 capture devices (the id is their name in `/dev/v4l/by-id`, which stays the same across reboots) and captures with GStreamer. It picks the camera mode that best fits the canvas height and frame rate, decodes MJPEG and converts to NV12.
  - `screencast`: asks the portal for a screen or a window and receives it from PipeWire in BGRA. Wayland apps can't list screens or windows: the app offers one entry per connected monitor and one to pick a window, and the desktop shows its own picker. The portal's restore token is saved per source in `screencast-tokens.json`, next to the settings, so the next time it reopens without asking. To capture another window, the window source's properties have a "Choose another window…" button: it gives the source a new id, which has no token, so the desktop asks again (on macOS the same row is a list of the open windows). Tests never open the portal.
  - `audio_capture`: lists microphones (their PipeWire `node.name` is the id) through one long-lived device monitor, and captures the microphone or the default output's monitor (system audio) as 48 kHz stereo float. Since GStreamer 1.28 the monitor starts its providers on a thread of its own, so it waits until they are started before listing: listing earlier makes the PipeWire provider run `probe` alongside `start`, which corrupts its listener on the `default` metadata and crashes the PipeWire thread on the next metadata change (turning on system audio, for one).
  - `aac`: AAC-LC with `avenc_aac`. Blocks are pushed through a pad of its own on the caller's thread, so packets come out before `encode` returns, as with AudioToolbox.
  - `video_encode`: H.264/HEVC with NVENC, VA-API or x264, in that order of preference. Each one is tried once with a short test encode, since an installed element doesn't mean the driver supports the codec. Output is Annex-B with no B-frames, and keyframes are forced by the app. Frames are lent to GStreamer without copying them: one memory per plane plus a `VideoMeta`, kept alive by the frame's reference count (frames never change once shared).
  - `av`: reads video files, as AVAssetReader does on macOS. `Asset` looks at the file without decoding the picture (duration, tracks, size, and the rotation of videos shot in portrait). Each `Reader` decodes from a given point, as fast as it's read. It uses `decodebin3`, which picks NVDEC or VA-API and negotiates system memory with the elements after it (`decodebin` would leave the picture on the GPU and stall). When one track's queue is full because nobody reads it yet, its samples are set aside so the file keeps moving. A video that loops rewinds the same reader, since starting NVDEC again takes a few tenths of a second.
  - `gpu_monitor`: reads each GPU once a second on a thread of its own, for the GPU panel: usage, NVENC/NVDEC usage, temperature, clock and power. AMD through sysfs (`gpu_busy_percent` and its `hwmon`), NVIDIA through NVML (`libnvidia-ml`, loaded at run time). The heat level comes from the degrees left before the GPU slows down (NVIDIA's T.Limit margin; for AMD, `temp1_crit` or 100 °C), not from NVIDIA's "SW Thermal Slowdown" flag, which laptops raise even when cold. A suspended GPU isn't read, so it isn't woken up. It also reads the power profile (`/sys/firmware/acpi/platform_profile`) to warn about power saver. Intel GPUs only show up in the list: their usage needs `perf`.
  - `hw`: finds the GPUs (`/sys/class/drm/renderD*`) and asks the drivers what they encode: NVENC through a test session on CUDA, VA-API through its profiles. `libva`, `libcuda` and `libnvidia-encode` are loaded at run time, so the app also opens without them.
- `src/engine/linux/` replaces the engine modules that need Apple frameworks with versions that keep the same API. `src/engine/mod.rs` picks them with `#[cfg_attr(not(target_os = "macos"), path = …)]`.
  - `compositor`: a port of the Metal compositor to wgpu and WGSL. Each layer is drawn straight into the Y and CbCr planes of the NV12 output (BT.709), and into BGRA for the preview. One GPU device is shared by the whole process and never destroyed: unloading the NVIDIA driver while its threads still run corrupts memory.
  - `cards`: draws text sources, countdowns, the highlighted chat message, Twitch alerts and the chat feed's messages, with the same sizes and layout as on macOS (change both together). Text is shaped and drawn with cosmic-text, GPUI's text library on Linux. fontdb doesn't read fontconfig's aliases, so the module picks the families itself (Noto Sans, Noto Serif, Ubuntu Sans Mono, and Ubuntu for the rounded design). It also snaps each weight to one the family has, and sends emoji to Noto Color Emoji. `chat_feed` and `twitch_alerts` are copies of the macOS modules of the same name.
  - `video_encoder`: turns the Annex-B output into what FLV needs (length-prefixed NAL units and an `avcC`/`hvcC` record built from the SPS/PPS/VPS). It keeps a copy of the macOS keyframe clock, so change both together.
  - `devices`: cameras, screens, windows, microphone and system audio.
  - `media`: plays a video source with `platform::av`. It is a copy of the macOS module, with the same clock, loop, pause and the same rule of not decoding the picture while nobody uses it (change both together).
  - `browser` and `segment` are still empty.
- The app exits with `_exit` on Linux, after flushing the log. Otherwise the GPU drivers tear down in their exit handlers while the compositor thread may still be using them. In tests, an exit hook waits for the compositor's current frame and then stops it from touching the GPU.
- Settings live in `~/.config/<name>/config.json` and the log in `~/.local/state/<name>/midulive.log`, where `<name>` is the app's name (see "Name and brand" below). A build with its own name copies Midulive's settings the first time it starts, if there are any.
- Everything else (RTMP, FLV, MP4 recording, output fan-out, audio mixer, Twitch, YouTube, settings, UI) is shared.

### Name and brand

The name, the identifier and the source repository the app is built with come from `brand.env` (read by `build.rs`; the environment wins over it). Without that file it builds as Midulive. A modified version that is given to others needs its own name, icon and identifier, and keeps the "Based on Midulive by midudev" notice (NOTICE.md, TRADEMARKS.md). This fork builds as **Streamlet** (`io.github.waar19.streamlet`).

- In code, `APP_NAME`, `APP_ID` and `APP_REPO` (`src/main.rs`). Fixed texts use `concat!("…", app_name!(), "…")` inside `tr`, and formatted ones use `{APP_NAME}`. Key binding contexts and test texts keep "Midulive".
- When the name isn't Midulive (`is_derived()`), the About window shows the attribution notice, says it's not the official version and links to the original. Its source code links point to `APP_REPO`.
- The name also goes into the settings and log folders, recordings, the RTMP/FLV encoder tags, the HTTP User-Agent and PipeWire's client name.
- The macOS bundle (`Info.plist`, `bundle.sh`) isn't branded yet.

### Ubuntu package

`./scripts/package-deb.sh` builds the release and packs it as `dist/PACKAGE_X.Y.Z_ARCH.deb`, with its SHA-256 next to it. `PACKAGE` and the executable are the app's name in lowercase (`streamlet` in this fork). Install it with `sudo apt install ./dist/PACKAGE_X.Y.Z_ARCH.deb`, which also pulls in the GStreamer plugins, PipeWire and the portal the app needs. It needs `dpkg-dev` and `python3-pil`, and works on the Ubuntu release it was built on and later ones (it depends on that release's glibc).

- The binary needs no files next to it: icons, fonts and the emoji table are built in. The package adds the launcher and the AppStream data (`packaging/linux/<APP_ID>.desktop` and `.metainfo.xml`), the icon in the hicolor sizes and the license files. The icon is `packaging/linux/<APP_ID>.png` if it exists (Streamlet's comes from `scripts/make-linux-icon.py`), otherwise Midulive's `resources/AppIcon.icns`.
- The main window's `app_id` (`APP_ID`) has to match the launcher's file name. That is how GNOME shows the icon in the dock and groups the window with its launcher. On X11 it is also the `WM_CLASS`.
- `Depends` is the libraries `dpkg-shlibdeps` finds plus what is loaded at run time (the plugins in the table above, `libvulkan1`, `xdg-desktop-portal`). NVENC and VA-API are `Recommends`: x264 covers a machine without them.
- The Twitch Client ID is built in from the environment or `.env.local`, as on macOS. Without it the package still works: each user pastes the Client ID of their own Twitch app in Settings → Stream → Twitch.

Next steps: zero-copy encoding from the GPU, browser sources and background removal.

## Platform credentials

Twitch, YouTube and Kick sign-in need OAuth apps of your own, registered once by whoever publishes the build: with them built in, users only click **Connect**. They are not in the code, so a fork can't present itself as this app. Put them in `.env.local` (ignored by git); `build.rs` embeds them at compile time:

```sh
MIDULIVE_TWITCH_CLIENT_ID=...
MIDULIVE_YOUTUBE_CLIENT_ID=...
MIDULIVE_YOUTUBE_CLIENT_SECRET=...
MIDULIVE_KICK_CLIENT_ID=...
MIDULIVE_KICK_TOKEN_URL=https://<your-worker>.workers.dev/token
```

Environment variables with the same names work too, at build time or at run time. If you create `.env.local` after a build, `touch build.rs`.

A build without them still signs in: Settings → Stream asks for the Twitch Client ID (an app of type “Public”, category “Broadcasting Suite”, redirect `http://localhost`) and for the YouTube OAuth client. A built-in value always wins over a pasted one.

- **Twitch**: register an app at [dev.twitch.tv/console/apps](https://dev.twitch.tv/console/apps) with client type **Public** (`http://localhost` works as redirect URL). Sign-in uses the OAuth device code flow.
- **Kick**: register an app at kick.com → Settings → Developer with redirect URL `http://localhost:51847/callback` and the scopes `user:read channel:read channel:write chat:write`. Kick needs the app's secret to sign in, so the secret never goes in the build: deploy the small token server in [`server/kick-token`](../server/kick-token/README.md) (a Cloudflare Worker that holds it) and set `MIDULIVE_KICK_TOKEN_URL` to it. Without both Kick values, users paste their own Kick app (ID and secret) in Settings → Stream.
- **YouTube**: create an OAuth client of type **Desktop app** in [Google Cloud Console](https://console.cloud.google.com/apis/credentials), enable **YouTube Data API v3** and add your account as a test user. The secret of a desktop client is not confidential. It can also be set in **Settings → Stream**. The live chat is polled (5 quota units per request, 10,000 a day by default): every 4 s while busy, up to 12 s when quiet.

## Releases

**Streamlet (Windows and Linux):** follow [PUBLICAR.md](PUBLICAR.md) (in Spanish), which covers the builds, the file names and the tag the updater looks for. The rest of this section is about Midulive on macOS and doesn't apply to Streamlet.

```sh
./scripts/release.sh 0.2.0       # build, sign, notarize and publish v0.2.0
./scripts/release.sh --dry-run   # only build and zip the current version in dist/
```

Releases are built and signed on the maintainer's Mac. No signing certificate or notarization key is stored on GitHub, and no CI builds releases.

`release.sh` commits `chore(release): v0.2.0` and runs `scripts/package.sh`, which signs the app with the hardened runtime, notarizes it and staples the ticket. It then pushes the commit with the tag `v0.2.0` and creates the GitHub release with `Midulive-X.Y.Z-macos-arm64.zip`, its SHA-256 and notes grouped from the conventional commits since the previous tag. Last, it points the Homebrew cask in [midudev/homebrew-tap](https://github.com/midudev/homebrew-tap) (`Casks/midulive.rb`) to the new version and its SHA-256. If anything fails before the push, it undoes the release commit.

It needs, on that Mac:

- The **Developer ID Application** certificate, with its private key, in the login keychain.
- notarytool credentials in the keychain, saved once from an App Store Connect API key of the same team (the `.p8` can be deleted afterwards):

  ```sh
  xcrun notarytool store-credentials midulive --key AuthKey_XXXXXXXXXX.p8 --key-id XXXXXXXXXX --issuer <issuer-id>
  ```

  To use another profile name, set `MIDULIVE_NOTARY_PROFILE`.
- `MIDULIVE_TWITCH_CLIENT_ID` in `.env.local` (see above), and `gh` signed in with push access to `midudev/homebrew-tap`.

Without the certificate or the profile, `--dry-run` still builds an ad-hoc signed app, but `release.sh` refuses to publish it.

## Diagnostics

The app logs to `~/Library/Logs/Midulive/midulive.log` (`MIDULIVE_LOG_DIR` to change it): streams starting and stopping, every destination's connections and reconnections, adaptive bitrate changes, devices and captures that reopen, and the exact thread and location of a crash. `MIDULIVE_CONFIG_DIR` uses an alternative settings folder.

`MIDULIVE_FAULTS` simulates failures to rehearse recovery (seconds after each capture starts; each happens once): `screen-stop`, `camera-stall`, `mic-stall`.

```sh
open -n -a /Applications/Midulive.app --env MIDULIVE_FAULTS=screen-stop=15,camera-stall=20,mic-stall=25
```

End-to-end test without the UI (composites, encodes, records and streams):

```sh
cargo run -- --selftest --secs 5 rtmp://127.0.0.1:1935/live
cargo run -- --selftest --list    # detected displays, windows, cameras and microphones
MIDULIVE_FRAME_TIMINGS=1 cargo run --release -- --selftest --1080p60 --secs 10   # per-frame timings
```

Selftest options: `--hevc`, `--software`, `--flv`, `--camera`, `--mic`, `--display`, `--window <id>`, `--video <path>`, `--browser <url>`, `--effects`, `--remove-bg`, `--vertical`, `--late-vertical`, `--preview-vertical`, `--transition`, `--snapshot <file.png>`.

Long-running tests:

```sh
cargo test --locked day_long_recording -- --ignored                        # 26 h of accelerated recording index
cargo test --locked repeated_publications_release_native_sessions -- --ignored   # 50 stream/record start-stops
cargo test --release ui_frame_costs -- --ignored --nocapture               # CPU per window repaint
```

## How it stays light

- Capture, compositing, preview and encoding share the same IOSurface buffers: video never goes through the CPU. The Metal compositor writes NV12, the format the encoder takes.
- An unchanged scene isn't recomposited; a still web page doesn't count as a change.
- Expensive work only exists while used: the vertical encoder, person segmentation and each web page. With no preview, stream or recording, screen capture drops to 1 fps and the camera eventually stops.
- The preview renders at its on-screen size and pauses when the window is hidden. Window panels are cached views, so neither preview frames nor meters rebuild them (`vendor/gpui-pre` carries two GPUI performance patches, see its `MIDULIVE.md`).
- Text, countdowns and chat messages are rasterized with CoreGraphics, off the compositing thread.
- Own RTMP/RTMPS client and MP4/FLV muxers, no ffmpeg. Each destination writes straight from the shared packet buffer.
- Chat clients and dropped destinations sleep until there is something to do.

## Architecture

```
src/
  config.rs            persistent settings (scenes, sources, destinations, output)
  i18n.rs              English / Spanish UI text
  engine/
    core.rs            compositing thread (two canvases, transitions), encoding, adaptive bitrate, stats
    compositor.rs      Metal → NV12 compositing (masks, borders, shadows, person cutout)
    segment.rs         background removal with Vision
    browser.rs         browser source (offscreen WKWebView)
    devices.rs         ScreenCaptureKit (screen, window, audio) and AVFoundation (camera, mic)
    video_encoder.rs   VideoToolbox (H.264 / HEVC)
    enhanced.rs        Twitch Enhanced Broadcasting (multitrack Enhanced RTMP)
    audio.rs           mixer and AAC (AudioToolbox)
    rtmp.rs, flv.rs    RTMP(S) client, FLV / AMF0
    output.rs          multistream fan-out with reconnection
    recorder.rs        MP4 / FLV recording
  twitch/              OAuth (device code), Helix API, IRC chat, chat commands
  youtube/             OAuth (PKCE, local port), Data API, chat polling
  ui/                  GPUI interface
vendor/gpui-pre/       GPUI 0.3.12 with performance patches (see its MIDULIVE.md)
crates/platform/       safe wrappers over macOS frameworks: all `unsafe` FFI lives here
```

The app crate has no `unsafe` code: `src/main.rs` declares `#![forbid(unsafe_code)]`. Everything that needs it (C calls, Objective-C methods `objc2` doesn't cover yet, delegates, `CVPixelBuffer` memory) lives in `crates/platform`, with a `SAFETY` comment on every block (`cargo clippy -p midulive-platform -- -W clippy::undocumented_unsafe_blocks`).

## Translations

Every visible string carries both languages next to the code that uses it: `tr("Escenas", "Scenes")` for fixed text and `trf!("{n} fuentes", "{n} sources")` for formatted text. Tests run in Spanish. Logs and the `--selftest` / `--import-obs` command-line output are not translated.

## Third-party licenses

[`THIRD_PARTY_LICENSES.md`](../THIRD_PARTY_LICENSES.md) lists the licenses of every Rust crate in the app, the Lucide icons (ISC) and the trademark notice for platform logos; `bundle.sh` copies it into the app. Regenerate it with `./scripts/licenses.sh` (needs `cargo install --locked cargo-about --features cli`). `vendor/gpui-pre` is a copy of GPUI (Apache-2.0) with the changes described in its `MIDULIVE.md`.
