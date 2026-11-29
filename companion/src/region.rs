//! Per-region click-through (ruling (c)): the input region is her figure's
//! actual alpha, recomputed per strip frame, plus the bloomed hexagons and
//! the open panel. Everywhere else, clicks pass through to the desktop.
//!
//! The mask is coarse by design: one horizontal span (first..last opaque
//! column) per band of rows, so a frame is ~75 rectangles, not a pixel map.

/// (x, y, width, height) in window logical pixels.
pub type Rect = (i32, i32, i32, i32);

/// Alpha above this counts as "her" (filters the soft matte fringe).
const ALPHA_MIN: u8 = 24;
/// Band height in window pixels.
pub const BAND: i32 = 8;
/// Slack added left/right of each span so the edge does not flicker.
const PAD: i32 = 4;

/// Spans for one strip cell drawn at `dst` (x, y, w, h). `alpha(cx, cy)`
/// reads the cell's own pixel at cell coordinates.
pub fn cell_spans(
    alpha: impl Fn(u32, u32) -> u8,
    cell_w: u32,
    cell_h: u32,
    dst: Rect,
) -> Vec<Rect> {
    let (dx, dy, dw, dh) = dst;
    assert!(cell_w > 0 && cell_h > 0 && dw > 0 && dh > 0);
    let mut out = Vec::new();
    let mut band_y = 0;
    while band_y < dh {
        let band_h = BAND.min(dh - band_y);
        // source rows covered by this band
        let sy0 = (band_y as u64 * cell_h as u64 / dh as u64) as u32;
        let sy1 =
            (((band_y + band_h) as u64 * cell_h as u64).div_ceil(dh as u64) as u32).min(cell_h);
        let mut lo: Option<u32> = None;
        let mut hi: u32 = 0;
        for sy in sy0..sy1 {
            for sx in 0..cell_w {
                if alpha(sx, sy) > ALPHA_MIN {
                    lo = Some(lo.map_or(sx, |l| l.min(sx)));
                    hi = hi.max(sx);
                }
            }
        }
        if let Some(lo) = lo {
            let x0 = dx + (lo as i64 * dw as i64 / cell_w as i64) as i32 - PAD;
            let x1 = dx + ((hi as i64 + 1) * dw as i64).div_euclid(cell_w as i64) as i32 + PAD;
            let x0 = x0.max(dx);
            let x1 = x1.min(dx + dw);
            out.push((x0, dy + band_y, x1 - x0, band_h));
        }
        band_y += band_h;
    }
    out
}

/// Per-frame spans for a strip of `frames` cells laid out `cols` wide.
/// `rgba` is the whole strip, `img_w` pixels per row.
pub fn strip_spans(
    rgba: &[u8],
    img_w: u32,
    cell: (u32, u32),
    cols: u32,
    frames: u32,
    dst: Rect,
) -> Vec<Vec<Rect>> {
    let (cw, ch) = cell;
    (0..frames)
        .map(|f| {
            let ox = (f % cols) * cw;
            let oy = (f / cols) * ch;
            let alpha = |cx: u32, cy: u32| {
                let i = (((oy + cy) * img_w + ox + cx) * 4 + 3) as usize;
                rgba.get(i).copied().unwrap_or(0)
            };
            cell_spans(alpha, cw, ch, dst)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DST: Rect = (520, 40, 300, 600);

    #[test]
    fn empty_cell_has_no_region() {
        // adversarial: a fully transparent frame must not capture clicks
        assert!(cell_spans(|_, _| 0, 240, 480, DST).is_empty());
        // matte fringe below threshold is still transparent
        assert!(cell_spans(|_, _| ALPHA_MIN, 240, 480, DST).is_empty());
    }

    #[test]
    fn opaque_block_maps_to_scaled_window_rect() {
        // a block at cell x 100..140, y 200..280 (cell 240x480 -> 300x600, x1.25)
        let a = |x: u32, y: u32| {
            if (100..140).contains(&x) && (200..280).contains(&y) {
                255
            } else {
                0
            }
        };
        let spans = cell_spans(a, 240, 480, DST);
        assert!(!spans.is_empty());
        let top = spans.iter().map(|r| r.1).min().unwrap();
        let bot = spans.iter().map(|r| r.1 + r.3).max().unwrap();
        // window rows 40 + 200*1.25 = 290 .. 40 + 280*1.25 = 390, band-aligned
        assert!(top <= 290 && top > 290 - BAND, "top {top}");
        assert!((390..390 + BAND).contains(&bot), "bot {bot}");
        for (x, _, w, _) in &spans {
            assert_eq!(*x, 520 + 125 - PAD);
            assert_eq!(x + w, 520 + 175 + PAD);
        }
    }

    #[test]
    fn spans_never_leave_the_figure_rect() {
        // adversarial: opaque at the very edges must clamp, not overflow
        let spans = cell_spans(|_, _| 255, 240, 480, DST);
        assert_eq!(spans.len(), (600 / BAND) as usize);
        for (x, y, w, h) in spans {
            assert!(x >= 520 && x + w <= 820 && y >= 40 && y + h <= 640);
        }
    }

    #[test]
    fn strip_frames_are_read_from_their_own_cells() {
        // 2 cols x 1 row strip of 4x4 cells; frame 1 opaque, frame 0 empty
        let (w, h) = (8u32, 4u32);
        let mut px = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 4..8 {
                px[((y * w + x) * 4 + 3) as usize] = 255;
            }
        }
        let s = strip_spans(&px, w, (4, 4), 2, 2, (0, 0, 4, 8));
        assert!(s[0].is_empty());
        assert!(!s[1].is_empty());
    }
}
