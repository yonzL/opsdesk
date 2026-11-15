//! 坐标换算的唯一实现（钩子与 gpui 事件共用）。
//!
//! 为什么单独一个模块：**两套口径并存的病**。
//! LDesk 里钩子走"整窗等比"、gpui 事件走"rect+letterbox"，同一次点击会落到不同的远端像素
//! （见 `docs/research/landesk-input.md` §2 与 `docs/32-remote-input-vs-landesk.md` 更正二）。
//! 我们把公式收在这里，两边都调它，从结构上消除漂移。
//!
//! 口径：画面按 `ObjectFit::Contain` 绘制在**画面区矩形**内
//! → 等比缩放、居中、扣掉 letterbox。

/// 将"画面区内坐标"换算成远端像素。
///
/// - `px/py`：相对画面区左上角的坐标（**不是**窗口坐标，也不是屏幕坐标）
/// - `frame_w/frame_h`：画面区在当前坐标系下的宽高
/// - `remote`：远端分辨率
///
/// 落在 letterbox 或画面区外返回 `None`（宁可不发，也不要发错位置）。
pub fn map_frame_point(
    px: f32,
    py: f32,
    frame_w: f32,
    frame_h: f32,
    remote: (u32, u32),
) -> Option<(i32, i32)> {
    let (rw, rh) = remote;
    if rw == 0 || rh == 0 || frame_w <= 4.0 || frame_h <= 4.0 {
        return None;
    }
    let scale = (frame_w / rw as f32).min(frame_h / rh as f32);
    if scale <= 0.0 {
        return None;
    }
    let draw_w = rw as f32 * scale;
    let draw_h = rh as f32 * scale;
    // 居中留白
    let off_x = (frame_w - draw_w) / 2.0;
    let off_y = (frame_h - draw_h) / 2.0;
    let lx = px - off_x;
    let ly = py - off_y;
    if lx < 0.0 || ly < 0.0 || lx > draw_w || ly > draw_h {
        return None;
    }
    let rx = (lx / scale).clamp(0.0, rw as f32 - 1.0) as i32;
    let ry = (ly / scale).clamp(0.0, rh as f32 - 1.0) as i32;
    Some((rx, ry))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn center_maps_to_remote_center() {
        // 画面区 1000x800 装 2560x1600：scale=0.390625，绘制区 1000x625，上下各留 87.5
        let (rx, ry) = map_frame_point(500.0, 87.5 + 625.0 / 2.0, 1000.0, 800.0, (2560, 1600))
            .expect("中心应能映射");
        assert!((rx - 1280).abs() <= 2, "水平应居中，实际 {rx}");
        assert!((ry - 800).abs() <= 2, "垂直应居中，实际 {ry}");
    }

    #[test]
    fn letterbox_is_rejected() {
        // 顶部 87.5px 是空白
        assert_eq!(
            map_frame_point(500.0, 10.0, 1000.0, 800.0, (2560, 1600)),
            None
        );
    }

    #[test]
    fn outside_frame_is_rejected() {
        assert_eq!(
            map_frame_point(-5.0, 400.0, 1000.0, 800.0, (2560, 1600)),
            None
        );
        assert_eq!(
            map_frame_point(1005.0, 400.0, 1000.0, 800.0, (2560, 1600)),
            None
        );
    }

    #[test]
    fn zero_sizes_are_rejected() {
        assert_eq!(map_frame_point(1.0, 1.0, 1000.0, 800.0, (0, 0)), None);
        assert_eq!(map_frame_point(1.0, 1.0, 0.0, 0.0, (2560, 1600)), None);
        assert_eq!(map_frame_point(1.0, 1.0, 2.0, 2.0, (2560, 1600)), None);
    }

    #[test]
    fn corners_map_to_corners() {
        // 画面区 1000x750 装 1600x1000：scale=0.625 → 绘制 1000x625，上下各留 62.5
        let (rx, ry) = map_frame_point(0.0, 62.5, 1000.0, 750.0, (1600, 1000)).expect("左上角");
        assert!(rx <= 2 && ry <= 2, "左上角应映射到 (0,0) 附近，实际 {rx},{ry}");
    }

    #[test]
    fn square_matrix_is_consistent() {
        // 与 frame 尺寸等比时应该线性：一半的位置 = 一半的远端像素
        let mut last = 0;
        for step in 1..=4 {
            let px = 1000.0 * step as f32 / 8.0;
            let (rx, _) = map_frame_point(px, 400.0, 1000.0, 800.0, (2560, 1600)).expect("可映射");
            assert!(rx >= last, "应单调");
            last = rx;
        }
        assert!(last > 1000, "应该接近右半边");
    }
}
