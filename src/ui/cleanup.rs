//! "Free up space": what the cleanup rules ([`crate::cleanup`]) find on a
//! disk, grouped by kind, to pick and delete; and the search behind the
//! stripes in the charts.

use super::app::{App, Screen, Target};
use super::dupes::{card, draw_checkbox, tag};
use super::theme::{lerp_color, with_alpha, Theme};
use super::widgets::{self, bold, cr, display, font, BtnStyle, Icon};
use crate::cleanup::{Hit, Matches, Rules, What};
use crate::i18n::{tr, trf};
use crate::scan::SharedTree;
use crate::sound::Sfx;
use crate::tree::{fmt_count, fmt_size, Kind, Tree};
use eframe::egui::{self, Align2, Id, Pos2, Rect, Sense, Stroke, Ui, Vec2};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a tree must stay unchanged before it is searched again.
const QUIET: Duration = Duration::from_millis(400);

/// What can be cleaned in one session's tree, searched again in the
/// background whenever the tree changes (deletions, files changing on disk).
#[derive(Default)]
pub struct Junk {
    pub found: Option<Arc<Matches>>,
    slot: Arc<Mutex<Option<Arc<Matches>>>>,
    running: Arc<AtomicBool>,
    seen: u64,
    seen_at: Option<Instant>,
}

impl Junk {
    /// Every frame. `settled`: the scan is over and nothing is changing the tree.
    pub fn poll(&mut self, tree: &SharedTree, settled: bool, ctx: &egui::Context) {
        if let Some(m) = self.slot.lock().unwrap().take() {
            self.found = Some(m);
        }
        if !settled || self.running.load(Ordering::Relaxed) {
            return;
        }
        let version = tree.read().unwrap().version;
        if self.found.as_ref().is_some_and(|m| m.version == version) {
            return;
        }
        let now = Instant::now();
        if version != self.seen {
            self.seen = version;
            self.seen_at = Some(now);
        }
        let waited = self.seen_at.map_or(QUIET, |t| now.duration_since(t));
        if waited < QUIET {
            ctx.request_repaint_after(QUIET - waited);
            return;
        }
        self.running.store(true, Ordering::Relaxed);
        let (tree, slot, running, ctx) = (tree.clone(), self.slot.clone(), self.running.clone(), ctx.clone());
        std::thread::spawn(move || {
            let m = {
                let t = tree.read().unwrap();
                Rules::builtin().find(&t)
            };
            *slot.lock().unwrap() = Some(Arc::new(m));
            running.store(false, Ordering::Relaxed);
            ctx.request_repaint();
        });
    }

    pub fn searching(&self) -> bool {
        self.found.is_none() || self.running.load(Ordering::Relaxed)
    }

    pub fn hit(&self, t: &Tree, node: u32) -> Option<Hit> {
        self.found.as_ref()?.hit(t, node).copied()
    }
}

pub fn what_label(w: What) -> &'static str {
    match w {
        What::Cache => tr("Caches"),
        What::Logs => tr("Logs"),
        What::Temp => tr("Temporary files"),
        What::Crash => tr("Crash reports"),
        What::Build => tr("Build output and dependencies"),
        What::Trash => tr("Trash"),
    }
}

fn what_note(w: What) -> &'static str {
    match w {
        What::Cache => tr("Apps download or make these again when they need them"),
        What::Logs => tr("Records apps keep of what they did"),
        What::Temp => tr("Left behind by installers and apps"),
        What::Crash => tr("Saved when an app quit unexpectedly"),
        What::Build => tr("Made again when you build or install the project"),
        What::Trash => tr("Already in the Trash, waiting to be emptied"),
    }
}

/// The second line of the path tooltip over a slice that can be cleaned.
pub fn tip_line(h: &Hit) -> String {
    let rule = Rules::builtin().rule(h.rule);
    let mut s = format!("{} · {}", what_label(h.what), rule.name);
    if rule.review {
        s.push_str(" · ");
        s.push_str(tr("check before deleting"));
    }
    s
}

