#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Text(pub &'static str, pub &'static str);

impl Text {
    pub fn get(self, vietnamese: bool) -> &'static str {
        if vietnamese { self.1 } else { self.0 }
    }
}

pub const DEVICE_READY: Text = Text("Device ready to connect!", "Thiết bị sẵn sàng kết nối!");
pub const CONNECTING: Text = Text("Connecting…", "Đang kết nối…");
pub const CONNECTED: Text = Text("Connected", "Đã kết nối");
pub const DISCONNECTING: Text = Text("Disconnecting…", "Đang ngắt kết nối…");
pub const WAITING_FOR_VIDEO: Text = Text("Waiting for iPhone video…", "Đang chờ hình từ iPhone…");
pub const PREVIEW_FAILED: Text = Text("Could not open the preview.", "Không mở được cửa sổ chiếu.");
pub const WAITING_FOR_TRUST: Text = Text("Unlock your iPhone or tap Trust to connect.", "Hãy mở khóa iPhone hoặc chọn Tin cậy để kết nối.");

pub fn capture_error(wifi: bool, error: &str) -> Text {
    let reason = error.to_ascii_lowercase();
    if wifi {
        if reason.contains("lan adapter") {
            Text("Connect the PC and iPhone to the same network.", "Cho PC và iPhone vào cùng mạng.")
        } else if reason.contains("airplay port") {
            Text("AirPlay port unavailable. Close other receivers.", "Cổng AirPlay bận. Hãy đóng bộ nhận khác.")
        } else {
            Text("Could not start AirPlay. Check the network.", "Không mở được AirPlay. Hãy kiểm tra mạng.")
        }
    } else if reason.contains("trust was declined") {
        Text("Trust was declined. Tap Connect to try again.", "Bạn đã từ chối tin cậy. Bấm Kết nối để thử lại.")
    } else if reason.contains("trust") || reason.contains("unlock") || reason.contains("passwordprotected") {
        WAITING_FOR_TRUST
    } else {
        Text("Could not connect. Reconnect the cable and retry.", "Không kết nối được. Rút cắm lại cáp rồi thử lại.")
    }
}

pub fn usb_transport_lost(error: &str) -> bool {
    let reason = error.to_ascii_lowercase();
    ["hasn't attached", "was disconnected", "not connected", "no device", "device disappeared"]
        .iter().any(|part| reason.contains(part))
}

pub fn usb_capture_error(error: &str, usb_attached: bool) -> Text {
    let reason = error.to_ascii_lowercase();
    if reason.contains("usb configuration") || reason.contains("usb reconnection failed")
        || reason.contains("usb driver cannot reconnect")
    {
        Text("Unlock your iPhone, then click Connect to retry USB.", "Hãy mở khóa iPhone rồi bấm Kết nối để thử lại USB.")
    } else if usb_attached && !usb_transport_lost(&reason) && !reason.contains("trust")
        && !reason.contains("unlock") && !reason.contains("passwordprotected")
    {
        DEVICE_READY
    } else {
        capture_error(false, error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_mirror_can_retry_if_usb_is_ready() {
        assert_eq!(usb_capture_error("The device has not sent video.", true), DEVICE_READY);
        assert_ne!(usb_capture_error("The device has not sent video.", false), DEVICE_READY);
        assert_ne!(usb_capture_error("The device was disconnected.", true), DEVICE_READY);
        assert_eq!(usb_capture_error("PasswordProtected", true), WAITING_FOR_TRUST);
    }

    #[test]
    fn a_stalled_usb_configuration_is_not_a_trust_prompt() {
        let error = usb_capture_error("The iPhone USB configuration is stalled.", true);
        assert_ne!(error, WAITING_FOR_TRUST);
        assert!(error.get(true).contains("thử lại USB"));
        assert_eq!(usb_capture_error("The iPhone is locked. Unlock it.", true), WAITING_FOR_TRUST);
    }
}

pub fn driver_error(error: &str, removing: bool) -> Text {
    let reason = error.to_ascii_lowercase();
    if reason.contains("permission was not granted") {
        Text("Administrator request cancelled.", "Đã hủy cấp quyền quản trị.")
    } else if reason.contains("259") {
        Text("Another app is using the iPhone.", "Ứng dụng khác đang dùng iPhone.")
    } else if reason.contains("restart") || reason.contains("unplug") {
        Text("Reconnect the iPhone and retry.", "Rút cắm lại iPhone rồi thử lại.")
    } else if removing {
        Text("Driver removal failed. Reconnect the iPhone and try again.", "Chưa gỡ được driver. Rút cắm lại iPhone rồi thử lại.")
    } else {
        Text("Driver installation failed. Reconnect the iPhone and try again.", "Chưa cài được driver. Rút cắm lại iPhone rồi thử lại.")
    }
}
