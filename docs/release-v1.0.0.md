Mirror your iPhone or iPad to Windows over USB or AirPlay. The app opens a dedicated preview window for Discord or OBS and lets you play device audio on your PC.

## USB and AirPlay fixes

- Detects when Windows requires a restart or blocks the USB driver, and can load the bundled USB library when the system copy is unavailable.
- Recovers a single USB device whose serial descriptor is temporarily unavailable, with a check against the device Windows reports.
- Waits for the first-time Trust reply and can repair a stale pairing when you retry.
- Limits queued AirPlay frames and resumes from a recent keyframe when the PC falls behind.

## Download

| Asset | Purpose |
| --- | --- |
| **iPhone-Mirror-1.0.0-Setup-x64.exe** | Windows 10 or 11 x64 installer. Creates Desktop and Start Menu shortcuts. |
| **iPhone-Mirror-1.0.0-Source.zip** | Corresponding source code, build scripts, and third-party license information. |
| **SHA256SUMS.txt** | SHA-256 checksums for both downloads. |

## Connect

- **USB.** Use a data cable and unlock the device. Select **Get driver** in iPhone Mirror if prompted, approve it on Windows, and restart if the app asks you to. Then select **Connect**.
- **Wi-Fi.** Put both devices on the same network. Select **WIFI → Connect** in the app, then choose its AirPlay name under **Screen Mirroring** on the device.

Tested installation, reinstallation, both shortcuts, and removal on Windows. USB and AirPlay preview were verified on an iPhone 13. The Windows installer is unsigned.

## Tiếng Việt

Trong **Assets**, tải **iPhone-Mirror-1.0.0-Setup-x64.exe** để cài. Với USB, bấm **Tải driver** trong app nếu được yêu cầu. Với Wi-Fi, chọn **Phản chiếu màn hình** trên iPhone và chọn tên AirPlay trong app.
