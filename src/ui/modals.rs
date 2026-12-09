//! Custom modal dialogs.

use super::app::{App, Modal, Target};
use super::theme::{lerp_color, with_alpha, Theme};
use super::widgets::{self, bold, cr, display, font, BtnStyle, Icon};
use crate::delete::Mode;
use crate::i18n::{tr, tr_phase, tr_reason, trf};
use crate::safety::Verdict;
use crate::sound::Sfx;
use crate::tree::fmt_size;
use crate::update::State as UpState;
use eframe::egui::{self, Align2, Color32, Id, Pos2, Rect, Sense, Shape, Stroke, Ui, Vec2};
use std::f32::consts::TAU;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

thread_local! {
    /// Rects registered inside modal closures (which can't borrow `App`).
    static MARKS: std::cell::RefCell<Vec<(String, Rect)>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn mark(name: impl Into<String>, rect: Rect) {
    MARKS.with(|m| m.borrow_mut().push((name.into(), rect)));
}

/// Draws backdrop + card; returns whether the backdrop was clicked.
pub(super) fn modal_frame(ctx: &egui::Context, opened: Instant, size: Vec2, theme: &Theme, add: impl FnOnce(&mut Ui, Rect)) -> bool {
    let screen = ctx.content_rect();
    let t = (opened.elapsed().as_secs_f32() / 0.18).min(1.0);
    let e = 1.0 - (1.0 - t).powi(3);
    let mut backdrop_clicked = false;
    egui::Area::new(Id::new("modal")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
        let resp = ui.allocate_rect(screen, Sense::click());
        ui.painter().rect_filled(screen, cr(0.0), with_alpha(Color32::from_rgb(8, 5, 14), 0.55 * e));
        let size = Vec2::new(size.x.min(screen.width() - 32.0), size.y.min(screen.height() - 32.0));
        let card = Rect::from_center_size(screen.center() + Vec2::new(0.0, (1.0 - e) * 8.0), size);
        let p = ui.painter();
        widgets::shadow(p, card, 14.0, 1.3 * e, theme);
        p.rect_filled(card, cr(14.0), with_alpha(lerp_color(theme.surface, theme.bg_top, 0.3), e));
        p.rect_stroke(card, cr(14.0), Stroke::new(1.0, with_alpha(theme.stroke, e)), egui::StrokeKind::Inside);
        // gentle accent glow at the top
        let p2 = p.with_clip_rect(card);
        let _ = &p2;
        if resp.clicked() {
            if let Some(pos) = resp.interact_pointer_pos() {
                backdrop_clicked = !card.contains(pos);
            }
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(card), |ui| add(ui, card));
    });
    backdrop_clicked
}

pub(super) fn title(ui: &Ui, card: Rect, text: &str, sub: Option<&str>, theme: &Theme) {
    let p = ui.painter();
    p.text(card.left_top() + Vec2::new(28.0, 26.0), Align2::LEFT_TOP, text, display(19.0), theme.text);
    if let Some(s) = sub {
        p.text(card.left_top() + Vec2::new(28.0, 58.0), Align2::LEFT_TOP, s, font(12.5), theme.text_dim);
    }
}

pub(super) fn close_button(ui: &mut Ui, card: Rect, theme: &Theme) -> bool {
    let r = Rect::from_center_size(Pos2::new(card.right() - 30.0, card.top() + 32.0), Vec2::splat(30.0));
    mark("modal-close", r);
    widgets::icon_button(ui, r, Id::new("modal-close"), Icon::Close, theme, true).clicked()
}

pub(super) fn wrapped(ui: &Ui, pos: Pos2, width: f32, text: &str, f: egui::FontId, color: Color32) -> f32 {
    let g = ui.painter().layout(text.to_string(), f, color, width);
    let h = g.size().y;
    ui.painter().galley(pos, g, color);
    h
}

impl App {
    pub fn modal_ui(&mut self, ctx: &egui::Context) {
        let Some(modal) = self.modal.take() else { return };
        MARKS.with(|m| m.borrow_mut().clear());
        let keep = match modal {
            Modal::Settings => self.settings_modal(ctx),
            Modal::Ssh { host, path } => self.ssh_modal(ctx, host, path),
            Modal::Rclone { path, confirm_remove } => self.cloud_modal(ctx, path, confirm_remove),
            Modal::CloudAccount(f) => self.account_modal(ctx, f),
            Modal::ConfirmDelete { session, items, mode, backup_folder, backup_remote, ack, secure } => {
                self.confirm_delete_modal(ctx, session, items, mode, backup_folder, backup_remote, ack, secure)
            }
            Modal::Deleting { session, finished_at } => self.deleting_modal(ctx, session, finished_at),
            Modal::SharedFiles { session, everywhere, all, scroll, finished_at } => self.shared_files_modal(ctx, session, everywhere, all, scroll, finished_at),
            Modal::Error { title: t, message } => self.error_modal(ctx, t, message),
            Modal::SshAuth { host, path, secret, retry } => self.ssh_auth_modal(ctx, host, path, secret, retry),
            Modal::Update { scroll, content_h } => self.update_modal(ctx, scroll, content_h),
            Modal::DupesConfirm { ack, permanent } => self.dupes_confirm_modal(ctx, ack, permanent),
            Modal::DupesRemoving { finished_at } => self.dupes_removing_modal(ctx, finished_at),
        };
        // a modal may have opened another one
        if self.modal.is_none() {
            self.modal = keep;
        }
        for (name, rect) in MARKS.with(|m| std::mem::take(&mut *m.borrow_mut())) {
            self.mark(name, rect);
        }
    }

