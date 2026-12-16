//! Slim sponsor banner. Selection and measurement live in `crate::sponsor`.

use super::theme::{lerp_color, with_alpha, Theme};
use super::widgets::{self, bold, cr, font, Icon};
use crate::sponsor::{Ad, Choice};
use crate::i18n::tr;
use crate::sponsor::images::Picture;
use eframe::egui::{self, Align2, Color32, Id, LayerId, Order, Pos2, Rect, Sense, Stroke, Ui, Vec2};

fn icon_for(ad: &Ad) -> Icon {
    match ad.icon.as_str() {
        "cloud" => Icon::Cloud,
        "server" => Icon::Server,
        "disk" => Icon::Disk,
        "shield" => Icon::Shield,
        "bolt" => Icon::Bolt,
        "folder" => Icon::Folder,
        "download" => Icon::Download,
        _ => Icon::Acorn,
    }
}

/// A sponsor picture uploaded to the GPU: its frames and when each ends.
pub struct Art {
    frames: Vec<egui::TextureHandle>,
    /// End of each frame, in ms from the start of the loop.
    ends: Vec<u64>,
    size: Vec2,
}

impl Art {
    pub fn size(&self) -> Vec2 {
        self.size
    }

    pub fn new(ctx: &egui::Context, name: &str, pic: &Picture) -> Art {
        let mut t = 0;
        let mut frames = Vec::new();
        let mut ends = Vec::new();
        for (i, f) in pic.frames.iter().enumerate() {
            let img = egui::ColorImage::from_rgba_unmultiplied(pic.size, &f.rgba);
            frames.push(ctx.load_texture(format!("sponsor-{name}-{i}"), img, egui::TextureOptions::LINEAR));
            t += f.delay_ms.max(1) as u64;
            ends.push(t);
        }
        Art { frames, ends, size: Vec2::new(pic.size[0] as f32, pic.size[1] as f32) }
    }

    /// The frame to show now, and how long it still shows (None: a still).
    fn frame(&self, ctx: &egui::Context) -> (&egui::TextureHandle, Option<u64>) {
        if self.frames.len() < 2 {
            return (&self.frames[0], None);
        }
        let total = *self.ends.last().unwrap();
        let now = (ctx.input(|i| i.time) * 1000.0) as u64 % total;
        let i = self.ends.iter().position(|e| now < *e).unwrap_or(0);
        (&self.frames[i], Some(self.ends[i] - now))
    }
}

/// Most of a picture's width or height that may be cut off to cover the
/// banner; beyond this the picture is shown whole instead.
const MAX_CROP: f32 = 0.2;

/// How much of a picture of `img` proportions covering `area` is cut off
/// (0: none), in its width or height.
fn crop(img: Vec2, area: Vec2) -> f32 {
    let (ia, ra) = (img.x / img.y.max(1.0), area.x / area.y.max(1.0));
    1.0 - ia.min(ra) / ia.max(ra)
}

/// Where a picture of `img` proportions goes in `area`, and which part of it
/// (texture coordinates): covering `area`, centred, if that cuts off at most
/// [`MAX_CROP`]; otherwise whole, centred in `area`.
pub fn fit(img: Vec2, area: Rect) -> (Rect, Rect) {
    let full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    let (ia, ra) = (img.x / img.y.max(1.0), area.width() / area.height().max(1.0));
    let c = crop(img, area.size());
    if c > MAX_CROP {
        let size = if ia > ra { Vec2::new(area.width(), area.width() / ia) } else { Vec2::new(area.height() * ia, area.height()) };
        return (Rect::from_center_size(area.center(), size), full);
    }
    let uv = if ia > ra {
        let w = ra / ia;
        Rect::from_min_max(Pos2::new((1.0 - w) / 2.0, 0.0), Pos2::new((1.0 + w) / 2.0, 1.0))
    } else {
        let h = ia / ra;
        Rect::from_min_max(Pos2::new(0.0, (1.0 - h) / 2.0), Pos2::new(1.0, (1.0 + h) / 2.0))
    };
    (area, uv)
}

/// Of pictures of these proportions, the one that suits `area` best: the
/// least cut off.
pub fn best(sizes: impl Iterator<Item = Vec2>, area: Vec2) -> Option<usize> {
    sizes.enumerate().min_by(|a, b| crop(a.1, area).total_cmp(&crop(b.1, area))).map(|(i, _)| i)
}

pub enum BannerAction {
    None,
    Open,
}