#[derive(Default)]
pub struct CleanupUi {
    pub target: Option<Target>,
    /// Ticks the user changed; the rest follow the rule (all but `review`).
    picked: HashMap<u32, bool>,
    closed: HashSet<What>,
    scroll: f32,
}

impl CleanupUi {
    fn is_picked(&self, h: &Hit) -> bool {
        self.picked.get(&h.node).copied().unwrap_or(!Rules::builtin().rule(h.rule).review)
    }
}

struct Group {
    what: What,
    rows: Vec<(Hit, u64)>,
    size: u64,
}

fn groups(t: &Tree, m: &Matches) -> Vec<Group> {
    let mut by: HashMap<What, Vec<(Hit, u64)>> = HashMap::new();
    for h in &m.hits {
        if t.is_alive(h.node) {
            by.entry(h.what).or_default().push((*h, t.get(h.node).size));
        }
    }
    What::ALL
        .iter()
        .filter_map(|w| {
            let mut rows = by.remove(w)?;
            rows.sort_by_key(|r| std::cmp::Reverse(r.1));
            let size = rows.iter().map(|r| r.1).sum();
            Some(Group { what: *w, rows, size })
        })
        .collect()
}

const HEAD_H: f32 = 52.0;
const ROW_H: f32 = 42.0;

impl App {
    pub fn open_cleanup(&mut self) {
        let c = self.cleanup.get_or_insert_with(CleanupUi::default);
        // the disk open on screen, unless one was already picked here
        if c.target.is_none() {
            if let Screen::Session(i) = self.screen {
                if self.sessions[i].source().is_local() {
                    c.target = Some(self.sessions[i].target.clone());
                }
            }
        }
        self.screen = Screen::Cleanup;
        self.sfx(Sfx::Blip);
    }

    pub fn cleanup_escape(&mut self) {
        self.screen = Screen::Home;
        self.sfx(Sfx::BlipDown);
    }

    fn cleanup_session(&self, c: &CleanupUi) -> Option<usize> {
        let t = c.target.as_ref()?;
        self.sessions.iter().position(|s| s.target.same_place(t))
    }

    /// Picks what to clean: an open scan of it is used as it is.
    fn cleanup_choose(&mut self, c: &mut CleanupUi, target: Target) {
        c.picked.clear();
        c.scroll = 0.0;
        c.target = Some(target.clone());
        if !self.sessions.iter().any(|s| s.target.same_place(&target)) {
            self.start_session(target);
        }
        self.sfx(Sfx::Blip);
    }

    pub fn cleanup_ui(&mut self, ui: &mut Ui, screen: Rect) {
        let Some(mut c) = self.cleanup.take() else {
            self.screen = Screen::Home;
            return;
        };
        let bar_h = self.chrome.0 * 2.0;
        let bar = Rect::from_min_size(screen.min, Vec2::new(screen.width(), bar_h));
        self.window_drag_area(ui, Rect::from_min_size(screen.min, Vec2::new(screen.width(), bar_h + 4.0)));
        self.cleanup_top_bar(ui, bar);
        let w = (screen.width() - 32.0).min(900.0);
        let body = Rect::from_min_max(Pos2::new(screen.center().x - w / 2.0, bar.bottom() + 6.0), Pos2::new(screen.center().x + w / 2.0, screen.bottom() - 16.0));
        match self.cleanup_session(&c) {
            Some(si) => self.cleanup_found(ui, body, si, &mut c),
            None => self.cleanup_pick(ui, body, &mut c),
        }
        self.cleanup = Some(c);
    }

