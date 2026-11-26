<p align="center">
  <img src="assets/iphone-mirror.png" width="64" height="64" alt="iPhone Mirror icon">
</p>

<h1 align="center">iPhone Mirror</h1>

<p align="center">
  Mirror an iPhone or iPad to Windows over USB or AirPlay.<br>
  Share the dedicated preview window in Discord or OBS and play device audio on your PC.
</p>

<p align="center">
  <a href="#download">Download</a> · <a href="#quick-start">Quick start</a> · <a href="#vietnamese">Tiếng Việt</a> · <a href="#build-from-source">Build from source</a>
</p>

<p align="center">
  <img src="docs/iphone-mirror.jpg" width="372" height="306" alt="iPhone Mirror in Wi-Fi mode with an AirPlay name field, an audio slider and a Connect button">
</p>

## Download

Open the repository’s **Releases** page, select **iPhone Mirror 1.0.0**, and download **iPhone-Mirror-1.0.0-Setup-x64.exe** from **Assets**. The installer creates Desktop and Start Menu shortcuts.

Requires **Windows 10 version 1809 or later, or Windows 11**, on x64. If your edition of Windows lacks Media Foundation, install the Windows Media Feature Pack for video playback.

## Quick start

### USB

1. Plug your iPhone or iPad in with a data cable and unlock it.
2. If **Get driver** appears, select it and approve the Windows prompt. Restart Windows if the app asks you to. Tap **Trust** on the device if prompted.
3. Select **Connect** in iPhone Mirror.

### Wi-Fi

1. Connect the PC and the device to the same Wi-Fi network.
2. In iPhone Mirror, select **WIFI**, check the AirPlay name, and select **Connect**.
3. On the device, open **Control Center → Screen Mirroring** and choose that AirPlay name.

In Discord or OBS, select **iPhone Mirror Preview** as the window to share. Use the app’s **Audio** toggle and volume slider to control playback.

## Vietnamese

- **Cài đặt.** Vào **Releases → Assets** và tải **iPhone-Mirror-1.0.0-Setup-x64.exe**. Bộ cài tạo lối tắt trên Desktop và Start Menu.
- **USB.** Cắm cáp dữ liệu và mở khóa iPhone. Nếu thấy **Tải driver**, bấm nút đó và xác nhận trên Windows. Chọn **Tin cậy** trên iPhone nếu được hỏi, rồi bấm **Kết nối** trong app.
- **Wi-Fi.** Cho hai thiết bị vào cùng mạng. Trong app, chọn **WIFI → Kết nối**. Trên iPhone, mở **Trung tâm điều khiển → Phản chiếu màn hình** rồi chọn tên AirPlay đang hiện trong app.
- **Chia sẻ màn hình.** Chọn cửa sổ **iPhone Mirror Preview** trong Discord hoặc OBS. Bấm **EN / VI** để đổi ngôn ngữ.

## Build from source

Install Rust with the MSVC toolchain and Visual Studio Build Tools with the C++ desktop workload and Windows SDK. Run `Build iPhone Mirror.cmd` to build the portable executable.

For the installer and release assets, use Inno Setup 6.7.3 or later and run the build script in PowerShell. Replace the compiler path with your local installation path.

```powershell
.\installer\build.ps1 -Compiler 'C:\Program Files (x86)\Inno Setup 6\ISCC.exe'
```

The GitHub release assets are written to `dist/github/`. Run the tests from an x64 developer shell.

```powershell
cargo test --workspace --release --locked
```

## Report an issue

When opening an issue, include the iPhone Mirror version, Windows and iOS versions, whether you used USB or Wi-Fi, and the steps to reproduce the problem.

## License

[GPL-3.0-only](LICENSE). [Third-party notices](THIRD-PARTY.md) document the ZenLink code and the other components used by iPhone Mirror.
