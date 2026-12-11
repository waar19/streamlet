<p align="center">
  <img src="docs/streamlet-icon.png" width="128" height="128" alt="Streamlet icon">
</p>

<h1 align="center">Streamlet</h1>

<p align="center">
  <b>Go live everywhere at once from Ubuntu.</b><br>
  A native streaming app written in Rust, ported to Linux.
</p>

<p align="center">
  <a href="https://github.com/waar19/streamlet/releases/latest"><b>Download for Ubuntu</b></a>
  &nbsp;·&nbsp;
  <a href="docs/GUIDE.md">Guide</a>
  &nbsp;·&nbsp;
  <a href="docs/DEVELOPMENT.md#linux-work-in-progress">Build from source</a>
</p>

<p align="center">
  <img src="docs/streamlet-screenshot.png" alt="Streamlet's main window with an empty scene, the sources, the audio mixer and the destinations">
</p>

Based on Midulive by midudev (https://github.com/midudev/midulive). Streamlet is a modified version that runs on Linux; it is not the official Midulive and midudev does not endorse it.

## Features

- **Multistream** to YouTube, Twitch, Kick, Instagram, TikTok, X, Facebook or any RTMP server. Encoded once, sent everywhere; a dropped destination reconnects on its own.
- **Horizontal and vertical at the same time**: a second 9:16 canvas with its own layout for TikTok, Instagram and YouTube Shorts.
- **Twitch and YouTube built in**: sign in and the stream key sets itself. Both chats in one panel, and the stream title and category without leaving the app.
- **Sources**: screens and windows (through the system's screen picker, on Wayland or X11), cameras, microphones, system audio, images, video files, text, countdowns and on-screen chat.
- **Hardware encoding** with NVENC (NVIDIA) or VA-API (AMD, Intel), and x264 when there is no hardware encoder. H.264 or HEVC.
- **Recording** to MP4 straight from the stream, no second encode.
- In **English and Spanish**.

Not on Linux yet: web page sources and camera background removal.

## Install

Download `streamlet_…_amd64.deb` from [Releases](https://github.com/waar19/streamlet/releases/latest) and install it:

```sh
sudo apt install ./streamlet_*_amd64.deb
```

`apt` also installs the GStreamer plugins, PipeWire and the screen-sharing portal the app needs. The package in Releases is for Ubuntu 26.04 or later (x86-64). On an older release, build the package yourself, and it works on that release:

```sh
git clone https://github.com/waar19/streamlet && cd streamlet
./scripts/package-deb.sh
sudo apt install ./dist/streamlet_*.deb
```

To run it without installing, see [Development](docs/DEVELOPMENT.md#linux-work-in-progress). Signing in to Twitch or YouTube needs your own app credentials in `.env.local`: see [Platform credentials](docs/DEVELOPMENT.md#platform-credentials).

## Thanks

To midudev, who wrote Midulive and shared it as free software: Streamlet is that work carried over to Linux. And to [OBS Studio](https://obsproject.com) and everyone who has built it over the years, for making live streaming free and open for everyone.

## License

Streamlet is free software under the [GNU GPL v3](LICENSE), with Midulive's two [additional terms](NOTICE.md):

- **Credit**: anything built from it must say *"Based on Midulive by midudev"* in its About window.
- **Name and icon**: modified versions need their own name and icon. See [TRADEMARKS.md](TRADEMARKS.md).

Third-party notices are in [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md). Platform logos are trademarks of their owners.