    fn ssh_auth_modal(&mut self, ctx: &egui::Context, host: String, path: String, mut secret: String, retry: bool) -> Option<Modal> {
        let theme = self.theme.clone();
        let mut close = false;
        let mut go = false;
        let bd = modal_frame(ctx, self.modal_opened, Vec2::new(500.0, 290.0), &theme, |ui, card| {
            title(ui, card, tr("Authentication needed"), Some(&trf("{host} needs your SSH key passphrase or password.", &[("host", &host)])), &theme);
            close = close_button(ui, card, &theme);
            let x0 = card.left() + 28.0;
            let w = card.width() - 56.0;
            let mut y = card.top() + 96.0;
            ui.painter().text(Pos2::new(x0, y), Align2::LEFT_TOP, tr("PASSPHRASE OR PASSWORD"), bold(11.0), theme.text_faint);
            y += 18.0;
            let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 38.0));
            let id = Id::new("ssh-secret");
            {
                let p = ui.painter();
                p.rect_filled(r, cr(6.0), with_alpha(theme.bg_bottom, 0.9));
                p.rect_stroke(r, cr(6.0), Stroke::new(1.0, if retry { theme.danger } else { theme.accent }), egui::StrokeKind::Inside);
            }
            let edit = egui::TextEdit::singleline(&mut secret)
                .id(id)
                .password(true)
                .frame(egui::Frame::NONE)
                .font(font(14.0))
                .text_color(theme.text)
                .desired_width(w - 24.0)
                .vertical_align(egui::Align::Center);
            let resp = ui.put(r.shrink2(Vec2::new(12.0, 0.0)), edit);
            if !resp.has_focus() && secret.is_empty() {
                resp.request_focus();
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            y += 48.0;
            let note = if retry { tr("That didn't work, please try again.") } else { tr("Kept in memory for this session only, never saved to disk.") };
            ui.painter().text(Pos2::new(x0, y), Align2::LEFT_TOP, note, font(12.0), if retry { theme.danger } else { theme.text_faint });
            let b = Rect::from_min_size(Pos2::new(card.right() - 150.0, card.bottom() - 60.0), Vec2::new(122.0, 36.0));
            go |= widgets::button_ex(ui, b, Id::new("auth-go"), tr("Connect"), Some(Icon::Bolt), BtnStyle::Primary, &theme, !secret.is_empty()).clicked();
            let c = Rect::from_min_size(Pos2::new(card.right() - 260.0, card.bottom() - 60.0), Vec2::new(100.0, 36.0));
            close |= widgets::button(ui, c, Id::new("auth-cancel"), tr("Cancel"), None, BtnStyle::Ghost, &theme).clicked();
        });
        if go && !secret.is_empty() {
            crate::scan::remote::set_secret(&host, secret);
            self.modal = None;
            self.start_session(Target::Ssh { host, path });
            return None;
        }
        if close || bd {
            self.ssh_tried.remove(&host);
            None
        } else {
            Some(Modal::SshAuth { host, path, secret, retry })
        }
    }

    /// A newer version: what is new in it, and update or restart now, or later.
    fn update_modal(&mut self, ctx: &egui::Context, mut scroll: f32, mut content_h: f32) -> Option<Modal> {
        use crate::update::{Note, State as UpState};
        let theme = self.theme.clone();
        let state = self.updater.state();
        let release = self.updater.latest.lock().unwrap().clone()?;
        let (action, sub, enabled) = match &state {
            UpState::Ready(_) if self.update_restart => {
                crate::update::restart();
                return None;
            }
            UpState::Ready(v) => (tr("Restart now").to_string(), Some(trf("{version} is ready — restart to update", &[("version", v)])), true),
            UpState::Available(_) => (tr("Update now").to_string(), None, true),
            UpState::Downloading => {
                let d = self.updater.downloaded.load(Ordering::Relaxed);
                let total = self.updater.total.load(Ordering::Relaxed).max(1);
                (trf("Downloading {percent}%", &[("percent", &(d * 100 / total))]), Some(tr("Downloading update…").to_string()), false)
            }
            // the update failed or went away: the ribbon and Settings say so
            _ => return None,
        };
        let lines = crate::update::notes(&release.notes);
        let head = if sub.is_some() { 92.0 } else { 70.0 };
        let (mut later, mut go) = (false, false);
        let size = Vec2::new(560.0, (head + content_h + 78.0).clamp(230.0, 640.0));
        let bd = modal_frame(ctx, self.modal_opened, size, &theme, |ui, card| {
            title(ui, card, &trf("Version {version} is available", &[("version", &release.version)]), sub.as_deref(), &theme);
            let (x0, w) = (card.left() + 28.0, card.width() - 56.0);
            // Scrollable middle: title and buttons stay put.
            let body = Rect::from_min_max(Pos2::new(card.left(), card.top() + head), Pos2::new(card.right(), card.bottom() - 70.0));
            if ui.rect_contains_pointer(body) {
                scroll -= ui.input(|i| i.smooth_scroll_delta.y);
            }
            scroll = scroll.clamp(0.0, (content_h - body.height()).max(0.0));
            ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
                ui.set_clip_rect(body.intersect(ui.clip_rect()));
                let top = body.top() + 4.0 - scroll;
                let mut y = top;
                let p = ui.painter().clone();
                p.text(Pos2::new(x0, y), Align2::LEFT_TOP, tr("WHAT'S NEW"), bold(11.0), theme.text_faint);
                y += 24.0;
                for line in &lines {
                    match line {
                        Note::Heading(h) => {
                            y += 6.0;
                            y += wrapped(ui, Pos2::new(x0, y), w, h, bold(13.5), theme.text) + 8.0;
                        }
                        Note::Text(t) => y += wrapped(ui, Pos2::new(x0, y), w, t, font(13.0), theme.text_dim) + 8.0,
                        Note::Bullet(lead, rest) => {
                            p.circle_filled(Pos2::new(x0 + 5.0, y + 8.5), 2.2, theme.text_faint);
                            let mut job = egui::text::LayoutJob::default();
                            job.wrap.max_width = w - 18.0;
                            if !lead.is_empty() {
                                job.append(lead, 0.0, egui::TextFormat { font_id: bold(13.0), color: theme.text, ..Default::default() });
                            }
                            let rest = if lead.is_empty() { rest.clone() } else { format!(" {rest}") };
                            job.append(&rest, 0.0, egui::TextFormat { font_id: font(13.0), color: theme.text_dim, ..Default::default() });
                            let g = p.layout_job(job);
                            y += g.size().y + 8.0;
                            p.galley(Pos2::new(x0 + 18.0, y - g.size().y - 8.0), g, theme.text_dim);
                        }
                    }
                }
                content_h = y - top + 8.0;
            });
            // scrollbar, when the notes are longer than the window
            let max_scroll = (content_h - body.height()).max(0.0);
            if max_scroll > 0.0 {
                let track = Rect::from_min_max(Pos2::new(card.right() - 11.0, body.top() + 4.0), Pos2::new(card.right() - 6.0, body.bottom() - 4.0));
                let thumb_h = (track.height() * body.height() / content_h).max(28.0);
                let t = scroll / max_scroll;
                let thumb = Rect::from_min_size(Pos2::new(track.left(), track.top() + (track.height() - thumb_h) * t), Vec2::new(track.width(), thumb_h));
                let resp = ui.interact(thumb.expand2(Vec2::new(4.0, 0.0)), Id::new("update-scroll"), Sense::drag());
                if resp.dragged() {
                    scroll = (scroll + resp.drag_delta().y * max_scroll / (track.height() - thumb_h).max(1.0)).clamp(0.0, max_scroll);
                }
                let h = ui.ctx().animate_bool_with_time(Id::new("update-scroll-h"), resp.hovered() || resp.dragged(), 0.1);
                let p = ui.painter();
                p.rect_filled(track, widgets::cr(3.0), with_alpha(theme.stroke, 0.35));
                p.rect_filled(thumb, widgets::cr(3.0), lerp_color(with_alpha(theme.text_faint, 0.8), theme.text_dim, h));
            }
            let p = ui.painter();
            p.line_segment([Pos2::new(x0, body.bottom() + 4.0), Pos2::new(x0 + w, body.bottom() + 4.0)], Stroke::new(1.0, with_alpha(theme.stroke, 0.7)));
            let width = |label: &str| p.layout_no_wrap(label.to_string(), bold(13.0), theme.text).size().x + 40.0;
            let (wa, wl) = (width(&action).max(120.0), width(tr("Later")).max(90.0));
            let ra = Rect::from_min_size(Pos2::new(card.right() - 28.0 - wa, card.bottom() - 54.0), Vec2::new(wa, 36.0));
            let rl = Rect::from_min_size(Pos2::new(ra.left() - 10.0 - wl, ra.top()), Vec2::new(wl, 36.0));
            mark("update-later", rl);
            mark("update-go", ra);
            later = widgets::button(ui, rl, Id::new("update-later"), tr("Later"), None, BtnStyle::Subtle, &theme).clicked();
            go = widgets::button_ex(ui, ra, Id::new("update-go"), &action, None, BtnStyle::Primary, &theme, enabled).clicked();
        });
        if go {
            match state {
                UpState::Ready(_) => crate::update::restart(),
                UpState::Available(r) => {
                    self.update_restart = true;
                    self.updater.install(r, ctx.clone());
                }
                _ => {}
            }
        }
        if later || bd {
            // the ribbon stays; an update already started goes on in the background
            self.update_restart = false;
            return None;
        }
        Some(Modal::Update { scroll, content_h })
    }

    fn error_modal(&mut self, ctx: &egui::Context, t: String, message: String) -> Option<Modal> {
        let theme = self.theme.clone();
        let mut close = false;
        let bd = modal_frame(ctx, self.modal_opened, Vec2::new(460.0, 220.0), &theme, |ui, card| {
            title(ui, card, &t, None, &theme);
            wrapped(ui, card.left_top() + Vec2::new(28.0, 66.0), card.width() - 56.0, &message, font(13.0), theme.text_dim);
            let b = Rect::from_min_size(Pos2::new(card.right() - 128.0, card.bottom() - 60.0), Vec2::new(100.0, 36.0));
            close = widgets::button(ui, b, Id::new("err-ok"), tr("OK"), None, BtnStyle::Primary, &theme).clicked();
        });
        if close || bd { None } else { Some(Modal::Error { title: t, message }) }
    }

    fn settings_modal(&mut self, ctx: &egui::Context) -> Option<Modal> {
        let theme = self.theme.clone();
        let themes = self.themes.clone();
        let mut close = false;
        let mut new_theme: Option<String> = None;
        let mut s = self.settings.clone();
        let upd = self.updater.state();
        let mut check_now = false;
        let gl_error = self.gl_error.clone();
        let mut picker = self.lang_picker;
        let mut lang_btn = Rect::NOTHING;
        let mut new_lang: Option<String> = None;
        let mut scroll = self.settings_scroll;
        let mut content_h = self.settings_content_h;
        let bd = modal_frame(ctx, self.modal_opened, Vec2::new(620.0, 760.0), &theme, |ui, card| {
            title(ui, card, tr("Settings"), Some(tr("Appearance, sounds and behaviour.")), &theme);
            close = close_button(ui, card, &theme);
            let x0 = card.left() + 28.0;
            let w = card.width() - 56.0;
            // Scrollable middle: title and footer stay put.
            let body = Rect::from_min_max(Pos2::new(card.left(), card.top() + 88.0), Pos2::new(card.right(), card.bottom() - 66.0));
            let max_scroll = (content_h - body.height()).max(0.0);
            if ui.rect_contains_pointer(body) {
                scroll -= ui.input(|i| i.smooth_scroll_delta.y);
            }
            scroll = scroll.clamp(0.0, max_scroll);
            let mut end_y = 0.0;
            ui.scope_builder(egui::UiBuilder::new().max_rect(body), |ui| {
                ui.set_clip_rect(body.intersect(ui.clip_rect()));
                let top = body.top() + 8.0 - scroll;
                let mut y = top;
                ui.painter().text(Pos2::new(x0, y), Align2::LEFT_TOP, tr("THEME"), bold(11.0), theme.text_faint);
                y += 20.0;
                let cols = 4;
                let gap = 10.0;
                let tw = (w - gap * (cols as f32 - 1.0)) / cols as f32;
                let th = 76.0;
                for (k, t) in themes.iter().enumerate() {
                    let r = Rect::from_min_size(Pos2::new(x0 + (k % cols) as f32 * (tw + gap), y + (k / cols) as f32 * (th + gap)), Vec2::new(tw, th));
                    mark(format!("theme:{}", t.name), r);
                    if theme_swatch(ui, r, t, t.name == theme.name, self.time).clicked() {
                        new_theme = Some(t.name.to_string());
                    }
                }
                y += ((themes.len() + cols - 1) / cols) as f32 * (th + gap) + 12.0;

                // language
                let lang_row = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 44.0));
                {
                    let p = ui.painter();
                    p.text(Pos2::new(x0, lang_row.top() + 12.0), Align2::LEFT_CENTER, tr("Language"), bold(13.5), theme.text);
                    p.text(Pos2::new(x0, lang_row.top() + 30.0), Align2::LEFT_CENTER, tr("Automatic follows your system language"), font(11.5), theme.text_dim);
                }
                let current = if s.language == "auto" {
                    trf("Automatic ({language})", &[("language", &crate::i18n::lang(crate::i18n::current()).native)])
                } else {
                    crate::i18n::lang(&s.language).native.to_string()
                };
                let lb = Rect::from_min_size(Pos2::new(x0 + w - 220.0, lang_row.top() + 6.0), Vec2::new(220.0, 32.0));
                lang_btn = lb;
            if widgets::button(ui, lb, Id::new("lang-btn"), &current, Some(Icon::Forward), BtnStyle::Subtle, &theme).clicked() {
                    picker = !picker;
                }
                y += 50.0;

                // chart style: sunburst or treemap
                {
                    let p = ui.painter();
                    p.text(Pos2::new(x0, y + 12.0), Align2::LEFT_CENTER, tr("Chart style"), bold(13.5), theme.text);
                    p.text(Pos2::new(x0, y + 30.0), Align2::LEFT_CENTER, tr("Rings (sunburst) or nested boxes (treemap)"), font(11.5), theme.text_dim);
                }
                for (k, (value, label)) in [("sunburst", tr("Sunburst")), ("treemap", tr("Treemap"))].into_iter().enumerate() {
                    let r = Rect::from_min_size(Pos2::new(x0 + w - 220.0 + k as f32 * 112.0, y + 6.0), Vec2::new(108.0, 32.0));
                    let style = if s.chart_style == value { BtnStyle::Primary } else { BtnStyle::Subtle };
                    if widgets::button(ui, r, Id::new(("chart-style", k)), label, None, style, &theme).clicked() {
                        s.chart_style = value.to_string();
                    }
                }
                y += 50.0;

                let rows: [(&str, &str, u8); 7] = [
                    (tr("Sound effects"), tr("Plops, crunches and a little fanfare"), 0),
                    (tr("Shader effects"), tr("GPU-rendered, anti-aliased segments (turn off on very old GPUs)"), 1),
                    (tr("Watch for changes"), tr("Update the chart when files change on disk"), 2),
                    (tr("Check for updates"), tr("Look for new releases on GitHub at launch"), 3),
                (tr("Install updates automatically"), tr("Download new versions in the background and apply them on restart"), 6),
                    (tr("Personalized sponsors"), tr("Picked on this computer from disk categories; nothing about you is sent"), 4),
                    (tr("Anonymous sponsor stats"), tr("Daily view totals and click counts, with no ID of any kind"), 5),
                ];
                for (label, sub, k) in rows {
                    let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 44.0));
                    let p = ui.painter();
                    p.text(Pos2::new(r.left(), r.top() + 12.0), Align2::LEFT_CENTER, label, bold(13.5), theme.text);
                    p.text(Pos2::new(r.left(), r.top() + 30.0), Align2::LEFT_CENTER, sub, font(11.5), theme.text_dim);
                    let tgl = Rect::from_center_size(Pos2::new(r.right() - 22.0, r.center().y), Vec2::new(44.0, 26.0));
                    let v = match k {
                        0 => &mut s.sound,
                        1 => &mut s.shader_fx,
                        2 => &mut s.watch_fs,
                        3 => &mut s.auto_update,
                        4 => &mut s.personalized_sponsors,
                    6 => &mut s.auto_install,
                        _ => &mut s.sponsor_measurement,
                    };
                    widgets::toggle(ui, tgl, Id::new(("set-toggle", k)), v, &theme);
                    y += 46.0;
                }
                // Transparency: exactly what the sponsor feature knows, all local.
                let sig = self.sponsors.signals();
                let mut known: Vec<&str> = sig.interests.iter().map(|i| i.label()).collect();
                known.sort();
                let interests = if !s.personalized_sponsors { tr("off").to_string() } else if known.is_empty() { tr("none yet").to_string() } else { known.join(", ") };
                let local = trf("Known only on this device: {interests}  ·  views waiting to be reported: {views}", &[("interests", &interests), ("views", &self.sponsors.pending_views())]);
                let local = widgets::truncate(ui.painter(), &local, &font(11.0), w);
                ui.painter().text(Pos2::new(x0, y + 4.0), Align2::LEFT_CENTER, local, font(11.0), theme.text_faint);
                y += 22.0;
                let p = ui.painter();
                p.text(Pos2::new(x0, y + 12.0), Align2::LEFT_CENTER, tr("Chart depth"), bold(13.5), theme.text);
                p.text(Pos2::new(x0, y + 30.0), Align2::LEFT_CENTER, trf("{rings} rings — fewer is faster on old machines", &[("rings", &s.rings)]), font(11.5), theme.text_dim);
                let sr = Rect::from_min_size(Pos2::new(x0 + w - 200.0, y + 8.0), Vec2::new(200.0, 28.0));
                widgets::stepper(ui, sr, Id::new("rings"), &mut s.rings, 3, 9, &theme);
                y += 50.0;

                // system integration: the folder menu and the terminal command
                let folder_menu = if cfg!(target_os = "macos") {
                    tr("Adds “Scan with SquirrelDisk” to Quick Actions when you right-click a folder in Finder")
                } else if cfg!(windows) {
                    tr("Adds “Scan with SquirrelDisk” when you right-click a folder (under “Show more options” on Windows 11)")
                } else {
                    tr("Adds “Scan with SquirrelDisk” to your file manager, or to its “Open with” menu")
                };
                let p = ui.painter();
                p.text(Pos2::new(x0, y + 12.0), Align2::LEFT_CENTER, tr("Folder menu"), bold(13.5), theme.text);
                let sub = widgets::truncate(p, folder_menu, &font(11.5), w - 60.0);
                p.text(Pos2::new(x0, y + 30.0), Align2::LEFT_CENTER, sub, font(11.5), theme.text_dim);
                let tgl = Rect::from_center_size(Pos2::new(x0 + w - 22.0, y + 22.0), Vec2::new(44.0, 26.0));
                widgets::toggle(ui, tgl, Id::new("set-folder-menu"), &mut s.folder_menu, &theme);
                y += 46.0;

                use super::integration::Cli;
                let status = super::integration::cli_status();
                let installing = self.cli_job.is_some();
                let sub = match &status {
                    Cli::Installed(link) if !cfg!(target_os = "linux") || super::integration::cli_on_path(link) => trf("Type {command} in a terminal", &[("command", &"squirreldisk scan <folder>")]),
                    Cli::Installed(link) => trf("Linked at {path}, but that folder isn't on your PATH", &[("path", &link.display())]),
                    Cli::Missing(_) => trf("Scan folders from a terminal, without the window: {command}", &[("command", &"squirreldisk scan <folder>")]),
                    Cli::Taken(link) => trf("{path} already belongs to another program", &[("path", &link.display())]),
                    Cli::Unavailable(why) => why.clone(),
                };
                let p = ui.painter();
                p.text(Pos2::new(x0, y + 12.0), Align2::LEFT_CENTER, tr("Command-line tool"), bold(13.5), theme.text);
                let room = if matches!(status, Cli::Missing(_)) { w - 130.0 } else { w };
                let sub = widgets::truncate(p, &sub, &font(11.5), room);
                p.text(Pos2::new(x0, y + 30.0), Align2::LEFT_CENTER, sub, font(11.5), theme.text_dim);
                if matches!(status, Cli::Missing(_)) {
                    let b = Rect::from_min_size(Pos2::new(x0 + w - 116.0, y + 6.0), Vec2::new(116.0, 32.0));
                    let label = if installing { tr("Installing…") } else { tr("Install") };
                    if widgets::button_ex(ui, b, Id::new("cli-install"), label, None, BtnStyle::Subtle, &theme, !installing).clicked() {
                        let job = Arc::new(Mutex::new(None));
                        let (slot, ctx) = (job.clone(), ui.ctx().clone());
                        std::thread::spawn(move || {
                            *slot.lock().unwrap() = Some(super::integration::install_cli(false));
                            ctx.request_repaint();
                        });
                        self.cli_job = Some(job);
                    }
                }
                y += 50.0;

                end_y = y - top + 16.0;
            });
            content_h = end_y;
            if max_scroll > 0.0 {
                // soft fades hint that there is more
                let p = ui.painter();
                let bg = lerp_color(theme.surface, theme.bg_top, 0.3);
                if scroll > 1.0 {
                    let r = Rect::from_min_size(body.left_top(), Vec2::new(body.width() - 14.0, 18.0));
                    widgets::vgradient(p, r, bg, with_alpha(bg, 0.0));
                }
                if scroll < max_scroll - 1.0 {
                    let r = Rect::from_min_max(Pos2::new(body.left(), body.bottom() - 18.0), Pos2::new(body.right() - 14.0, body.bottom()));
                    widgets::vgradient(p, r, with_alpha(bg, 0.0), bg);
                }
                // custom scrollbar
                let track = Rect::from_min_max(Pos2::new(card.right() - 11.0, body.top() + 4.0), Pos2::new(card.right() - 6.0, body.bottom() - 4.0));
                let thumb_h = (track.height() * body.height() / content_h).max(28.0);
                let t = scroll / max_scroll;
                let thumb = Rect::from_min_size(Pos2::new(track.left(), track.top() + (track.height() - thumb_h) * t), Vec2::new(track.width(), thumb_h));
                let resp = ui.interact(thumb.expand2(Vec2::new(4.0, 0.0)), Id::new("settings-scroll"), Sense::drag());
                if resp.dragged() {
                    scroll = (scroll + resp.drag_delta().y * max_scroll / (track.height() - thumb_h).max(1.0)).clamp(0.0, max_scroll);
                }
                let h = ui.ctx().animate_bool_with_time(Id::new("settings-scroll-h"), resp.hovered() || resp.dragged(), 0.12);
                let p = ui.painter();
                p.rect_filled(track, widgets::cr(3.0), with_alpha(theme.stroke, 0.35));
                p.rect_filled(thumb, widgets::cr(3.0), lerp_color(with_alpha(theme.text_faint, 0.8), theme.text_dim, h));
            }
            let y = card.bottom() - 62.0;
            let p = ui.painter();
            p.line_segment([Pos2::new(x0, y), Pos2::new(x0 + w, y)], Stroke::new(1.0, with_alpha(theme.stroke, 0.7)));
            let status = match &upd {
                UpState::Idle => "".to_string(),
                UpState::Checking => tr("Checking…").to_string(),
                UpState::UpToDate => tr("You're up to date").to_string(),
                UpState::Available(r) => trf("Version {version} is available", &[("version", &r.version)]),
                UpState::Downloading => tr("Downloading update…").to_string(),
                UpState::Ready(v) => trf("{version} is ready — restart to update", &[("version", v)]),
                UpState::Failed(e) => trf("Update check failed: {error}", &[("error", e)]),
            };
            let mut line = format!("SquirrelDisk {}  ·  {}", env!("CARGO_PKG_VERSION"), status);
            if let Some(e) = &gl_error {
                line = format!("{line}  ·  {}", trf("CPU renderer ({reason})", &[("reason", e)]));
            }
            // the button grows with its (translated) label
            let bw = (p.layout_no_wrap(tr("Check for updates").to_string(), bold(13.0), theme.text).size().x + 52.0).clamp(160.0, w * 0.55);
            let line = widgets::truncate(p, &line, &font(12.0), w - bw - 12.0);
            p.text(Pos2::new(x0, y + 26.0), Align2::LEFT_CENTER, line, font(12.0), theme.text_dim);
            let b = Rect::from_min_size(Pos2::new(x0 + w - bw, y + 10.0), Vec2::new(bw, 32.0));
            check_now = widgets::button(ui, b, Id::new("check-upd"), tr("Check for updates"), Some(Icon::Refresh), BtnStyle::Subtle, &theme).clicked();
            if picker {
                // grid of languages drawn over the settings card
                let cols = 3;
                let (cw, ch) = ((w - 16.0) / cols as f32, 30.0);
                let n = crate::i18n::LANGS.len() + 1;
                let rows_n = n.div_ceil(cols);
                let pr = Rect::from_min_size(Pos2::new(x0, card.top() + 90.0), Vec2::new(w, rows_n as f32 * ch + 56.0));
                // a click anywhere else closes the picker
                if ui.input(|i| i.pointer.any_pressed()) {
                    if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                        if !pr.contains(pos) && !lang_btn.contains(pos) {
                            picker = false;
                        }
                    }
                }
                let p = ui.painter();
                widgets::shadow(p, pr, 12.0, 1.2, &theme);
                p.rect_filled(pr, widgets::cr(12.0), theme.surface_hi);
                p.rect_stroke(pr, widgets::cr(12.0), Stroke::new(1.0, theme.stroke), egui::StrokeKind::Inside);
                p.text(pr.left_top() + Vec2::new(14.0, 20.0), Align2::LEFT_CENTER, tr("Language"), bold(13.0), theme.text);
                let codes: Vec<(&str, String)> = std::iter::once(("auto", tr("Automatic").to_string()))
                    .chain(crate::i18n::LANGS.iter().map(|l| (l.code, l.native.to_string())))
                    .collect();
                for (k, (code, name)) in codes.iter().enumerate() {
                    let cell = Rect::from_min_size(
                        Pos2::new(pr.left() + 8.0 + (k % cols) as f32 * cw, pr.top() + 40.0 + (k / cols) as f32 * ch),
                        Vec2::new(cw - 4.0, ch - 4.0),
                    );
                    let id = Id::new(("lang", *code));
                    let resp = ui.interact(cell, id, Sense::click());
                    let selected = s.language == *code;
                    let h = ui.ctx().animate_bool_with_time(id, resp.hovered(), 0.08);
                    let p = ui.painter();
                    let fill = if selected { with_alpha(theme.accent, 0.35) } else { with_alpha(theme.surface, h) };
                    p.rect_filled(cell, widgets::cr(6.0), fill);
                    p.text(Pos2::new(cell.left() + 10.0, cell.center().y), Align2::LEFT_CENTER, name, font(13.0), theme.text);
                    if resp.hovered() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if resp.clicked() {
                        new_lang = Some(code.to_string());
                        picker = false;
                    }
                }
            }
        });
        if check_now {
            self.updater.check(ctx.clone());
        }
        if picker != self.lang_picker {
            // native names need every script's font while the picker is open
            crate::ui::app::install_fonts(ctx, crate::i18n::current(), picker);
        }
        self.lang_picker = picker;
        self.settings_scroll = scroll;
        self.settings_content_h = content_h;
        if let Some(code) = new_lang {
            s.language = code.clone();
            self.set_language(ctx, &code);
            self.sfx(Sfx::Blip);
        }
        if s.sound && !self.settings.sound {
            self.settings.sound = true;
            self.sfx(Sfx::Plop);
        }
        let rings_changed = s.rings != self.settings.rings;
        if rings_changed {
            self.sfx(Sfx::Blip);
        }
        if let Some(n) = new_theme {
            s.theme = n.clone();
            self.theme = super::theme::by_name(&n);
            self.sfx(Sfx::Blip);
        }
        if s.folder_menu != self.settings.folder_menu {
            if let Err(e) = super::integration::set_folder_menu(s.folder_menu) {
                s.folder_menu = self.settings.folder_menu;
                self.toasts.push(e, self.theme.danger);
            }
        }
        if let Some(Some(done)) = self.cli_job.as_ref().map(|j| j.lock().unwrap().take()) {
            self.cli_job = None;
            if let Err(e) = done {
                self.toasts.push(trf("Couldn't install the command: {error}", &[("error", &e)]), self.theme.danger);
            }
        }
        if !s.personalized_sponsors && self.settings.personalized_sponsors {
            self.sponsors.forget_interests();
        }
        let changed = serde_json::to_string(&s).ok() != serde_json::to_string(&self.settings).ok();
        self.settings = s;
        if changed {
            self.settings.save();
        }
        if close || bd { None } else { Some(Modal::Settings) }
    }

    fn ssh_modal(&mut self, ctx: &egui::Context, mut host: String, mut path: String) -> Option<Modal> {
        let theme = self.theme.clone();
        let mut close = false;
        let mut go = false;
        let mut hosts: Vec<String> = self.settings.ssh_history.clone();
        for h in &self.ssh_hosts {
            if !hosts.contains(h) {
                hosts.push(h.clone());
            }
        }
        let bd = modal_frame(ctx, self.modal_opened, Vec2::new(560.0, 420.0), &theme, |ui, card| {
            title(ui, card, tr("Scan a remote server"), Some(tr("Over SSH, using your keys and ~/.ssh/config.")), &theme);
            close = close_button(ui, card, &theme);
            let x0 = card.left() + 28.0;
            let w = card.width() - 56.0;
            let mut y = card.top() + 96.0;
            let p = ui.painter();
            p.text(Pos2::new(x0, y), Align2::LEFT_TOP, tr("HOST"), bold(11.0), theme.text_faint);
            y += 18.0;
            let r = widgets::text_input(ui, Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 38.0)), Id::new("ssh-host"), &mut host, "user@server.example.com", &theme);
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go = true;
            }
            y += 46.0;
            // host chips
            let mut x = x0;
            for h in hosts.iter().take(8) {
                let wch = ui.painter().layout_no_wrap(h.clone(), font(12.0), Color32::WHITE).size().x + 20.0;
                if x + wch > x0 + w {
                    break;
                }
                let cr_ = Rect::from_min_size(Pos2::new(x, y), Vec2::new(wch, 26.0));
                let id = Id::new(("chip", h));
                let resp = ui.interact(cr_, id, Sense::click());
                let hh = ui.ctx().animate_bool_with_time(id, resp.hovered() || &host == h, 0.1);
                ui.painter().rect_filled(cr_, cr(6.0), lerp_color(theme.surface_hi, with_alpha(theme.accent, 0.5), hh));
                ui.painter().text(cr_.center(), Align2::CENTER_CENTER, h, font(12.0), theme.text);
                if resp.clicked() {
                    host = h.clone();
                }
                x += wch + 6.0;
            }
            if !hosts.is_empty() {
                y += 36.0;
            }
            ui.painter().text(Pos2::new(x0, y), Align2::LEFT_TOP, tr("PATH"), bold(11.0), theme.text_faint);
            y += 18.0;
            widgets::text_input(ui, Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 38.0)), Id::new("ssh-path"), &mut path, "/", &theme);
            y += 50.0;
            wrapped(
                ui,
                Pos2::new(x0, y),
                w,
                tr("SquirrelDisk installs a tiny agent in ~/.cache/squirreldisk on the server when possible, otherwise it uses find or du. If your key has a passphrase, you'll be asked for it."),
                font(11.5),
                theme.text_faint,
            );
            let b = Rect::from_min_size(Pos2::new(card.right() - 150.0, card.bottom() - 60.0), Vec2::new(122.0, 36.0));
            go |= widgets::button_ex(ui, b, Id::new("ssh-go"), tr("Connect"), Some(Icon::Bolt), BtnStyle::Primary, &theme, !host.trim().is_empty()).clicked();
            let c = Rect::from_min_size(Pos2::new(card.right() - 260.0, card.bottom() - 60.0), Vec2::new(100.0, 36.0));
            close |= widgets::button(ui, c, Id::new("ssh-cancel"), tr("Cancel"), None, BtnStyle::Ghost, &theme).clicked();
        });
        if go && !host.trim().is_empty() {
            let h = host.trim().to_string();
            self.settings.ssh_history.retain(|x| x != &h);
            self.settings.ssh_history.insert(0, h.clone());
            self.settings.ssh_history.truncate(10);
            self.settings.save();
            let p = if path.trim().is_empty() { "/".to_string() } else { path.trim().to_string() };
            self.modal = None;
            self.start_session(Target::Ssh { host: h, path: p });
            return None;
        }
        if close || bd { None } else { Some(Modal::Ssh { host, path }) }
    }

    #[allow(clippy::too_many_arguments)]
    fn confirm_delete_modal(
        &mut self,
        ctx: &egui::Context,
        session: usize,
        items: Vec<super::app::DeleteItem>,
        mut mode: usize,
        mut backup_folder: String,
        mut backup_remote: String,
        mut ack: bool,
        mut secure: bool,
    ) -> Option<Modal> {
        let theme = self.theme.clone();
        let Some(s) = self.sessions.get(session) else { return None };
        let local = s.source().is_local();
        let has_rclone = matches!(*self.rclone.lock().unwrap(), super::app::RcloneState::Ready(_));
        let ok_items: Vec<&super::app::DeleteItem> = items.iter().filter(|i| !i.verdict.is_forbidden()).collect();
        let total: u64 = ok_items.iter().map(|i| i.size).sum();
        let caution = items.iter().any(|i| matches!(i.verdict, Verdict::Caution(_)));
        let mut close = false;
        let mut confirm = false;
        let mut browse = false;
        let list_rows = items.len().min(5);
        let show_secure = mode == 1 && local;
        let height = 330.0 + list_rows as f32 * 44.0 + if caution { 36.0 } else { 0.0 } + if mode >= 2 { 52.0 } else { 0.0 } + if show_secure { 58.0 } else { 0.0 };
        let bd = modal_frame(ctx, self.modal_opened, Vec2::new(640.0, height), &theme, |ui, card| {
            let n = ok_items.len();
            let t = if n == 1 { tr("Delete 1 item?").to_string() } else { trf("Delete {count} items?", &[("count", &n)]) };
            title(ui, card, &t, Some(&trf("{size} will be freed", &[("size", &fmt_size(total))])), &theme);
            close = close_button(ui, card, &theme);
            let x0 = card.left() + 28.0;
            let w = card.width() - 56.0;
            let mut y = card.top() + 92.0;
            for it in items.iter().take(5) {
                let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 40.0));
                let p = ui.painter();
                let (icon, col, note) = match &it.verdict {
                    Verdict::Ok => (Icon::Check, theme.ok, None),
                    Verdict::Caution(why) => (Icon::Warning, theme.warn, Some(tr_reason(why))),
                    Verdict::Forbidden(why) => (Icon::Shield, theme.danger, Some(trf("protected, will be skipped: {reason}", &[("reason", &tr_reason(why))]))),
                };
                p.rect_filled(r, cr(10.0), with_alpha(theme.bg_bottom, 0.45));
                widgets::draw_icon(p, icon, Rect::from_center_size(Pos2::new(r.left() + 18.0, r.center().y), Vec2::splat(14.0)), col);
                let lw = w - 150.0;
                p.text(Pos2::new(r.left() + 36.0, r.top() + 13.0), Align2::LEFT_CENTER, widgets::truncate(p, &it.name, &bold(12.5), lw), bold(12.5), if it.verdict.is_forbidden() { theme.text_faint } else { theme.text });
                let second = note.unwrap_or_else(|| it.path.clone());
                p.text(Pos2::new(r.left() + 36.0, r.top() + 28.0), Align2::LEFT_CENTER, widgets::truncate(p, &second, &font(11.0), lw), font(11.0), if it.verdict == Verdict::Ok { theme.text_faint } else { col });
                p.text(Pos2::new(r.right() - 12.0, r.center().y), Align2::RIGHT_CENTER, fmt_size(it.size), bold(12.5), theme.text_dim);
                y += 44.0;
            }
            if items.len() > 5 {
                ui.painter().text(Pos2::new(x0 + 4.0, y), Align2::LEFT_TOP, trf("and {count} more…", &[("count", &(items.len() - 5))]), font(12.0), theme.text_faint);
                y += 20.0;
            }
            y += 8.0;
            // modes
            let gap = 10.0;
            let cw = (w - gap) / 2.0;
            let modes: [(&str, &str, Icon, bool); 4] = [
                (tr("Move to Trash"), tr("Recoverable from the system trash"), Icon::Trash, local),
                (tr("Delete permanently"), tr("Frees space now, no undo"), Icon::Bolt, true),
                (tr("Back up, then delete"), tr("Copy to a folder (e.g. external disk)"), Icon::External, true),
                (tr("Cloud backup, then delete"), if has_rclone { tr("Upload with rclone first") } else { tr("Needs rclone") }, Icon::Cloud, local && has_rclone),
            ];
            for (k, (tt, sub, icon, en)) in modes.iter().enumerate() {
                let r = Rect::from_min_size(Pos2::new(x0 + (k % 2) as f32 * (cw + gap), y + (k / 2) as f32 * 62.0), Vec2::new(cw, 54.0));
                mark(format!("mode-{k}"), r);
                if widgets::choice_card(ui, r, Id::new(("mode", k)), mode == k, tt, sub, *icon, &theme, *en).clicked() {
                    mode = k;
                }
            }
            y += 128.0;
            if mode == 2 {
                let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w - 110.0, 38.0));
                widgets::text_input(ui, r, Id::new("bk-folder"), &mut backup_folder, tr("Backup folder, e.g. /Volumes/External"), &theme);
                let b = Rect::from_min_size(Pos2::new(x0 + w - 100.0, y + 2.0), Vec2::new(100.0, 34.0));
                browse = widgets::button(ui, b, Id::new("bk-browse"), tr("Browse…"), Some(Icon::Folder), BtnStyle::Subtle, &theme).clicked();
                y += 52.0;
            } else if mode == 3 {
                let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 38.0));
                widgets::text_input(ui, r, Id::new("bk-remote"), &mut backup_remote, "remote:bucket/backups", &theme);
                y += 52.0;
            }
            if show_secure {
                let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 24.0));
                mark("secure", r);
                widgets::checkbox(ui, r, Id::new("secure"), &mut secure, tr("Secure erase: overwrite files before deleting them"), &theme);
                let hint = tr("3 passes (DoD 5220.22-M). On SSDs and APFS some old data may survive: disk encryption protects it fully.");
                wrapped(ui, Pos2::new(x0 + 28.0, y + 22.0), w - 28.0, hint, font(11.0), theme.text_faint);
                y += 58.0;
            }
            if caution {
                let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 28.0));
                widgets::checkbox(ui, r, Id::new("ack"), &mut ack, tr("I know some items are app or system data and want to delete them anyway"), &theme);
            }
            let backup_ok = match mode {
                2 => !backup_folder.trim().is_empty() && std::path::Path::new(backup_folder.trim()).is_dir(),
                3 => backup_remote.contains(':'),
                _ => true,
            };
            let enabled = !ok_items.is_empty() && backup_ok && (!caution || ack);
            let label = match mode {
                0 => tr("Move to Trash"),
                2 | 3 => tr("Back up & delete"),
                _ if secure && show_secure => tr("Securely erase"),
                _ => tr("Delete forever"),
            };
            let b = Rect::from_min_size(Pos2::new(card.right() - 196.0, card.bottom() - 60.0), Vec2::new(168.0, 38.0));
            mark("del-go", b);
            confirm = widgets::button_ex(ui, b, Id::new("del-go"), label, Some(Icon::Trash), BtnStyle::Danger, &theme, enabled).clicked();
            let c = Rect::from_min_size(Pos2::new(card.right() - 306.0, card.bottom() - 60.0), Vec2::new(100.0, 38.0));
            close |= widgets::button(ui, c, Id::new("del-cancel"), tr("Cancel"), None, BtnStyle::Ghost, &theme).clicked();
            if mode == 2 && !backup_folder.trim().is_empty() && !backup_ok {
                ui.painter().text(Pos2::new(x0, card.bottom() - 40.0), Align2::LEFT_CENTER, tr("Folder not found"), font(12.0), theme.danger);
            }
        });
        if browse {
            if let Some(p) = rfd::FileDialog::new().set_title(tr("Choose where to put the backup")).pick_folder() {
                backup_folder = p.to_string_lossy().into_owned();
            }
        }
        if confirm {
            let m = match mode {
                0 => Mode::Trash,
                2 => {
                    self.settings.backup_folder = Some(backup_folder.trim().to_string());
                    Mode::BackupFolder(backup_folder.trim().into())
                }
                3 => {
                    self.settings.backup_remote = Some(backup_remote.trim().to_string());
                    Mode::BackupRclone(backup_remote.trim().to_string())
                }
                _ if secure && local => Mode::SecureErase,
                _ => Mode::Permanent,
            };
            self.settings.save();
            self.start_delete(session, items, m);
            return None; // start_delete opened the progress modal
        }
        if close || bd {
            None
        } else {
            Some(Modal::ConfirmDelete { session, items, mode, backup_folder, backup_remote, ack, secure })
        }
    }

    fn deleting_modal(&mut self, ctx: &egui::Context, session: usize, mut finished_at: Option<Instant>) -> Option<Modal> {
        let theme = self.theme.clone();
        let Some(job) = self.sessions.get(session).and_then(|s| s.delete.clone()) else { return None };
        let finished = job.finished.load(Ordering::Relaxed);
        // secure erase waits for an answer about the shared files
        if !finished && job.asking.load(Ordering::Relaxed) && job.answer.lock().unwrap().is_none() {
            self.modal_opened = Instant::now();
            return self.shared_files_modal(ctx, session, false, false, 0.0, None);
        }
        if finished && finished_at.is_none() {
            finished_at = Some(Instant::now());
            let errs = job.errors.lock().unwrap().len();
            let freed = job.freed.load(Ordering::Relaxed);
            if freed > 0 {
                self.sfx(Sfx::Success);
                let colors: Vec<Color32> = theme.wheel.iter().map(|c| Color32::from_rgb(c[0], c[1], c[2])).collect();
                self.particles.confetti(ctx.content_rect(), &colors);
            } else if errs > 0 {
                self.sfx(Sfx::Error);
            }
        }
        let frac = job.fraction();
        let freed = job.freed.load(Ordering::Relaxed);
        let total = job.total_bytes.load(Ordering::Relaxed);
        let errors = job.errors.lock().unwrap().clone();
        let phase = job.phase.lock().unwrap().clone();
        let current = job.current.lock().unwrap().clone();
        let backup = job.backup_location.lock().unwrap().clone();
        let items_done = job.done_items.load(Ordering::Relaxed);
        let items_total = job.total_items.load(Ordering::Relaxed);
        let mut close = false;
        let mut cancel = false;
        // secure erase: what became of the files shared with other places
        let count = |n: u64| crate::tree::fmt_count(n);
        let (unlinked, kept, erased) = (job.unlinked.load(Ordering::Relaxed), job.kept.load(Ordering::Relaxed), job.erased_everywhere.load(Ordering::Relaxed));
        let note: Option<(String, &str)> = if !finished {
            None
        } else if unlinked == 1 {
            Some((tr("1 file was removed here, but not overwritten").to_string(), tr("The data also has a name elsewhere, so it is still on this disk.")))
        } else if unlinked > 1 {
            Some((trf("{count} files were removed here, but not overwritten", &[("count", &count(unlinked))]), tr("The data also has a name elsewhere, so it is still on this disk.")))
        } else if kept == 1 {
            Some((tr("1 shared file was kept").to_string(), tr("Nothing was changed there.")))
        } else if kept > 1 {
            Some((trf("{count} shared files were kept", &[("count", &count(kept))]), tr("Nothing was changed there.")))
        } else if erased == 1 {
            Some((tr("1 shared file was erased everywhere").to_string(), tr("The other names are still there, but empty.")))
        } else if erased > 1 {
            Some((trf("{count} shared files were erased everywhere", &[("count", &count(erased))]), tr("The other names are still there, but empty.")))
        } else {
            None
        };
        let mut show_shared = false;
        let h = 380.0 + if errors.is_empty() { 0.0 } else { 90.0 } + if note.is_some() { 66.0 } else { 0.0 };
        let time = self.time;
        modal_frame(ctx, self.modal_opened, Vec2::new(if note.is_some() { 580.0 } else { 520.0 }, h), &theme, |ui, card| {
            let p = ui.painter();
            let c = Pos2::new(card.center().x, card.top() + 120.0);
            let disp = ui.ctx().animate_value_with_time(Id::new("del-frac"), if finished { 1.0 } else { frac }, 0.25);
            // glowing ring
            widgets::glow(p, c, 110.0, with_alpha(if finished { theme.ok } else { theme.danger }, 0.18));
            p.circle_stroke(c, 70.0, Stroke::new(10.0, with_alpha(theme.bg_bottom, 0.8)));
            let n = 120;
            let seg = ((disp * n as f32) as usize).max(1);
            for i in 0..seg {
                let a0 = -TAU / 4.0 + TAU * i as f32 / n as f32;
                let a1 = -TAU / 4.0 + TAU * (i + 1) as f32 / n as f32;
                let col = lerp_color(theme.accent2, if finished { theme.ok } else { theme.danger }, i as f32 / n as f32);
                p.line_segment([c + Vec2::angled(a0) * 70.0, c + Vec2::angled(a1) * 70.0], Stroke::new(10.0, col));
            }
            if !finished {
                let a = time as f32 * 3.0;
                p.circle_filled(c + Vec2::angled(a) * 86.0, 3.0, with_alpha(theme.danger, 0.8));
            }
            if finished {
                widgets::draw_icon(p, Icon::Check, Rect::from_center_size(c - Vec2::new(0.0, 14.0), Vec2::splat(30.0)), theme.ok);
                p.text(c + Vec2::new(0.0, 22.0), Align2::CENTER_CENTER, tr("Done"), display(18.0), theme.text);
            } else {
                p.text(c - Vec2::new(0.0, 6.0), Align2::CENTER_CENTER, format!("{:.0}%", disp * 100.0), display(30.0), theme.text);
                p.text(c + Vec2::new(0.0, 22.0), Align2::CENTER_CENTER, format!("{items_done} / {items_total}"), font(12.0), theme.text_dim);
            }
            let mut y = card.top() + 222.0;
            let headline = if finished {
                trf("Freed {size}", &[("size", &fmt_size(freed))])
            } else {
                trf("{phase}… {freed} freed of {total}", &[("phase", &tr_phase(&phase)), ("freed", &fmt_size(freed)), ("total", &fmt_size(total / if backup.is_some() { 2 } else { 1 }))])
            };
            p.text(Pos2::new(card.center().x, y), Align2::CENTER_CENTER, headline, bold(15.0), theme.text);
            y += 24.0;
            let sub = if finished {
                backup.map(|b| trf("Backup saved to {path}", &[("path", &b)])).unwrap_or_else(|| tr("The squirrel is pleased.").into())
            } else {
                current.clone()
            };
            let sub = widgets::truncate(p, &sub, &font(11.5), card.width() - 60.0);
            p.text(Pos2::new(card.center().x, y), Align2::CENTER_CENTER, sub, font(11.5), theme.text_faint);
            y += 24.0;
            if !errors.is_empty() {
                let r = Rect::from_min_size(Pos2::new(card.left() + 28.0, y), Vec2::new(card.width() - 56.0, 80.0));
                p.rect_filled(r, cr(10.0), with_alpha(theme.danger, 0.12));
                p.text(r.left_top() + Vec2::new(12.0, 14.0), Align2::LEFT_CENTER, if errors.len() == 1 { tr("1 problem").to_string() } else { trf("{count} problems", &[("count", &errors.len())]) }, bold(12.0), theme.danger);
                for (k, e) in errors.iter().take(3).enumerate() {
                    let e = widgets::truncate(p, e, &font(11.0), r.width() - 24.0);
                    p.text(r.left_top() + Vec2::new(12.0, 32.0 + k as f32 * 15.0), Align2::LEFT_CENTER, e, font(11.0), theme.text_dim);
                }
                y += 90.0;
            }
            if let Some((head, body)) = &note {
                let r = Rect::from_min_size(Pos2::new(card.left() + 28.0, y), Vec2::new(card.width() - 56.0, 56.0));
                p.rect_filled(r, cr(10.0), with_alpha(theme.bg_bottom, 0.45));
                p.rect_stroke(r, cr(10.0), Stroke::new(1.0, with_alpha(theme.stroke, 0.8)), egui::StrokeKind::Inside);
                widgets::draw_icon(p, Icon::Copies, Rect::from_center_size(Pos2::new(r.left() + 20.0, r.center().y), Vec2::splat(16.0)), theme.accent);
                let room = r.width() - 40.0 - 118.0;
                p.text(Pos2::new(r.left() + 40.0, r.top() + 19.0), Align2::LEFT_CENTER, widgets::truncate(p, head, &bold(12.5), room), bold(12.5), theme.text);
                p.text(Pos2::new(r.left() + 40.0, r.top() + 37.0), Align2::LEFT_CENTER, widgets::truncate(p, body, &font(11.0), room), font(11.0), theme.text_dim);
                let b = Rect::from_min_size(Pos2::new(r.right() - 108.0, r.center().y - 16.0), Vec2::new(98.0, 32.0));
                mark("del-shared", b);
                show_shared = widgets::button(ui, b, Id::new("del-shared"), tr("Show files"), None, BtnStyle::Subtle, &theme).clicked();
            }
            let b = Rect::from_min_size(Pos2::new(card.center().x - 60.0, card.bottom() - 58.0), Vec2::new(120.0, 38.0));
            if finished {
                close = widgets::button(ui, b, Id::new("del-close"), tr("Close"), None, BtnStyle::Primary, &theme).clicked();
            } else {
                cancel = widgets::button(ui, b, Id::new("del-stop"), tr("Stop"), Some(Icon::Close), BtnStyle::Subtle, &theme).clicked();
            }
        });
        if cancel {
            job.cancel.store(true, Ordering::Relaxed);
        }
        if close {
            if let Some(s) = self.sessions.get_mut(session) {
                s.delete = None;
            }
            return None;
        }
        if show_shared {
            self.modal_opened = Instant::now();
            return Some(Modal::SharedFiles { session, everywhere: false, all: true, scroll: 0.0, finished_at });
        }
        Some(Modal::Deleting { session, finished_at })
    }

    /// Secure erase and files that share their data (hard links) with files
    /// outside the selection. While the job waits (`finished_at` is empty):
    /// the question what to do with them, the safe answer selected. Once it
    /// is over: the list of what was done with each.
    fn shared_files_modal(&mut self, ctx: &egui::Context, session: usize, mut everywhere: bool, mut all: bool, mut scroll: f32, finished_at: Option<Instant>) -> Option<Modal> {
        use crate::delete::{Outcome, SharedChoice, SharedFile};
        const ROW: f32 = 44.0;
        let theme = self.theme.clone();
        let job = self.sessions.get(session).and_then(|s| s.delete.clone())?;
        let review = finished_at.is_some();
        if !review && !job.asking.load(Ordering::Relaxed) {
            // answered or stopped meanwhile: back to the progress
            return Some(Modal::Deleting { session, finished_at: None });
        }
        let shared = job.shared.lock().unwrap().clone();
        let outcomes = if review { job.outcomes.lock().unwrap().clone() } else { Vec::new() };
        let count = |n: usize| crate::tree::fmt_count(n as u64);
        let n = shared.len();
        let locked = shared.iter().filter(|f| f.here_only).count();
        let erasable = n - locked;
        let visible = if review { n.min(8) } else if all { n.min(6) } else { n.min(3) };
        let list_h = visible as f32 * ROW;
        let more = !review && !all && n > visible;
        let sub_h = if review { 18.0 } else { 36.0 };
        let head = 58.0 + sub_h + 14.0;
        let question_h = if review { 0.0 } else { 68.0 + if more { 34.0 } else { 6.0 } + if locked > 0 { 58.0 } else { 0.0 } };
        let height = head + list_h + question_h + 84.0;
        let (mut go, mut keep, mut back) = (false, false, false);
        modal_frame(ctx, self.modal_opened, Vec2::new(640.0, height), &theme, |ui, card| {
            let x0 = card.left() + 28.0;
            let w = card.width() - 56.0;
            let heading = if review {
                tr("Files shared with other places").to_string()
            } else if n == 1 {
                tr("1 file is also stored elsewhere").to_string()
            } else {
                trf("{count} files are also stored elsewhere", &[("count", &count(n))])
            };
            title(ui, card, &heading, None, &theme);
            let sub = if review { tr("What was done with each of them.") } else { tr("Everything else was securely erased. These files share their data with files outside what you selected.") };
            wrapped(ui, Pos2::new(x0, card.top() + 58.0), w, sub, font(12.5), theme.text_dim);
            if close_button(ui, card, &theme) {
                keep = true;
                back = true;
            }
            // the files, scrolling when there are more than fit
            let body = Rect::from_min_size(Pos2::new(card.left(), card.top() + head), Vec2::new(card.width(), list_h));
            let overflow = (n as f32 * ROW - list_h).max(0.0);
            if !more && ui.rect_contains_pointer(body) {
                scroll -= ui.input(|i| i.smooth_scroll_delta.y);
            }
            scroll = if more { 0.0 } else { scroll.clamp(0.0, overflow) };
            let small = font(11.0);
            // "also at <where>", the path shortened in its middle to fit `room`
            let also_at = |p: &egui::Painter, f: &SharedFile, room: f32| {
                let Some(first) = f.others.first() else { return String::new() };
                let fill = |path: &str| match f.others.len() {
                    1 => trf("also at {path}", &[("path", &path)]),
                    k => trf("also at {path} and {count} more", &[("path", &path), ("count", &count(k - 1))]),
                };
                let around = p.layout_no_wrap(fill(""), small.clone(), Color32::WHITE).size().x;
                fill(&widgets::truncate_path(p, first, &small, room - around))
            };
            {
                let p = ui.painter().with_clip_rect(body.intersect(ui.clip_rect()));
                let width = |s: String| p.layout_no_wrap(s, small.clone(), Color32::WHITE).size().x;
                let line = w - 48.0;
                let first = (scroll / ROW).floor() as usize;
                for (k, f) in shared.iter().enumerate().skip(first).take(visible + 1) {
                    let r = Rect::from_min_size(Pos2::new(x0, body.top() + k as f32 * ROW - scroll), Vec2::new(w, ROW - 4.0));
                    let outcome = outcomes.get(k).copied();
                    let (icon, col, second) = match outcome {
                        // the question: where the other names are
                        None if !f.here_only => (Icon::Copies, theme.accent, also_at(&p, f, line)),
                        None if f.others.is_empty() => (Icon::Shield, theme.warn, tr("only removed here: its other places weren't found").to_string()),
                        None => {
                            let around = width(trf("only removed here: {places}", &[("places", &"")]));
                            (Icon::Shield, theme.warn, trf("only removed here: {places}", &[("places", &also_at(&p, f, line - around))]))
                        }
                        // afterwards: what was done
                        Some(o) => {
                            let (icon, col, what) = match o {
                                Outcome::Unlinked => (Icon::Copies, theme.warn, tr("removed here, not overwritten")),
                                Outcome::Erased => (Icon::Check, theme.ok, tr("erased everywhere")),
                                Outcome::Kept | Outcome::Pending => (Icon::Copies, theme.text_dim, tr("kept")),
                                Outcome::Failed => (Icon::Warning, theme.danger, tr("failed, still there")),
                            };
                            let what = if f.others.is_empty() { what.to_string() } else { format!("{what} · ") };
                            let places = also_at(&p, f, line - width(what.clone()));
                            (icon, col, what + &places)
                        }
                    };
                    p.rect_filled(r, cr(10.0), with_alpha(theme.bg_bottom, 0.45));
                    widgets::draw_icon(&p, icon, Rect::from_center_size(Pos2::new(r.left() + 18.0, r.center().y), Vec2::splat(14.0)), col);
                    let lw = w - 150.0;
                    let name = f.path.rsplit(['/', '\\']).next().unwrap_or(&f.path);
                    p.text(Pos2::new(r.left() + 36.0, r.top() + 13.0), Align2::LEFT_CENTER, widgets::truncate(&p, name, &bold(12.5), lw), bold(12.5), theme.text);
                    let second_col = if outcome.is_none() && f.here_only { theme.warn } else { theme.text_dim };
                    p.text(Pos2::new(r.left() + 36.0, r.top() + 28.0), Align2::LEFT_CENTER, widgets::truncate(&p, &second, &small, line), small.clone(), second_col);
                    p.text(Pos2::new(r.right() - 12.0, r.top() + 13.0), Align2::RIGHT_CENTER, fmt_size(f.size), bold(12.5), theme.text_dim);
                }
                if overflow > 0.0 && !more {
                    // where we are in the list
                    let track = list_h - 4.0;
                    let thumb = (track * list_h / (n as f32 * ROW)).max(24.0);
                    let top = body.top() + (track - thumb) * scroll / overflow;
                    p.rect_filled(Rect::from_min_size(Pos2::new(card.right() - 18.0, top), Vec2::new(4.0, thumb)), cr(2.0), with_alpha(theme.text_faint, 0.7));
                }
            }
            let mut y = body.bottom();
            if review {
                let b = Rect::from_min_size(Pos2::new(card.right() - 148.0, card.bottom() - 60.0), Vec2::new(120.0, 38.0));
                back |= widgets::button(ui, b, Id::new("shared-back"), tr("Back"), None, BtnStyle::Primary, &theme).clicked();
                return;
            }
            if more {
                ui.painter().text(Pos2::new(x0 + 4.0, y + 13.0), Align2::LEFT_CENTER, trf("and {count} more…", &[("count", &count(n - visible))]), font(12.0), theme.text_dim);
                let b = Rect::from_min_size(Pos2::new(x0 + w - 90.0, y - 1.0), Vec2::new(90.0, 28.0));
                mark("shared-all", b);
                all = widgets::button(ui, b, Id::new("shared-all"), tr("Show all"), None, BtnStyle::Ghost, &theme).clicked();
                y += 34.0;
            } else {
                y += 6.0;
            }
            if locked > 0 {
                let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(w, 48.0));
                let p = ui.painter();
                p.rect_filled(r, cr(10.0), with_alpha(theme.warn, 0.10));
                p.rect_stroke(r, cr(10.0), Stroke::new(1.0, with_alpha(theme.warn, 0.35)), egui::StrokeKind::Inside);
                widgets::draw_icon(p, Icon::Shield, Rect::from_center_size(Pos2::new(r.left() + 18.0, r.center().y), Vec2::splat(14.0)), theme.warn);
                let text = if locked == 1 {
                    tr("1 of them is only removed here, whatever you choose: its other place is protected or wasn't found.").to_string()
                } else {
                    trf("{count} of them are only removed here, whatever you choose: their other place is protected or wasn't found.", &[("count", &count(locked))])
                };
                let g = p.layout(text, font(12.0), theme.warn, w - 48.0);
                p.galley(Pos2::new(r.left() + 36.0, r.center().y - g.size().y / 2.0), g, theme.warn);
                y += 58.0;
            }
            // the answer: the safe one first, and selected
            let cw = (w - 10.0) / 2.0;
            let here = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(cw, 54.0));
            let every = Rect::from_min_size(Pos2::new(x0 + cw + 10.0, y), Vec2::new(cw, 54.0));
            mark("shared-here", here);
            mark("shared-everywhere", every);
            if widgets::choice_card(ui, here, Id::new("shared-here"), !everywhere, tr("Remove here only"), tr("The other files keep working"), Icon::Shield, &theme, true).clicked() {
                everywhere = false;
            }
            if widgets::choice_card(ui, every, Id::new("shared-everywhere"), everywhere, tr("Erase everywhere"), tr("Destroys the other files too"), Icon::Warning, &theme, true).clicked() {
                everywhere = true;
            }
            let (label, style, icon, bw) = if !everywhere {
                (tr("Remove here").to_string(), BtnStyle::Primary, None, 150.0)
            } else if erasable == 1 {
                (tr("Erase 1 file everywhere").to_string(), BtnStyle::Danger, Some(Icon::Trash), 250.0)
            } else {
                (trf("Erase {count} files everywhere", &[("count", &count(erasable))]), BtnStyle::Danger, Some(Icon::Trash), 250.0)
            };
            let b = Rect::from_min_size(Pos2::new(card.right() - 28.0 - bw, card.bottom() - 60.0), Vec2::new(bw, 38.0));
            mark("shared-go", b);
            go = widgets::button(ui, b, Id::new("shared-go"), &label, icon, style, &theme).clicked();
            let c = Rect::from_min_size(Pos2::new(b.left() - 130.0, card.bottom() - 60.0), Vec2::new(120.0, 38.0));
            mark("shared-keep", c);
            keep |= widgets::button(ui, c, Id::new("shared-keep"), tr("Keep them"), None, BtnStyle::Ghost, &theme).clicked();
        });
        if review {
            if back {
                self.modal_opened = Instant::now();
                return Some(Modal::Deleting { session, finished_at });
            }
            return Some(Modal::SharedFiles { session, everywhere, all, scroll, finished_at });
        }
        // the job takes the answer and carries on: back to the progress
        let choice = if go {
            Some(if everywhere { SharedChoice::Everywhere } else { SharedChoice::HereOnly })
        } else if keep {
            Some(SharedChoice::Keep)
        } else {
            None
        };
        if let Some(c) = choice {
            *job.answer.lock().unwrap() = Some(c);
            self.modal_opened = Instant::now();
            return Some(Modal::Deleting { session, finished_at: None });
        }
        Some(Modal::SharedFiles { session, everywhere, all, scroll, finished_at })
    }
}

