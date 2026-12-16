//! Only the system checks have side effects on first launch. Repairs require an explicit click.
pub const STOPPED: u32 = 1;
pub const SERVICE: u32 = 2;
pub const MIC: u32 = 4;
pub const OUTPUT: u32 = 8;
pub const PRIVACY: u32 = 16;
pub const MEDIA: u32 = 32;
pub const DECODE: u32 = 64;
pub const GPU: u32 = 128;
pub const ENCODE: u32 = 256;
pub const CAPTURE: u32 = 512;
pub const LOOPBACK: u32 = 1024;
pub const OLD_CAPTURE: u32 = 2048;
pub const OLD_SOUND: u32 = 4096;
pub const UNKNOWN: u32 = 8192;
const PROBED: u32 = 0x570000;
fn unpack(status: Option<i32>) -> u32 {
    match status.map(|n| n as u32) {
        Some(v) if v & !0x3fff == PROBED => v & 0x3fff,
        _ => UNKNOWN,
    }
}
fn repairable(flags: u32, build: u32, n_edition: bool) -> u32 {
    let mut result = flags & STOPPED;
    if n_edition && build >= 18363 && flags & MEDIA != 0 {
        result |= MEDIA
    }
    result
}
fn report(flags: u32) -> String {
    let mut text = String::new();
    for (mask,msg) in [
        (STOPPED,"Windows 音频服务已停止，通话和播放声音受影响。"),
        (SERVICE,"请在 services.msc 检查 Windows Audio 及终结点生成器的状态和启动类型。"),
        (MIC,"麦克风不可用，请连接设备并在音频设置中重新选择。"),
        (PRIVACY,"无法访问麦克风，请在隐私设置允许桌面应用使用麦克风。"),
        (OUTPUT,"扬声器不可用，请检查输出设备、默认设备和驱动。"),
        (MEDIA,"Media Foundation 不可用，影响共享和观看。N 版请检查媒体功能包，其他版本请检查系统组件。"),
        (DECODE,"H.264 解码器不可用，无法观看画面。请检查 Windows 媒体组件。"),
        (GPU,"D3D11 不可用，观看时将尝试软件解码。请更新显卡驱动。"),
        (ENCODE,"未发现 H.264 硬件编码器，可能无法发起共享。请检查显卡驱动。"),
        (CAPTURE,"系统采集接口不可用，无法发起共享。请检查屏幕捕获策略和显卡驱动。"),
        (LOOPBACK,"无法排除通话录制系统声音。发起共享时请关闭系统声音。"),
        (OLD_CAPTURE,"当前系统不支持发起共享，仍可尝试观看和收听。"),
        (OLD_SOUND,"当前系统不支持排除通话的声音采集，不影响接收共享声音。"),
        (UNKNOWN,"部分检测未完成，请稍后在音频设置中复检。"),
    ]{
        if flags&mask!=0{text.push_str(msg);text.push('\n')}
    }
    if flags == 0 {
        text.push_str("音频设备、媒体组件和共享能力检查通过。")
    }
    text
}
#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{dispatch, manual};
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_elevation_for_hardware_permissions_or_legacy_limits() {
        let other = MIC
            | OUTPUT
            | PRIVACY
            | DECODE
            | GPU
            | ENCODE
            | CAPTURE
            | LOOPBACK
            | OLD_CAPTURE
            | OLD_SOUND
            | UNKNOWN
            | SERVICE;
        assert_eq!(repairable(other, 26100, true), 0);
        assert_eq!(repairable(MEDIA, 18362, true), 0);
        assert_eq!(repairable(MEDIA, 26100, false), 0);
        assert_eq!(repairable(MEDIA | STOPPED, 18363, true), MEDIA | STOPPED);
        assert_eq!(repairable(STOPPED, 10240, false), STOPPED);
        assert!(report(OLD_SOUND).contains("不影响接收"));
        assert!(!report(MIC | OUTPUT).contains("媒体功能包"));
    }
    #[test]
    fn probe_crash_or_timeout_is_not_a_repair_request() {
        for value in [None, Some(0), Some(-1), Some(1), Some(0x574000)] {
            assert_eq!(unpack(value), UNKNOWN)
        }
        assert_eq!(unpack(Some(PROBED as i32)), 0);
        assert_eq!(unpack(Some((PROBED | GPU | OUTPUT) as i32)), GPU | OUTPUT);
    }
}