/// Draws the banner in `rect` (about 52pt tall): the sponsor's picture
/// covering it, or else its icon and texts.
pub fn banner(ui: &mut Ui, rect: Rect, id: Id, choice: &Choice, art: Option<&Art>, personalized: bool, theme: &Theme) -> BannerAction {
    let ad = &choice.ad;
    // "why" badge on the right, before the arrow
    let arrow = Rect::from_center_size(Pos2::new(rect.right() - 20.0, rect.center().y), Vec2::splat(14.0));
    let label_w = ui.painter().layout_no_wrap(tr("Sponsor").into(), font(10.5), theme.text_faint).size().x;
    let why_rect = Rect::from_min_max(Pos2::new(rect.right() - 38.0 - label_w - 22.0, rect.top()), Pos2::new(rect.right() - 32.0, rect.bottom()));
    // the server can hide the label (e.g. for the app's own promotions)
    let label = !ad.hide_label;
    let why_hot = label && ui.interact(why_rect, id.with("why"), Sense::hover()).hovered();
    let resp = ui.interact(rect, id, Sense::click());
    let h = ui.ctx().animate_bool_with_time(id.with("h"), resp.hovered(), 0.12);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let p = ui.painter();
    let (label_c, label_hot, arrow_c) = if let Some(art) = art {
        let (tex, left) = art.frame(ui.ctx());
        let (at, uv) = fit(art.size, rect);
        if at != rect {
            // shown whole: on the banner's own background
            p.rect_filled(rect, cr(10.0), with_alpha(theme.surface, 0.72));
        }
        let shape = egui::epaint::RectShape::filled(at, cr(if at == rect { 10.0 } else { 6.0 }), Color32::WHITE).with_texture(tex.id(), uv);
        p.add(shape);
        p.rect_filled(rect, cr(10.0), with_alpha(Color32::WHITE, 0.07 * h));
        // the next frame, while the window is in front
        if let Some(ms) = left {
            if ui.ctx().input(|i| i.viewport().focused.unwrap_or(true)) {
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(ms));
            }
        }
        // the sponsor label stays readable on any picture
        if label {
            let pill = Rect::from_min_max(Pos2::new(why_rect.left() - 2.0, rect.center().y - 11.0), Pos2::new(rect.right() - 8.0, rect.center().y + 11.0));
            p.rect_filled(pill, cr(11.0), with_alpha(Color32::BLACK, 0.55));
        }
        let c = with_alpha(Color32::WHITE, 0.8);
        (c, Color32::WHITE, lerp_color(c, Color32::WHITE, h))
    } else {
        p.rect_filled(rect, cr(10.0), lerp_color(with_alpha(theme.surface, 0.72), theme.surface_hi, h * 0.7));
        let tile = Rect::from_center_size(Pos2::new(rect.left() + 26.0, rect.center().y), Vec2::splat(32.0));
        p.rect_filled(tile, cr(8.0), with_alpha(theme.accent, 0.18));
        widgets::draw_icon(p, icon_for(ad), tile.shrink(8.0), theme.accent);
        let tx = tile.right() + 12.0;
        let tw = (if label { why_rect.left() - 4.0 } else { arrow.left() - 10.0 } - tx).max(40.0);
        let title = widgets::truncate(p, &ad.title, &bold(12.5), tw);
        if ad.text.trim().is_empty() {
            p.text(Pos2::new(tx, rect.center().y), Align2::LEFT_CENTER, title, bold(12.5), theme.text);
        } else {
            p.text(Pos2::new(tx, rect.center().y - 8.0), Align2::LEFT_CENTER, title, bold(12.5), theme.text);
            let text = widgets::truncate(p, &ad.text, &font(11.5), tw);
            p.text(Pos2::new(tx, rect.center().y + 9.0), Align2::LEFT_CENTER, text, font(11.5), theme.text_dim);
        }
        (theme.text_faint, theme.text, lerp_color(theme.text_dim, theme.text, h))
    };
    p.rect_stroke(rect, cr(10.0), Stroke::new(1.0, with_alpha(theme.stroke, 0.6)), egui::StrokeKind::Inside);
    // a picture without the label is shown bare; texts keep the arrow
    if label || art.is_none() {
        widgets::draw_icon(p, Icon::LinkOut, arrow, arrow_c);
    }
    if !label {
        return if resp.clicked() { BannerAction::Open } else { BannerAction::None };
    }
    let label_x = rect.right() - 38.0;
    let lc = if why_hot { label_hot } else { label_c };
    p.text(Pos2::new(label_x, rect.center().y), Align2::RIGHT_CENTER, tr("Sponsor"), font(10.5), lc);
    // tiny "i" badge: hover to see why this sponsor was picked
    let info = Pos2::new(label_x - label_w - 10.0, rect.center().y);
    p.circle_stroke(info, 6.0, Stroke::new(1.0, lc));
    p.text(info, Align2::CENTER_CENTER, "i", bold(9.0), lc);
    if why_hot {
        why_card(ui.ctx(), why_rect, choice, personalized, theme);
    }
    if resp.clicked() && !why_hot {
        BannerAction::Open
    } else {
        BannerAction::None
    }
}