/// Mini preview of a theme: its background with a tiny sunburst.
fn theme_swatch(ui: &mut Ui, r: Rect, t: &Theme, selected: bool, time: f64) -> egui::Response {
    let id = Id::new(("swatch", t.name));
    let resp = ui.interact(r, id, Sense::click());
    let h = ui.ctx().animate_bool_with_time(id.with("h"), resp.hovered(), 0.12);
    let s = ui.ctx().animate_bool_with_time(id.with("s"), selected, 0.15);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let p = ui.painter();
    let rr = r.translate(Vec2::new(0.0, -2.0 * h));
    p.rect_filled(rr, cr(12.0), lerp_color(t.bg_top, t.bg_bottom, 0.5));
    let c = Pos2::new(rr.left() + 32.0, rr.top() + 30.0);
    let spin = if h > 0.0 { (time as f32 * 0.8) * h } else { 0.0 };
    let n = 10;
    for ring in 0..2 {
        let (r0, r1) = (7.0 + ring as f32 * 7.0, 13.0 + ring as f32 * 7.0);
        for i in 0..n {
            let a0 = spin + TAU * i as f32 / n as f32 + 0.03;
            let a1 = spin + TAU * (i + 1) as f32 / n as f32 - 0.03;
            let col = t.segment_color(i as f32 / n as f32, ring + 1, false);
            let mut pts = Vec::new();
            for k in 0..=6 {
                let a = a0 + (a1 - a0) * k as f32 / 6.0;
                pts.push(c + Vec2::angled(a) * r1);
            }
            for k in (0..=6).rev() {
                let a = a0 + (a1 - a0) * k as f32 / 6.0;
                pts.push(c + Vec2::angled(a) * r0);
            }
            // non-convex: draw as two triangles fan per step
            for k in 0..6 {
                let q = vec![pts[k], pts[k + 1], pts[13 - k - 1], pts[13 - k]];
                p.add(Shape::convex_polygon(q, col, Stroke::NONE));
            }
        }
    }
    p.circle_filled(c, 6.5, t.surface);
    // fake UI lines
    for k in 0..3 {
        let y = rr.top() + 18.0 + k as f32 * 10.0;
        p.rect_filled(Rect::from_min_size(Pos2::new(rr.left() + 62.0, y), Vec2::new(rr.width() - 76.0 - k as f32 * 8.0, 4.0)), cr(2.0), with_alpha(t.text_dim, 0.5));
    }
    p.text(Pos2::new(rr.left() + 10.0, rr.bottom() - 13.0), Align2::LEFT_CENTER, t.name, bold(11.5), t.text);
    p.rect_stroke(rr, cr(12.0), Stroke::new(1.0 + 1.5 * s, lerp_color(with_alpha(t.stroke, 0.8), t.accent, s.max(h * 0.5))), egui::StrokeKind::Inside);
    resp
}
