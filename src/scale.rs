//! Window <-> framebuffer coordinate math. The "3x too big" bug lives here:
//! the framebuffer is in Mac pixels, the window in egui points (1 point = `ppp` physical pixels).

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Scale to fit the window, keep aspect ratio.
    Fit,
    /// One framebuffer pixel per physical screen pixel.
    Actual,
}

/// Where the framebuffer is drawn inside `view` (points), centered.
pub fn layout(view: (f32, f32), fb: (u32, u32), mode: Mode, ppp: f32) -> Rect {
    let (fw, fh) = (fb.0 as f32, fb.1 as f32);
    if fw <= 0.0 || fh <= 0.0 || view.0 <= 0.0 || view.1 <= 0.0 {
        return Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
    }
    let (w, h) = match mode {
        Mode::Actual => (fw / ppp.max(0.1), fh / ppp.max(0.1)),
        Mode::Fit => {
            let s = (view.0 / fw).min(view.1 / fh);
            (fw * s, fh * s)
        }
    };
    Rect { x: (view.0 - w) / 2.0, y: (view.1 - h) / 2.0, w, h }
}

/// Window position (points, relative to the view) -> framebuffer pixel. `None` outside the image.
pub fn to_fb(pos: (f32, f32), r: Rect, fb: (u32, u32)) -> Option<(u16, u16)> {
    if r.w <= 0.0 || r.h <= 0.0 || fb.0 == 0 || fb.1 == 0 {
        return None;
    }
    let (u, v) = ((pos.0 - r.x) / r.w, (pos.1 - r.y) / r.h);
    if !(0.0..=1.0).contains(&u) || !(0.0..=1.0).contains(&v) {
        return None;
    }
    let x = ((u * fb.0 as f32) as u32).min(fb.0 - 1);
    let y = ((v * fb.1 as f32) as u32).min(fb.1 - 1);
    Some((x as u16, y as u16))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn center_maps_to_center() {
        let fb = (2880, 1800);
        let r = layout((960.0, 600.0), fb, Mode::Fit, 1.0);
        assert_eq!(to_fb((480.0, 300.0), r, fb), Some((1440, 900)));
    }

    #[test]
    fn outside_image_is_none() {
        let fb = (1000, 500);
        let r = layout((1000.0, 1000.0), fb, Mode::Fit, 1.0); // letterboxed top/bottom
        assert_eq!(to_fb((500.0, 10.0), r, fb), None);
        assert!(to_fb((500.0, 500.0), r, fb).is_some());
    }

    #[test]
    fn edges_never_exceed_framebuffer() {
        let fb = (2880, 1800);
        let r = layout((960.0, 600.0), fb, Mode::Fit, 1.0);
        assert_eq!(to_fb((r.x + r.w, r.y + r.h), r, fb), Some((2879, 1799)));
        assert_eq!(to_fb((r.x, r.y), r, fb), Some((0, 0)));
    }

    #[test]
    fn actual_size_respects_dpi() {
        // 2880 px wide Retina frame on a 300 % Windows display = 960 points wide.
        let r = layout((2000.0, 2000.0), (2880, 1800), Mode::Actual, 3.0);
        assert_eq!((r.w, r.h), (960.0, 600.0));
    }

    #[test]
    fn fullscreen_fit_preserves_aspect_ratio_for_different_displays() {
        let frame = (2880, 1800);
        let wide = layout((1920.0, 1080.0), frame, Mode::Fit, 1.5);
        assert!((wide.w - 1728.0).abs() < 0.01 && (wide.h - 1080.0).abs() < 0.01);
        assert!((wide.x - 96.0).abs() < 0.01 && wide.y.abs() < 0.01);
        let tall = layout((1080.0, 1920.0), frame, Mode::Fit, 2.0);
        assert_eq!((tall.w, tall.h), (1080.0, 675.0));
        assert_eq!(to_fb((540.0, 960.0), tall, frame), Some((1440, 900)));
    }

    #[test]
    fn empty_framebuffer_is_safe() {
        let r = layout((100.0, 100.0), (0, 0), Mode::Fit, 1.0);
        assert_eq!(to_fb((1.0, 1.0), r, (0, 0)), None);
    }
}