/// "Why am I seeing this?" card, drawn above the banner.
fn why_card(ctx: &egui::Context, anchor: Rect, choice: &Choice, personalized: bool, theme: &Theme) {
    let mut lines: Vec<(String, bool)> = Vec::new();
    if choice.reasons.is_empty() {
        lines.push((tr("Shown to everyone, not targeted.").into(), false));
    } else {
        lines.push((tr("Picked on this computer because:").into(), true));
        for r in &choice.reasons {
            lines.push((format!("\u{2022} {r}"), false));
        }
    }
    lines.push((String::new(), false));
    lines.push((tr("Nothing about you or your files is sent to us or to the sponsor.").into(), false));
    lines.push((tr("Every user downloads the same list of sponsors;").into(), false));
    lines.push((tr("the choice is made locally.").into(), false));
    if !personalized {
        lines.push((tr("Personalized sponsors are off (Settings).").into(), false));
    }
    let w = 340.0;
    let h = 24.0 + lines.len() as f32 * 17.0;
    let screen = ctx.content_rect();
    let x = (anchor.right() - w).clamp(screen.left() + 8.0, screen.right() - w - 8.0);
    let rect = Rect::from_min_size(Pos2::new(x, anchor.top() - h - 8.0), Vec2::new(w, h));
    let p = ctx.layer_painter(LayerId::new(Order::Tooltip, Id::new("why-ad")));
    widgets::shadow(&p, rect, 10.0, 1.0, theme);
    p.rect_filled(rect, cr(10.0), theme.surface_hi);
    p.rect_stroke(rect, cr(10.0), Stroke::new(1.0, theme.stroke), egui::StrokeKind::Inside);
    let mut y = rect.top() + 14.0;
    for (text, strong) in lines {
        let f = if strong { bold(12.0) } else { font(12.0) };
        p.text(Pos2::new(rect.left() + 14.0, y), Align2::LEFT_CENTER, text, f, if strong { theme.text } else { theme.text_dim });
        y += 17.0;
    }
}

#[cfg(test)]
mod tests {
    use super::{best, fit};
    use eframe::egui::{Pos2, Rect, Vec2};

    fn area(w: f32, h: f32) -> Rect {
        Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h))
    }

    #[test]
    fn pictures_cover_the_banner_when_little_is_lost() {
        // 880×104 in the narrowest panel banner (310×52): sides cut, 30% → shown whole
        let (at, uv) = fit(Vec2::new(880.0, 104.0), area(310.0, 52.0));
        assert_eq!(uv, area(1.0, 1.0));
        assert!((at.height() - 310.0 / (880.0 / 104.0)).abs() < 0.01 && at.width() == 310.0);
        // in the widest (440×52): almost the same proportions, covered
        let (at, uv) = fit(Vec2::new(880.0, 104.0), area(440.0, 52.0));
        assert_eq!(at, area(440.0, 52.0));
        assert!(uv.width() > 0.99 && (uv.center().x - 0.5).abs() < 1e-5);
        // in a banner a bit wider than the picture: top and bottom cut, centred
        let (at, uv) = fit(Vec2::new(800.0, 104.0), area(440.0, 52.0));
        assert_eq!(at, area(440.0, 52.0));
        assert!(uv.width() == 1.0 && uv.height() < 1.0 && (uv.center().y - 0.5).abs() < 1e-5);
        // a home picture in a panel banner: shown whole, not cut in half
        let (at, _) = fit(Vec2::new(1640.0, 104.0), area(440.0, 52.0));
        assert!(at.width() == 440.0 && at.height() < 30.0);
    }

    #[test]
    fn the_closest_shape_wins() {
        let sizes = [Vec2::new(1640.0, 104.0), Vec2::new(880.0, 104.0)];
        assert_eq!(best(sizes.into_iter(), Vec2::new(810.0, 52.0)), Some(0));
        assert_eq!(best(sizes.into_iter(), Vec2::new(400.0, 52.0)), Some(1));
        assert_eq!(best(std::iter::empty(), Vec2::new(400.0, 52.0)), None);
    }
}
