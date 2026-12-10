//! The shader progress popup (`DARNER_SHADER_PROGRESS`, `pipeline/make/shader_progress.rs`)
//! drawn as Darner's F10 settings menu is ([`super::dmenu`]): the same face, colours and
//! scale (`dmenu::layout`), a dark violet box with its frame and the pink-to-cyan line on
//! top, a section name in small capitals with its hairline under it, a rounded bar whose
//! fill runs pink to cyan as a switch does, and a thin second bar splitting the batch into
//! pipelines loaded from the cache and compiled ones, each named in an accent colour.
//!
//! The box is laid out in the menu's units (a unit is a pixel at 1080 lines) and sits at the
//! top in the middle ([`super::display::at`]); it stays undrawn while the menu shows
//! ([`super::yields_to_middle`]).

use super::dfont::{Canvas, Face, border, theme, ui_scale};

/// What the popup shows: its texts already in the player's language, and the bars as
/// 65,535ths of the batch.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct View {
    /// The section name, in capitals.
    pub header: String,
    /// How much of the batch is made, in percent.
    pub percent: u32,
    /// "made / of", grouped in thousands.
    pub count: String,
    /// The rate and the time left, or that they are being estimated.
    pub rate: String,
    pub batch: u16,
    pub cached: u16,
    pub compiled: u16,
    /// The names of the two parts of the second bar, with their counts.
    pub cached_label: String,
    pub compiled_label: String,
}

/// The box in units.
const BOX_W: f32 = 600.0;
const BOX_H: f32 = 164.0;
const PAD: f32 = 24.0;

/// The popup painted for an output `width` x `height`, as the overlay takes a painted
/// picture: its size and RGBA pixels; none if it does not fit.
pub(crate) fn paint(v: &View, width: u32, height: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    paint_scaled(v, (width, height), height)
}

/// [`paint`], the box laid out as for a picture `scale` lines high (a narrow output gets it
/// smaller, as the menu's box does).
fn paint_scaled(v: &View, (width, height): (u32, u32), scale: u32) -> Option<(u32, u32, Vec<[u8; 4]>)> {
    let c = render(v, scale)?;
    if c.width > width.max(1) || c.height > height.max(1) {
        let fits = (scale as f32 * width as f32 / c.width as f32).min(scale as f32 * height as f32 / c.height as f32) as u32;
        if fits < 200 || fits >= scale {
            return None;
        }
        return paint_scaled(v, (width, height), fits);
    }
    Some((c.width, c.height, c.rgba(theme::BG, 0xFF)))
}

/// `grouped(23000)` is "23,000".
pub(crate) fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