    fn cleanup_top_bar(&mut self, ui: &mut Ui, bar: Rect) {
        let theme = self.theme.clone();
        let mut x = bar.left() + if cfg!(target_os = "macos") { self.chrome.1 + 18.0 } else { 14.0 };
        let cy = bar.center().y;
        let nav = 24.0;
        if widgets::icon_button(ui, Rect::from_center_size(Pos2::new(x + nav / 2.0, cy), Vec2::splat(nav)), Id::new("clean-back"), Icon::Back, &theme, true).clicked() {
            self.cleanup_escape();
        }
        x += nav + 12.0;
        let home = tr("Home");
        let tw = ui.painter().layout_no_wrap(home.to_string(), font(13.0), theme.text).size().x;
        let r = Rect::from_min_size(Pos2::new(x, cy - 11.0), Vec2::new(tw + 12.0, 22.0));
        let resp = ui.interact(r, Id::new("clean-crumb"), Sense::click());
        let h = ui.ctx().animate_bool_with_time(Id::new("clean-crumb-h"), resp.hovered(), 0.1);
        let p = ui.painter();
        p.rect_filled(r, cr(5.0), with_alpha(theme.surface_hi, 0.7 * h));
        p.text(Pos2::new(r.left() + 6.0, cy), Align2::LEFT_CENTER, home, font(13.0), lerp_color(theme.text_dim, theme.text, h));
        p.text(Pos2::new(r.right() + 4.0, cy), Align2::CENTER_CENTER, "/", font(13.0), theme.text_faint);
        p.text(Pos2::new(r.right() + 14.0, cy), Align2::LEFT_CENTER, tr("Free up space"), bold(13.0), theme.text);
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            self.cleanup_escape();
        }
        let gear = Rect::from_center_size(Pos2::new(bar.right() - 24.0, cy), Vec2::splat(nav));
        if widgets::icon_button(ui, gear, Id::new("clean-settings"), Icon::Gear, &theme, true).clicked() {
            self.open_modal(super::app::Modal::Settings);
        }
    }

    /// Nothing picked yet: the disks, and a folder.
    fn cleanup_pick(&mut self, ui: &mut Ui, body: Rect, c: &mut CleanupUi) {
        let theme = self.theme.clone();
        let mut y = body.top() + 24.0;
        let x0 = body.left();
        {
            let p = ui.painter();
            p.text(Pos2::new(x0, y), Align2::LEFT_TOP, tr("What should SquirrelDisk clean?"), display(24.0), theme.text);
            y += 38.0;
            let sub = tr("Pick a disk: it is scanned, then you see the caches, logs and leftovers that can go, and choose what to delete.");
            let g = p.layout(sub.to_string(), font(13.0), theme.text_dim, body.width());
            let gh = g.size().y;
            p.galley(Pos2::new(x0, y), g, theme.text_dim);
            y += gh + 22.0;
        }
        let volumes = self.volumes.clone();
        let mut choose: Option<Target> = None;
        for v in &volumes {
            let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(body.width(), 64.0));
            let id = Id::new(("clean-vol", &v.mount));
            let resp = ui.interact(r, id, Sense::click());
            let h = ui.ctx().animate_bool_with_time(id.with("h"), resp.hovered(), 0.15);
            let p = ui.painter();
            p.rect_filled(r, cr(10.0), lerp_color(with_alpha(theme.surface, 0.8), theme.surface_hi, h * 0.6));
            p.rect_stroke(r, cr(10.0), Stroke::new(1.0, lerp_color(with_alpha(theme.stroke, 0.6), theme.accent, h * 0.5)), egui::StrokeKind::Inside);
            let tile = Rect::from_min_size(r.min + Vec2::new(12.0, 12.0), Vec2::splat(40.0));
            let ink = widgets::tint_tile(p, tile, 8.0, Some(if v.removable { widgets::hue::REMOVABLE } else { widgets::hue::DISK }), h, &theme);
            widgets::draw_icon(p, if v.removable { Icon::External } else { Icon::Disk }, tile.shrink(11.0), ink);
            p.text(Pos2::new(tile.right() + 12.0, r.top() + 22.0), Align2::LEFT_CENTER, &v.name, bold(14.0), theme.text);
            let sub = trf("{size} free", &[("size", &fmt_size(v.available))]) + " · " + &fmt_size(v.total) + " · " + &v.mount;
            let sub = widgets::truncate(p, &sub, &font(12.0), r.width() - 200.0);
            p.text(Pos2::new(tile.right() + 12.0, r.top() + 42.0), Align2::LEFT_CENTER, sub, font(12.0), theme.text_dim);
            let bw = super::home::button_w(ui.painter());
            let btn = Rect::from_min_size(Pos2::new(r.right() - 14.0 - bw, r.center().y - 16.0), Vec2::new(bw, 32.0));
            if widgets::button(ui, btn, id.with("b"), tr("Scan"), Some(Icon::Search), BtnStyle::Subtle, &theme).clicked() || resp.clicked() {
                choose = Some(Target::Volume(v.clone()));
            }
            y += 74.0;
        }
        let folder = Rect::from_min_size(Pos2::new(x0, y + 4.0), Vec2::new(180.0, 34.0));
        if widgets::button(ui, folder, Id::new("clean-folder"), tr("Choose a folder…"), Some(Icon::Folder), BtnStyle::Subtle, &theme).clicked() {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                choose = Some(Target::Folder(dir));
            }
        }
        if let Some(t) = choose {
            self.cleanup_choose(c, t);
        }
    }

    fn cleanup_found(&mut self, ui: &mut Ui, body: Rect, si: usize, c: &mut CleanupUi) {
        let theme = self.theme.clone();
        let ctx = ui.ctx().clone();
        let s = &self.sessions[si];
        let scanning = s.is_scanning();
        let failed = s.progress.error.lock().unwrap().clone().filter(|e| e != "cancelled");
        let local = s.source().is_local();
        let found = s.junk.found.clone().filter(|_| !scanning && local);
        let searching = !scanning && local && s.junk.searching();
        let title = s.title.clone();
        let is_volume = matches!(s.target, Target::Volume(_));
        let groups = {
            let t = s.tree.read().unwrap();
            found.as_ref().map(|m| groups(&t, m)).unwrap_or_default()
        };
        let total: u64 = groups.iter().map(|g| g.size).sum();
        let count: usize = groups.iter().map(|g| g.rows.len()).sum();
        let (sel_size, sel_count) = groups.iter().flat_map(|g| g.rows.iter()).filter(|r| c.is_picked(&r.0)).fold((0u64, 0usize), |a, r| (a.0 + r.1, a.1 + 1));

        // --- what is being cleaned
        let head = Rect::from_min_size(body.min + Vec2::new(0.0, 10.0), Vec2::new(body.width(), 84.0));
        {
            let p = ui.painter();
            card(p, head, &theme);
            let tile = Rect::from_min_size(head.min + Vec2::new(16.0, 20.0), Vec2::splat(44.0));
            let ink = widgets::tint_tile(p, tile, 9.0, is_volume.then_some(widgets::hue::DISK), 0.0, &theme);
            widgets::draw_icon(p, if is_volume { Icon::Disk } else { Icon::Folder }, tile.shrink(11.0), ink);
            let tx = tile.right() + 14.0;
            p.text(Pos2::new(tx, head.top() + 30.0), Align2::LEFT_CENTER, &title, bold(15.0), theme.text);
            let status = if let Some(e) = &failed {
                e.clone()
            } else if scanning {
                let files = self.sessions[si].progress.files.load(Ordering::Relaxed);
                trf("scanning · {files} files", &[("files", &crate::tree::fmt_count_compact(files))])
            } else if !local {
                tr("Only disks and folders of this computer can be cleaned").to_string()
            } else if searching && found.is_none() {
                tr("Looking for what can be cleaned…").to_string()
            } else {
                trf("{size} can be freed · {count} items", &[("size", &fmt_size(total)), ("count", &fmt_count(count as u64))])
            };
            let st = widgets::truncate(p, &status, &font(12.5), head.width() - 360.0);
            p.text(Pos2::new(tx, head.top() + 52.0), Align2::LEFT_CENTER, st, font(12.5), if failed.is_some() { theme.danger } else { theme.text_dim });
            if scanning {
                let bar = Rect::from_min_size(Pos2::new(tx, head.bottom() - 14.0), Vec2::new(head.width() - tx + head.left() - 200.0, 4.0));
                widgets::progress_bar(p, bar, self.sessions[si].progress.fraction(), &theme, self.time, None);
            }
        }
        let change = Rect::from_min_size(Pos2::new(head.right() - 134.0, head.center().y - 16.0), Vec2::new(118.0, 32.0));
        if widgets::button(ui, change, Id::new("clean-change"), tr("Change"), None, BtnStyle::Subtle, &theme).clicked() {
            c.target = None;
            c.picked.clear();
            self.sfx(Sfx::BlipDown);
            return;
        }
        let again = Rect::from_center_size(Pos2::new(change.left() - 24.0, change.center().y), Vec2::splat(30.0));
        if !scanning && widgets::icon_button(ui, again, Id::new("clean-again"), Icon::Refresh, &theme, true).on_hover_text(tr("Scan again")).clicked() {
            if let Some(t) = c.target.clone() {
                c.picked.clear();
                self.begin_session(t);
            }
            return;
        }

        // --- bottom bar
        let actions = Rect::from_min_max(Pos2::new(body.left(), body.bottom() - 52.0), body.max);
        let list = Rect::from_min_max(Pos2::new(body.left(), head.bottom() + 14.0), Pos2::new(body.right(), actions.top() - 10.0));
        if found.is_some() && count > 0 {
            let p = ui.painter();
            p.text(Pos2::new(actions.left() + 4.0, actions.center().y - 9.0), Align2::LEFT_CENTER, trf("{size} selected", &[("size", &fmt_size(sel_size))]), bold(15.0), theme.text);
            p.text(Pos2::new(actions.left() + 4.0, actions.center().y + 11.0), Align2::LEFT_CENTER, trf("{count} of {total} items", &[("count", &fmt_count(sel_count as u64)), ("total", &fmt_count(count as u64))]), font(12.0), theme.text_dim);
            let del = Rect::from_min_size(Pos2::new(actions.right() - 150.0, actions.center().y - 18.0), Vec2::new(150.0, 36.0));
            let show = Rect::from_min_size(Pos2::new(del.left() - 172.0, del.top()), Vec2::new(160.0, 36.0));
            let picked: Vec<u32> = groups.iter().flat_map(|g| g.rows.iter()).filter(|r| c.is_picked(&r.0)).map(|r| r.0.node).collect();
            let any = !picked.is_empty();
            if widgets::button_ex(ui, show, Id::new("clean-show"), tr("Show in the chart"), Some(Icon::Eye), BtnStyle::Subtle, &theme, any).on_hover_text(tr("Gathers them in the collector, to look at them or add more")).clicked() {
                let s = &mut self.sessions[si];
                for n in &picked {
                    s.collect(*n);
                }
                self.screen = Screen::Session(si);
                self.bin_bounce = 1.0;
                self.sfx(Sfx::Plop);
            }
            if widgets::button_ex(ui, del, Id::new("clean-delete"), tr("Delete…"), Some(Icon::Trash), BtnStyle::Danger, &theme, any).clicked() {
                self.open_delete_nodes(si, picked);
            }
        }

        // --- the list
        let lp = ui.painter().with_clip_rect(list.intersect(ui.clip_rect()));
        let empty = if failed.is_some() || !local {
            None
        } else if scanning {
            Some((tr("Scanning…"), tr("What can be cleaned shows up here when the scan is done.")))
        } else if found.is_none() {
            Some((tr("Looking for what can be cleaned…"), ""))
        } else if count == 0 {
            Some((tr("Nothing to clean here"), tr("No caches, logs or leftovers that SquirrelDisk knows of.")))
        } else {
            None
        };
        if let Some((a, b)) = empty {
            lp.text(list.center() - Vec2::new(0.0, 14.0), Align2::CENTER_CENTER, a, bold(15.0), theme.text_dim);
            lp.text(list.center() + Vec2::new(0.0, 10.0), Align2::CENTER_CENTER, b, font(12.5), theme.text_faint);
            return;
        }
        if count == 0 {
            return;
        }
        let content_h: f32 = groups.iter().map(|g| HEAD_H + if c.closed.contains(&g.what) { 0.0 } else { g.rows.len() as f32 * ROW_H } + 10.0).sum();
        if self.modal.is_none() && ui.rect_contains_pointer(list) {
            c.scroll -= ui.input(|i| i.smooth_scroll_delta.y);
        }
        c.scroll = c.scroll.clamp(0.0, (content_h - list.height()).max(0.0));
        let mut y = list.top() - c.scroll;
        let tree = self.sessions[si].tree.clone();
        let t = tree.read().unwrap();
        let mut reveal: Option<String> = None;
        for g in &groups {
            let open = !c.closed.contains(&g.what);
            // header: tick for the whole kind, click elsewhere folds it
            let hr = Rect::from_min_size(Pos2::new(list.left(), y), Vec2::new(list.width(), HEAD_H - 6.0));
            if hr.bottom() > list.top() && hr.top() < list.bottom() {
                let resp = ui.interact(hr.intersect(list), Id::new(("clean-head", g.what as u8)), Sense::click());
                let picked = g.rows.iter().filter(|r| c.is_picked(&r.0)).count();
                let state = if picked == 0 { 0 } else if picked == g.rows.len() { 2 } else { 1 };
                let cb = Rect::from_center_size(Pos2::new(hr.left() + 22.0, hr.center().y), Vec2::splat(18.0));
                let on_cb = resp.hover_pos().is_some_and(|p| cb.expand(6.0).contains(p));
                lp.rect_filled(hr, cr(9.0), with_alpha(theme.surface, if resp.hovered() { 0.95 } else { 0.7 }));
                draw_checkbox(&lp, cb, state, on_cb, &theme, 1.0);
                let chev = Rect::from_center_size(Pos2::new(hr.left() + 50.0, hr.center().y), Vec2::splat(12.0));
                widgets::draw_icon(&lp, if open { Icon::Expand } else { Icon::Forward }, chev, theme.text_dim);
                lp.text(Pos2::new(hr.left() + 66.0, hr.center().y - 8.0), Align2::LEFT_CENTER, what_label(g.what), bold(14.0), theme.text);
                let note = widgets::truncate(&lp, what_note(g.what), &font(11.5), hr.width() - 280.0);
                lp.text(Pos2::new(hr.left() + 66.0, hr.center().y + 10.0), Align2::LEFT_CENTER, note, font(11.5), theme.text_dim);
                lp.text(Pos2::new(hr.right() - 14.0, hr.center().y - 8.0), Align2::RIGHT_CENTER, fmt_size(g.size), bold(14.0), theme.text);
                lp.text(Pos2::new(hr.right() - 14.0, hr.center().y + 10.0), Align2::RIGHT_CENTER, trf("{count} items", &[("count", &fmt_count(g.rows.len() as u64))]), font(11.5), theme.text_faint);
                if resp.hovered() {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if resp.clicked() {
                    if on_cb {
                        let to = state != 2;
                        for r in &g.rows {
                            c.picked.insert(r.0.node, to);
                        }
                        self.sfx(Sfx::Blip);
                    } else if !c.closed.remove(&g.what) {
                        c.closed.insert(g.what);
                    }
                }
            }
            y += HEAD_H;
            if open {
                // only the rows on screen are drawn
                let first = (((list.top() - y) / ROW_H).floor().max(0.0) as usize).min(g.rows.len());
                let last = ((((list.bottom() - y) / ROW_H).ceil().max(0.0)) as usize).min(g.rows.len());
                for (i, (h, size)) in g.rows.iter().enumerate().take(last).skip(first) {
                    let r = Rect::from_min_size(Pos2::new(list.left() + 12.0, y + i as f32 * ROW_H), Vec2::new(list.width() - 12.0, ROW_H - 2.0));
                    if self.cleanup_row(ui, &lp, &t, r, list, h, *size, c, &theme) {
                        reveal = Some(t.path(h.node));
                    }
                }
                y += g.rows.len() as f32 * ROW_H;
            }
            y += 10.0;
        }
        drop(t);
        if let Some(path) = reveal {
            super::app::os_open(&path, true);
        }
    }

    /// One thing found. Returns true when "Reveal" was clicked.
    #[allow(clippy::too_many_arguments)]
    fn cleanup_row(&mut self, ui: &mut Ui, lp: &egui::Painter, t: &Tree, r: Rect, list: Rect, h: &Hit, size: u64, c: &mut CleanupUi, theme: &Theme) -> bool {
        let id = Id::new(("clean-row", h.node));
        let resp = ui.interact(r.intersect(list), id, Sense::click());
        let picked = c.is_picked(h);
        let rule = Rules::builtin().rule(h.rule);
        if resp.hovered() {
            lp.rect_filled(r, cr(8.0), with_alpha(theme.surface_hi, 0.6));
        }
        let cb = Rect::from_center_size(Pos2::new(r.left() + 20.0, r.center().y), Vec2::splat(16.0));
        draw_checkbox(lp, cb, if picked { 2 } else { 0 }, resp.hovered(), theme, 1.0);
        let n = t.get(h.node);
        let icon = Rect::from_center_size(Pos2::new(r.left() + 46.0, r.center().y), Vec2::splat(16.0));
        widgets::draw_icon(lp, if n.kind == Kind::File { Icon::File } else { Icon::Folder }, icon, theme.text_dim);
        let x = r.left() + 62.0;
        // right side: size, then the rule and a warning tag, drawn right to left
        lp.text(Pos2::new(r.right() - 12.0, r.center().y), Align2::RIGHT_CENTER, fmt_size(size), bold(13.0), theme.text);
        let mut right = r.right() - 92.0;
        let name_w = lp.layout_no_wrap(rule.name.clone(), font(10.5), theme.text_dim).size().x + 14.0;
        right -= name_w;
        tag(lp, Pos2::new(right, r.center().y), &rule.name, theme.text_dim, theme);
        if rule.review {
            let w = lp.layout_no_wrap(tr("check first").to_string(), bold(10.0), theme.warn).size().x + 14.0;
            right -= w + 6.0;
            tag(lp, Pos2::new(right, r.center().y), tr("check first"), theme.warn, theme);
        }
        let mut reveal = false;
        if resp.hovered() || ui.ctx().is_being_dragged(id.with("rev")) {
            let rb = Rect::from_center_size(Pos2::new(right - 20.0, r.center().y), Vec2::splat(26.0));
            let tip = if cfg!(target_os = "macos") { tr("Reveal in Finder") } else { tr("Show in file manager") };
            reveal = widgets::icon_button(ui, rb, id.with("rev"), Icon::Folder, theme, true).on_hover_text(tip).clicked();
            right -= 40.0;
        }
        let avail = (right - x - 12.0).max(40.0);
        let name = widgets::truncate(lp, &n.name, &bold(13.0), avail);
        lp.text(Pos2::new(x, r.center().y - 8.0), Align2::LEFT_CENTER, name, bold(13.0), theme.text);
        let parent = t.path(n.parent);
        let parent = super::view::truncate_middle(lp, &parent, &font(11.0), avail);
        lp.text(Pos2::new(x, r.center().y + 9.0), Align2::LEFT_CENTER, parent, font(11.0), theme.text_faint);
        if resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() && !reveal {
            c.picked.insert(h.node, !picked);
            self.sfx(Sfx::Blip);
        }
        reveal
    }
}
