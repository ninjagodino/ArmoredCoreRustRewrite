//! Versus operator scan-detail camera presets (`param/opescancamera.bin`,
//! `OPERATOR_SCAN_CAMERA_ST`).
//!
//! The 360 builds this table only inside `VersusOperatorScene.cpp`
//! (`F:\Build\ACV2_root\ACV\Source\Scene\VersusOperatorScene.cpp`): the scan-detail dialog
//! setup `0x8272c448` loads `$(Data)\param\OpeScanCamera.bin` and builds the scan view
//! `0x8254fd60` / `0x8254b3b0`, which binds the `ParamFile` (`0x8254b0b8`).
//!
//! Row selection is `mode * 1000 + sub_id` (`0x8254ab20`: `mulli r11, r5, 0x3e8;
//! add r5, r11, r6`, then `0x829ed728` finds the row). Applying a row
//! (`0x8254b1e0` / `0x8254b100`) copies:
//! - `EyeAngleX` and `EyeAngleY` through `0x8371c0e8` = `0.01745329238474369` (`pi / 180`,
//!   i.e. authored in degrees, stored in radians),
//! - `EyeDist` unchanged (metres),
//! - `AtOffsetX/Y/Z` unchanged (metres).
//!
//! Only `EyeAngleX`, `EyeAngleY`, `AtOffsetX`, `AtOffsetY`, `AtOffsetZ` are read; the 360
//! consumer never touches `reserved`. The camera rig itself (`0x8254ae18`) eases toward the
//! applied values and builds its rotation from the two angles, so [`OperatorScanCameraPose`]
//! keeps them as separate radians rather than naming one yaw or pitch here.

use acvd_data::generated::camera::{OperatorScanCameraSt, PARAM_OPESCANCAMERA_BIN};
use acvd_data::find;

/// Row-id scale from the camera mode to the authored 1000-series (`0x8254ab20`).
pub const OPERATOR_SCAN_CAMERA_ROW_SCALE: u32 = 1000;
/// `0x8371c0e8`: authored degrees -> radians (`0.01745329238474369` = `pi / 180`).
pub const OPERATOR_SCAN_CAMERA_DEG_TO_RAD: f32 = std::f32::consts::PI / 180.0;

/// One `OPERATOR_SCAN_CAMERA_ST` row converted to runtime units, exactly as
/// `0x8254b1e0` / `0x8254b100` store it before the camera rig eases toward it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OperatorScanCameraPose {
    /// `EyeAngleX` at row `+0x0`, converted to radians (`0x8371c0e8`).
    pub eye_angle_x_rad: f32,
    /// `EyeAngleY` at row `+0x4`, converted to radians (`0x8371c0e8`).
    pub eye_angle_y_rad: f32,
    /// `EyeDist` at row `+0x8`, metres.
    pub eye_dist_m: f32,
    /// `AtOffsetX/Y/Z` at row `+0xc/+0x10/+0x14`, metres.
    pub at_offset_m: [f32; 3],
}

/// Row id requested by the scan view for `mode` and `sub_id` (`0x8254ab20`).
pub fn operator_scan_camera_row_id(mode: u32, sub_id: u32) -> u32 {
    mode.wrapping_mul(OPERATOR_SCAN_CAMERA_ROW_SCALE)
        .wrapping_add(sub_id)
}

/// Finds the authored row for `mode` / `sub_id` in `param/opescancamera.bin`.
pub fn operator_scan_camera_preset(mode: u32, sub_id: u32) -> Option<&'static OperatorScanCameraSt> {
    let id = operator_scan_camera_row_id(mode, sub_id);
    find(PARAM_OPESCANCAMERA_BIN, id).map(|row| &row.data)
}

/// Converts one row to the values the 360 scan view stores (`0x8254b1e0`, `0x8254b100`).
pub fn operator_scan_camera_pose(row: &OperatorScanCameraSt) -> OperatorScanCameraPose {
    OperatorScanCameraPose {
        eye_angle_x_rad: row.eye_angle_x * OPERATOR_SCAN_CAMERA_DEG_TO_RAD,
        eye_angle_y_rad: row.eye_angle_y * OPERATOR_SCAN_CAMERA_DEG_TO_RAD,
        eye_dist_m: row.eye_dist,
        at_offset_m: [row.at_offset_x, row.at_offset_y, row.at_offset_z],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `0x8254ab20` multiplies the mode by `0x3e8` before adding the sub id.
    #[test]
    fn row_id_is_mode_times_1000_plus_sub_id() {
        assert_eq!(operator_scan_camera_row_id(0, 1000), 1000);
        assert_eq!(operator_scan_camera_row_id(0, 1011), 1011);
        assert_eq!(operator_scan_camera_row_id(1, 0), 1000);
    }

    /// `0x8254b1e0`: `EyeAngleX`/`EyeAngleY` are degrees converted with `0x8371c0e8`
    /// (`pi / 180`), while `EyeDist` and `AtOffsetX/Y/Z` stay in metres.
    #[test]
    fn pose_converts_angles_to_radians_and_keeps_metres() {
        let row = OperatorScanCameraSt {
            eye_angle_x: 90.0,
            eye_angle_y: -90.0,
            eye_dist: 2.5,
            at_offset_x: -0.25,
            at_offset_y: 0.5,
            at_offset_z: 1.25,
            reserved: [0; 8],
        };
        let pose = operator_scan_camera_pose(&row);
        assert!((pose.eye_angle_x_rad - std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        assert!((pose.eye_angle_y_rad + std::f32::consts::FRAC_PI_2).abs() < 1e-6);
        assert_eq!(pose.eye_dist_m, 2.5);
        assert_eq!(pose.at_offset_m, [-0.25, 0.5, 1.25]);
    }

    /// Real `param/opescancamera.bin` row 1000 (`menu0620-初期位置`): 22 deg / -88.9 deg,
    /// 2.8 m eye distance, (0.0, 0.2, 0.0) look-at offset.
    #[test]
    fn row_1000_matches_the_disc_table() {
        let row = operator_scan_camera_preset(0, 1000).expect("row 1000");
        let pose = operator_scan_camera_pose(row);
        assert!((pose.eye_angle_x_rad - 22.0_f32.to_radians()).abs() < 1e-6);
        assert!((pose.eye_angle_y_rad - (-88.9_f32).to_radians()).abs() < 1e-6);
        assert_eq!(pose.eye_dist_m, 2.8);
        assert_eq!(pose.at_offset_m, [0.0, 0.2, 0.0]);
        // Mode 1 addresses the 2000-series (mode 1 + sub id 1000), which this file does not author.
        assert!(operator_scan_camera_preset(1, 1000).is_none());
    }
}