fn render(v: &View, height: u32) -> Option<Canvas> {
    let (k, ..) = super::dmenu::layout(height);
    let (w, h) = (BOX_W, BOX_H);
    let mut c = Canvas::new((w * k).round() as u32, (h * k).round() as u32)?;
    let p = |x: f32| x * k;
    let px = |x: f32| (x * k).round() as i32;
    let font = |size: f32, bold: bool| Face::ui(((size * k).round() as u32).max(8), bold);
    let hair = p(1.0).max(1.0);
    let pct = ui_scale(height.max(1));
    let box_h = c.height;

    // The ground, its frame and the gradient on top, as the menu's.
    c.clear(theme::BG);
    c.shade((0.0, 0.0, p(w), p(h)), theme::BG, theme::ROW_HI, 1.0, 1.0);
    c.stroke_border(border(pct), box_h, theme::BORDER);
    c.shade((0.0, 0.0, p(w), p(4.0)), theme::PINK, theme::CYAN, 1.0, 1.0);

    // The section: its name small and bold, the percentage large and cyan, a hairline under.
    let percent = format!("{}%", v.percent.min(100));
    let big = font(24.0, true);
    let percent_w = c.text_mid(px(w - PAD), px(32.0), &percent, big, theme::CYAN, true);
    let head = font(15.0, true);
    let head_room = px(w - 2.0 * PAD) - percent_w - px(16.0);
    let header = c.fitted(&v.header, head, head_room);
    c.text_mid(px(PAD), px(32.0), header, head, theme::LABEL, false);
    c.shade((p(PAD), p(54.0) - hair, p(w - PAD), p(54.0)), theme::PINK, theme::BORDER, 0.5, 0.9);

    // The bar: a rounded track, the fill pink to cyan as an "on" switch's.
    let (bar_top, bar_bottom) = (68.0, 84.0);
    let (left, right) = (PAD, w - PAD);
    let track = (p(left), p(bar_top), p(right), p(bar_bottom));
    c.round_rect(track, p(8.0), theme::MUTED, theme::MUTED, 0.2, None);
    c.round_rect(track, p(8.0), theme::MUTED, theme::MUTED, 0.7, Some(p(1.5)));
    if v.batch > 0 {
        let end = (left + (right - left) * f32::from(v.batch) / f32::from(u16::MAX)).max(left + 16.0);
        c.round_rect((p(left), p(bar_top), p(end), p(bar_bottom)), p(8.0), theme::PINK, theme::CYAN, 1.0, None);
    }

    // The count at the left, the rate and time left at the right.
    let count = font(19.0, true);
    let count_w = c.text_mid(px(PAD), px(106.0), &v.count, count, theme::TEXT, false);
    let rate_face = font(16.0, false);
    let rate_room = px(w - 2.0 * PAD) - count_w - px(20.0);
    let rate = c.fitted(&v.rate, rate_face, rate_room);
    c.text_mid(px(w - PAD), px(106.0), rate, rate_face, theme::LABEL, true);

    // The second bar: pipelines loaded from the cache, then compiled ones.
    let (split_top, split_bottom) = (124.0, 130.0);
    c.round_rect((p(left), p(split_top), p(right), p(split_bottom)), p(3.0), theme::MUTED, theme::MUTED, 0.2, None);
    let span = right - left;
    let cached_end = left + span * f32::from(v.cached) / f32::from(u16::MAX);
    let compiled_end = cached_end + span * f32::from(v.compiled) / f32::from(u16::MAX);
    if v.compiled > 0 {
        c.round_rect((p(left), p(split_top), p(compiled_end), p(split_bottom)), p(3.0), theme::AMBER, theme::AMBER, 1.0, None);
    }
    if v.cached > 0 {
        c.round_rect((p(left), p(split_top), p(cached_end), p(split_bottom)), p(3.0), theme::MINT, theme::MINT, 1.0, None);
    }

    // What the two parts are: a dot and a name each, in their colours.
    let small = font(14.0, false);
    let mut x = PAD;
    for (colour, label) in [(theme::MINT, &v.cached_label), (theme::AMBER, &v.compiled_label)] {
        c.round_rect((p(x), p(142.0), p(x + 8.0), p(150.0)), p(4.0), colour, colour, 1.0, None);
        let room = px(right) - px(x + 14.0);
        let label = c.fitted(label, small, room);
        let shown = c.text_mid(px(x + 14.0), px(146.0), label, small, colour, false);
        x += 14.0 + shown as f32 / k + 22.0;
    }
    Some(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> View {
        View {
            header: "MAKING SHADERS".into(),
            percent: 50,
            count: "11,500 / 23,000".into(),
            rate: "180/s · 1:04 left".into(),
            batch: 32768,
            cached: 20000,
            compiled: 12000,
            cached_label: "from cache 11,000".into(),
            compiled_label: "compiled 500".into(),
        }
    }

    #[test]
    fn numbers_are_grouped_in_thousands() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(999), "999");
        assert_eq!(grouped(1000), "1,000");
        assert_eq!(grouped(23000), "23,000");
        assert_eq!(grouped(1234567), "1,234,567");
    }

    #[test]
    fn the_popup_fits_each_output_and_is_compact() {
        for (w, h) in [(1280, 720), (1920, 1080), (2560, 1440), (3440, 1440)] {
            let (pw, ph, px) = paint(&view(), w, h).expect("painted");
            assert!(pw <= w && ph <= h, "{w}x{h}: {pw}x{ph}");
            assert_eq!(px.len(), (pw * ph) as usize);
            assert!(px.iter().all(|p| p[3] == 255));
            // Compact: under 40% of a 16:9 output's width, clear of the corner panels.
            if w * 9 == h * 16 {
                assert!(pw * 5 <= w * 2, "{w}x{h}: {pw} wide");
            }
        }
        assert_eq!(paint(&view(), 1920, 1080).map(|(w, h, _)| (w, h)), Some((600, 164)));
    }

    #[test]
    fn the_popup_scales_with_the_output_and_is_none_when_tiny() {
        let (w1, ..) = paint(&view(), 1920, 1080).unwrap();
        let (w2, ..) = paint(&view(), 2560, 1440).unwrap();
        assert!(w2 > w1);
        assert!(paint(&view(), 100, 60).is_none());
    }

    #[test]
    fn the_top_line_runs_pink_to_cyan_and_the_ground_is_the_menus() {
        let (w, _, px) = paint(&view(), 1920, 1080).unwrap();
        let at = |x: u32, y: u32| px[(y * w + x) as usize];
        let (a, b) = (at(1, 1), at(w - 2, 1));
        assert!(a[0] > a[2] && b[2] > b[0], "{a:?} {b:?}");
        // The ground well inside the box, between the lines, is the menu's dark violet.
        let g = at(300, 60);
        assert!(g[0] < 60 && g[1] < 50 && g[2] < 80, "{g:?}");
    }

    #[test]
    fn a_long_text_is_cut_not_drawn_outside() {
        let mut v = view();
        v.rate = "x".repeat(200);
        v.header = "H".repeat(200);
        let (w, h, px) = paint(&v, 1920, 1080).expect("painted");
        assert_eq!((w, h), (600, 164));
        assert_eq!(px.len(), (w * h) as usize);
    }
}
