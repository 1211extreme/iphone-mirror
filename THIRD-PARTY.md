# Third-party sources

iPhone Mirror's USB capture, Media Foundation/D3D11 decoding, WASAPI playback and Windows driver tooling retain code from ZenLink by Zenvy Zenshiro, tag v2.5.17 (commit `b41ecb04bce27e784c180ca2ad725c948b9b8926`). See [the upstream source and notices](https://github.com/zenvyzenshiro/zenlink/tree/v2.5.17) and [the GPL license](LICENSE).

The embedded libusb-win32 binaries are from version 1.2.6.0. See [libusb-win32 source and license](https://sourceforge.net/projects/libusb-win32/files/libusb-win32-releases/1.2.6.0/). USB capture also uses the [idevice](https://github.com/jkcoxson/idevice) library and the upstream QuickTime protocol implementation based on [quicktime_video_hack](https://github.com/danielpaulus/quicktime_video_hack).

The Wi-Fi receiver in `airplay/` adapts the same ZenLink release's AirPlay code and the playfair C sources derived from shairplay/UxPlay. The [playfair license](airplay/playfair/LICENSE.md) is included. The bundled AAC decoder is the release's `zlaac.dll`. Its wrapper and build scripts are in `airplay/zlaac/`, and it uses [FFmpeg 9.0.2 source](https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz) under LGPL-2.1-or-later. See the [upstream FFmpeg notices and build configuration](https://github.com/zenvyzenshiro/zenlink/blob/b41ecb04bce27e784c180ca2ad725c948b9b8926/ZenshiroDev/docs/THIRD_PARTY.md).

The Windows installer is built with [Inno Setup](https://jrsoftware.org/isinfo.php). Its [Vietnamese translation](installer/Vietnamese.isl) is by Memecoder, based on work by Vu Khac Hiep, Phung Tien Duong, and Le Duy Quang.

The AAC wrapper is loaded as a DLL. Its build scripts link the selected FFmpeg libraries into that DLL and record the configure flags. When distributing the Windows executable, provide the matching FFmpeg and libusb-win32 sources and notices alongside the binary. See the [FFmpeg distribution guidance](https://ffmpeg.org/legal.html) and [libusb-win32 1.2.6.0 source release](https://sourceforge.net/projects/libusb-win32/files/libusb-win32-releases/1.2.6.0/).
