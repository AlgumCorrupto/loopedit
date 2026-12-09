mod audio;
mod bpm;
mod decode;
mod waveform;

use audio::{Player, Shared, SAMPLE_RATE};
use eframe::egui::{self, Color32, Key, Modifiers, PointerButton, Pos2, Rect, Sense, Shape, Stroke, Vec2};
use std::path::PathBuf;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use waveform::Pyramid;

#[derive(Clone, Copy, PartialEq)]
enum Needle {
    Start,
    Play,
    End,
}

const GRAB_PX: f32 = 8.0;
const SLIDE_BAR_H: f32 = 18.0;
const SNAP_CHOICES: [(f64, &str); 4] = [(0.5, "1/2 beat"), (1.0, "1 beat"), (2.0, "2 beats"), (4.0, "1 bar")];

fn snap_label(v: f64) -> &'static str {
    SNAP_CHOICES.iter().find(|(b, _)| *b == v).map(|(_, l)| *l).unwrap_or("custom")
}

/// `grid` is (offset, step) in samples; None means snapping is off.
fn snap_to(grid: Option<(f64, f64)>, s: f64) -> f64 {
    match grid {
        Some((off, step)) if step > 0.0 => ((s - off) / step).round() * step + off,
        _ => s,
    }
}

struct App {
    samples: Arc<Vec<f32>>,
    pyramid: Option<Pyramid>,
    player: Option<Player>,
    shared: Arc<Shared>,
    path: Option<PathBuf>,
    /// First visible sample (can be fractional / negative while panning).
    view_start: f64,
    /// Samples per screen pixel.
    spp: f64,
    fit_pending: bool,
    drag: Option<Needle>,
    /// Active slide drag: (pointer sample at press, start at press, end at press).
    slide: Option<(f64, usize, usize)>,
    status: String,
    /// 0 = unknown / no beat grid.
    bpm: f64,
    /// Position of one beat, in samples.
    grid_offset: f64,
    snap: bool,
    snap_beats: f64,
    /// Track volume in dB (applies to preview and export).
    gain_db: f64,
}

impl App {
    fn new() -> Self {
        Self {
            samples: Arc::new(Vec::new()),
            pyramid: None,
            player: None,
            shared: Arc::new(Shared::new()),
            path: None,
            view_start: 0.0,
            spp: 1.0,
            fit_pending: false,
            drag: None,
            slide: None,
            status: "Drag and drop an mp3 / wav / ogg / raw file onto the window.".into(),
            bpm: 0.0,
            grid_offset: 0.0,
            snap: false,
            snap_beats: 1.0,
            gain_db: 0.0,
        }
    }

    fn gain(&self) -> f32 {
        10f32.powf(self.gain_db as f32 / 20.0)
    }

    /// Scale so the loudest peak inside the selection sits just under full scale.
    fn normalize(&mut self) {
        let len = self.samples.len();
        let s = self.shared.start.load(Relaxed).min(len);
        let e = self.shared.end.load(Relaxed).min(len);
        if s >= e {
            return;
        }
        let peak = self.samples[s..e].iter().fold(0.0f32, |m, &v| m.max(v.abs()));
        if peak <= 1e-6 {
            self.status = "Selection is silent.".into();
            return;
        }
        let db = 20.0 * (0.989f32 / peak).log10(); // peak at -0.1 dBFS
        self.gain_db = (db as f64).clamp(-36.0, 12.0);
        self.status = format!("Normalized selection: {:+.1} dB", self.gain_db);
    }

    fn period(&self) -> Option<f64> {
        (self.bpm > 0.0).then(|| 60.0 * SAMPLE_RATE as f64 / self.bpm)
    }

    /// (offset, step) when snapping is enabled and a tempo is known.
    fn grid(&self) -> Option<(f64, f64)> {
        if !self.snap {
            return None;
        }
        Some((self.grid_offset, self.period()? * self.snap_beats))
    }

    fn detect_bpm(&mut self) -> bool {
        match bpm::detect(&self.samples) {
            Some(t) => {
                self.bpm = t.bpm;
                self.grid_offset = t.offset;
                true
            }
            None => false,
        }
    }

    fn set_region(&self, s: usize, e: usize) {
        let sh = &self.shared;
        sh.start.store(s, Relaxed);
        sh.end.store(e, Relaxed);
        let p = sh.pos.load(Relaxed);
        sh.pos.store(p.clamp(s, e), Relaxed);
    }

    fn snap_selection(&mut self) {
        let len = self.samples.len();
        let Some((off, step)) = self.grid() else { return };
        if len == 0 {
            return;
        }
        let g = Some((off, step));
        let s = (snap_to(g, self.shared.start.load(Relaxed) as f64).round().max(0.0) as usize).min(len);
        let mut e = (snap_to(g, self.shared.end.load(Relaxed) as f64).round().max(0.0) as usize).min(len);
        if e <= s {
            e = (s + step.round().max(1.0) as usize).min(len);
        }
        if e > s {
            self.set_region(s, e);
        }
    }

    /// Move the whole loop area by one step, keeping its length.
    fn slide_by(&mut self, dir: f64) {
        let len = self.samples.len();
        let (s, e) = (self.shared.start.load(Relaxed), self.shared.end.load(Relaxed).min(len));
        if len == 0 || e <= s {
            return;
        }
        let length = e - s;
        let step = self
            .period()
            .map(|p| p * self.snap_beats)
            .unwrap_or(SAMPLE_RATE as f64 / 10.0);
        let target = snap_to(self.grid(), s as f64 + dir * step);
        let ns = (target.round().max(0.0) as usize).min(len.saturating_sub(length));
        self.set_region(ns, ns + length);
    }

    fn load(&mut self, path: PathBuf) {
        // Stop and drop the old device before swapping data.
        self.shared.playing.store(false, Relaxed);
        self.player = None;

        match decode::load(&path) {
            Ok(samples) if !samples.is_empty() => {
                let len = samples.len();
                self.pyramid = Some(Pyramid::new(&samples));
                self.samples = Arc::new(samples);
                self.shared.pos.store(0, Relaxed);
                self.shared.start.store(0, Relaxed);
                self.shared.end.store(len, Relaxed);
                self.bpm = 0.0;
                self.grid_offset = 0.0;
                self.gain_db = 0.0;
                let found = self.detect_bpm();
                match Player::new(self.samples.clone(), self.shared.clone()) {
                    Ok(p) => {
                        self.player = Some(p);
                        self.status = format!("{} — {:.2}s", path.display(), len as f64 / SAMPLE_RATE as f64);
                        if found {
                            self.status.push_str(&format!(" — {:.2} BPM", self.bpm));
                        }
                    }
                    Err(e) => self.status = format!("Audio device error: {e}"),
                }
                self.path = Some(path);
                self.fit_pending = true;
                self.drag = None;
                self.slide = None;
            }
            Ok(_) => self.status = "File contains no samples.".into(),
            Err(e) => self.status = format!("Failed to load {}: {e}", path.display()),
        }
    }

    fn toggle_play(&mut self) {
        if self.player.is_none() {
            return;
        }
        let sh = &self.shared;
        if sh.playing.load(Relaxed) {
            sh.playing.store(false, Relaxed);
        } else {
            let (s, e, p) = (sh.start.load(Relaxed), sh.end.load(Relaxed), sh.pos.load(Relaxed));
            if p < s || p + 1 >= e {
                sh.pos.store(s, Relaxed);
            }
            sh.playing.store(true, Relaxed);
        }
    }

    fn export(&mut self) {
        if self.samples.is_empty() {
            return;
        }
        let (s, e) = (self.shared.start.load(Relaxed), self.shared.end.load(Relaxed));
        let e = e.min(self.samples.len());
        if s >= e {
            self.status = "Selected region is empty.".into();
            return;
        }
        let mut dialog = rfd::FileDialog::new().add_filter("raw", &["raw"]);
        if let Some(p) = &self.path {
            if let Some(dir) = p.parent() {
                dialog = dialog.set_directory(dir);
            }
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                dialog = dialog.set_file_name(format!("{stem}.raw"));
            }
        }
        if let Some(out) = dialog.save_file() {
            let bytes = decode::to_raw_bytes(&self.samples[s..e], self.gain());
            self.status = match std::fs::write(&out, bytes) {
                Ok(()) => format!("Exported: {} ({:.2}s)", out.display(), (e - s) as f64 / SAMPLE_RATE as f64),
                Err(err) => format!("Export failed: {err}"),
            };
        }
    }

    fn waveform_ui(&mut self, ui: &mut egui::Ui) {
        let size = ui.available_size();
        let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::from_gray(24));

        let len = self.samples.len();
        if len == 0 {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "Drop a file here",
                egui::FontId::proportional(20.0),
                Color32::GRAY,
            );
            return;
        }

        let width = rect.width() as f64;
        let max_spp = (len as f64 / width.max(1.0)).max(1.0 / 32.0);
        let min_spp = 1.0 / 32.0;

        if self.fit_pending {
            self.spp = max_spp;
            self.view_start = 0.0;
            self.fit_pending = false;
        }

        // ---- zoom at mouse (wheel) ----
        if resp.hovered() {
            let scroll = ui.input(|i| i.raw_scroll_delta.y);
            if scroll != 0.0 {
                if let Some(m) = ui.input(|i| i.pointer.hover_pos()) {
                    let rel = (m.x - rect.left()) as f64;
                    let anchor = self.view_start + rel * self.spp;
                    let factor = (-scroll as f64 * 0.0025).exp();
                    self.spp = (self.spp * factor).clamp(min_spp, max_spp);
                    self.view_start = anchor - rel * self.spp;
                }
            }
        }
        // ---- pan (right mouse drag) ----
        if resp.dragged_by(PointerButton::Secondary) {
            self.view_start -= resp.drag_delta().x as f64 * self.spp;
        }
        let view_len = width * self.spp;
        self.view_start = self.view_start.clamp(-view_len * 0.5, len as f64 - view_len * 0.5);

        let (vs, spp) = (self.view_start, self.spp);
        let x_of = |s: f64| rect.left() + ((s - vs) / spp) as f32;
        let s_of = |x: f32| vs + (x - rect.left()) as f64 * spp;

        let sh = self.shared.clone();
        let grid = self.grid();
        let snap = |s: f64| snap_to(grid, s);
        let needle_x = |n: Needle| {
            let v = match n {
                Needle::Start => sh.start.load(Relaxed),
                Needle::Play => sh.pos.load(Relaxed),
                Needle::End => sh.end.load(Relaxed),
            };
            x_of(v as f64)
        };
        let hover = ui.input(|i| i.pointer.hover_pos()).filter(|p| rect.contains(*p));

        let nearest = |px: f32| -> Option<Needle> {
            [Needle::Play, Needle::Start, Needle::End]
                .into_iter()
                .map(|n| (n, (needle_x(n) - px).abs()))
                .filter(|(_, d)| *d <= GRAB_PX)
                .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
                .map(|(n, _)| n)
        };

        // Slide bar: a strip along the bottom of the selected region.
        let slide_rect = |xs: f32, xe: f32| {
            Rect::from_min_max(
                Pos2::new(xs.clamp(rect.left(), rect.right()), rect.bottom() - SLIDE_BAR_H),
                Pos2::new(xe.clamp(rect.left(), rect.right()), rect.bottom()),
            )
        };
        let bar = slide_rect(needle_x(Needle::Start), needle_x(Needle::End));

        // ---- cursor feedback ----
        if self.slide.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
        } else if self.drag.is_some() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        } else if let Some(p) = hover {
            if nearest(p.x).is_some() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
            } else if bar.width() > 2.0 && bar.contains(p) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
            }
        }

        // ---- needles + slide: pick / drag ----
        let (pressed, down) = ui.input(|i| {
            (
                i.pointer.button_pressed(PointerButton::Primary),
                i.pointer.button_down(PointerButton::Primary),
            )
        });
        if pressed {
            if let Some(p) = hover {
                if let Some(n) = nearest(p.x) {
                    self.drag = Some(n);
                } else if bar.width() > 2.0 && bar.contains(p) {
                    self.slide = Some((s_of(p.x), sh.start.load(Relaxed), sh.end.load(Relaxed)));
                } else {
                    // Clicking empty space moves the play needle there and keeps scrubbing.
                    self.drag = Some(Needle::Play);
                }
            }
        }
        if !down {
            self.drag = None;
            self.slide = None;
        }
        if let (Some(n), true) = (self.drag, down) {
            if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
                let raw = s_of(p.x);
                let start = sh.start.load(Relaxed);
                let end = sh.end.load(Relaxed);
                match n {
                    Needle::Start => {
                        let s = (snap(raw).round().clamp(0.0, len as f64) as usize).min(end.saturating_sub(1));
                        sh.start.store(s, Relaxed);
                        if sh.pos.load(Relaxed) < s {
                            sh.pos.store(s, Relaxed);
                        }
                    }
                    Needle::End => {
                        let e = (snap(raw).round().clamp(0.0, len as f64) as usize).max(start + 1).min(len);
                        sh.end.store(e, Relaxed);
                        if sh.pos.load(Relaxed) > e {
                            sh.pos.store(e, Relaxed);
                        }
                    }
                    Needle::Play => {
                        let s = raw.round().clamp(0.0, len as f64) as usize;
                        sh.pos.store(s.clamp(start, end), Relaxed);
                    }
                }
            }
        }
        if let (Some((anchor, s0, e0)), true) = (self.slide, down) {
            if let Some(p) = ui.input(|i| i.pointer.interact_pos()) {
                let length = e0 - s0;
                let target = snap(s0 as f64 + (s_of(p.x) - anchor));
                let ns = (target.round().max(0.0) as usize).min(len.saturating_sub(length));
                sh.start.store(ns, Relaxed);
                sh.end.store(ns + length, Relaxed);
                let pos = sh.pos.load(Relaxed);
                sh.pos.store(pos.clamp(ns, ns + length), Relaxed);
            }
        }

        // ---- waveform ----
        let mid = rect.center().y;
        let half = rect.height() * 0.45;
        let wave = Color32::from_rgb(90, 180, 255);
        painter.line_segment(
            [Pos2::new(rect.left(), mid), Pos2::new(rect.right(), mid)],
            Stroke::new(1.0, Color32::from_gray(60)),
        );
        let gain = self.gain();
        let y_of = |v: f32| mid - (v * gain).clamp(-1.0, 1.0) * half;
        if spp < 1.0 {
            // Zoomed in past one sample per pixel: draw the actual sample line.
            let first = vs.floor().max(0.0) as usize;
            let last = ((vs + view_len).ceil() as usize + 1).min(len);
            let pts: Vec<Pos2> = (first..last)
                .map(|i| Pos2::new(x_of(i as f64), y_of(self.samples[i])))
                .collect();
            if pts.len() >= 2 {
                painter.add(Shape::line(pts, Stroke::new(1.5, wave)));
            }
        } else if let Some(pyr) = &self.pyramid {
            for px in 0..rect.width() as usize {
                let a = vs + px as f64 * spp;
                let b = vs + (px + 1) as f64 * spp;
                if b <= 0.0 || a >= len as f64 {
                    continue;
                }
                let a = a.max(0.0) as usize;
                let b = (b.ceil() as usize).max(a + 1);
                if let Some((lo, hi)) = pyr.range(&self.samples, a, b) {
                    let x = rect.left() + px as f32 + 0.5;
                    let (y0, y1) = (y_of(hi), y_of(lo));
                    let (y0, y1) = if y1 - y0 < 1.0 { (y0 - 0.5, y1 + 0.5) } else { (y0, y1) };
                    painter.line_segment([Pos2::new(x, y0), Pos2::new(x, y1)], Stroke::new(1.0, wave));
                }
            }
        }

        // ---- beat grid ----
        if let Some(period) = self.period() {
            let off = self.grid_offset;
            let beat_px = period / spp;
            let bar_px = beat_px * 4.0;
            if bar_px >= 6.0 {
                let first = ((vs - off) / period).floor() as i64;
                let last = ((vs + view_len - off) / period).ceil() as i64;
                for k in first..=last {
                    let s = off + k as f64 * period;
                    if s < 0.0 || s > len as f64 {
                        continue;
                    }
                    let is_bar = k.rem_euclid(4) == 0;
                    if !is_bar && beat_px < 6.0 {
                        continue;
                    }
                    let x = x_of(s);
                    let (w, col) = if is_bar {
                        (1.5, Color32::from_rgba_unmultiplied(255, 255, 255, 90))
                    } else {
                        (1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 35))
                    };
                    painter.line_segment(
                        [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                        Stroke::new(w, col),
                    );
                    if is_bar && bar_px >= 48.0 && k >= 0 {
                        painter.text(
                            Pos2::new(x + 3.0, rect.top() + 16.0),
                            egui::Align2::LEFT_TOP,
                            format!("{}", k / 4 + 1),
                            egui::FontId::proportional(11.0),
                            Color32::from_rgba_unmultiplied(255, 255, 255, 140),
                        );
                    }
                }
            }
        }

        // ---- dim outside [start, end] ----
        let xs = needle_x(Needle::Start).clamp(rect.left(), rect.right());
        let xe = needle_x(Needle::End).clamp(rect.left(), rect.right());
        let dim = Color32::from_rgba_unmultiplied(0, 0, 0, 160);
        painter.rect_filled(Rect::from_min_max(rect.min, Pos2::new(xs, rect.bottom())), 0.0, dim);
        painter.rect_filled(Rect::from_min_max(Pos2::new(xe, rect.top()), rect.max), 0.0, dim);

        // ---- slide bar ----
        let bar = slide_rect(needle_x(Needle::Start), needle_x(Needle::End));
        if bar.width() > 2.0 {
            let active = self.slide.is_some() || hover.map_or(false, |p| bar.contains(p) && nearest(p.x).is_none());
            let alpha = if active { 90 } else { 45 };
            painter.rect_filled(bar, 0.0, Color32::from_rgba_unmultiplied(255, 255, 255, alpha));
            if bar.width() > 90.0 {
                painter.text(
                    bar.center(),
                    egui::Align2::CENTER_CENTER,
                    "<  slide  >",
                    egui::FontId::proportional(12.0),
                    Color32::from_rgba_unmultiplied(255, 255, 255, 190),
                );
            }
        }

        // ---- needles ----
        let draw_needle = |n: Needle, color: Color32| {
            let x = needle_x(n);
            if x < rect.left() - 10.0 || x > rect.right() + 10.0 {
                return;
            }
            painter.line_segment(
                [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
                Stroke::new(2.0, color),
            );
            let t = rect.top();
            let pts = match n {
                Needle::Start => vec![Pos2::new(x, t), Pos2::new(x + 12.0, t), Pos2::new(x, t + 14.0)],
                Needle::End => vec![Pos2::new(x, t), Pos2::new(x - 12.0, t), Pos2::new(x, t + 14.0)],
                Needle::Play => vec![Pos2::new(x - 7.0, t), Pos2::new(x + 7.0, t), Pos2::new(x, t + 12.0)],
            };
            painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
        };
        draw_needle(Needle::Start, Color32::from_rgb(80, 220, 120));
        draw_needle(Needle::End, Color32::from_rgb(240, 90, 90));
        draw_needle(Needle::Play, Color32::from_rgb(255, 220, 80));
    }
}

fn fmt_time(samples: usize) -> String {
    let t = samples as f64 / SAMPLE_RATE as f64;
    format!("{}:{:06.3}", (t / 60.0) as u32, t % 60.0)
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Drag & drop
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if let Some(path) = dropped.into_iter().find_map(|f| f.path) {
            self.load(path);
        }

        // Space = play/pause
        if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Space)) {
            self.toggle_play();
        }

        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Open…").clicked() {
                    if let Some(path) = rfd::FileDialog::new()
                        .add_filter("audio", &["mp3", "wav", "ogg", "raw"])
                        .pick_file()
                    {
                        self.load(path);
                    }
                }
                let playing = self.shared.playing.load(Relaxed);
                if ui.button(if playing { "⏸ Pause" } else { "▶ Play" }).clicked() {
                    self.toggle_play();
                }
                let mut looping = self.shared.looping.load(Relaxed);
                if ui.checkbox(&mut looping, "Loop").changed() {
                    self.shared.looping.store(looping, Relaxed);
                }
                if ui.add_enabled(!self.samples.is_empty(), egui::Button::new("Export to .raw")).clicked() {
                    self.export();
                }
                ui.separator();
                if !self.samples.is_empty() {
                    let (s, p, e) = (
                        self.shared.start.load(Relaxed),
                        self.shared.pos.load(Relaxed),
                        self.shared.end.load(Relaxed),
                    );
                    ui.colored_label(Color32::from_rgb(80, 220, 120), format!("start {}", fmt_time(s)));
                    ui.colored_label(Color32::from_rgb(255, 220, 80), format!("play {}", fmt_time(p)));
                    ui.colored_label(Color32::from_rgb(240, 90, 90), format!("end {}", fmt_time(e)));
                    ui.label(format!("({} samples)", e.saturating_sub(s)));
                    if let Some(period) = self.period() {
                        ui.label(format!("= {:.2} beats", e.saturating_sub(s) as f64 / period));
                    }
                }
            });

            ui.horizontal(|ui| {
                let loaded = !self.samples.is_empty();
                ui.label("BPM");
                ui.add(
                    egui::DragValue::new(&mut self.bpm)
                        .speed(0.05)
                        .range(0.0..=400.0)
                        .fixed_decimals(2),
                );
                if ui.add_enabled(loaded, egui::Button::new("Detect")).clicked() {
                    self.status = if self.detect_bpm() {
                        format!("Detected {:.2} BPM", self.bpm)
                    } else {
                        "Could not detect a tempo (file too short or silent).".into()
                    };
                }
                if ui.button("x2").clicked() {
                    self.bpm = (self.bpm * 2.0).min(400.0);
                }
                if ui.button("/2").clicked() {
                    self.bpm /= 2.0;
                }
                ui.separator();

                ui.label("Beat offset");
                let ms_per_sample = 1000.0 / SAMPLE_RATE as f64;
                let mut off_ms = self.grid_offset * ms_per_sample;
                if ui
                    .add(egui::DragValue::new(&mut off_ms).speed(0.5).suffix(" ms").fixed_decimals(1))
                    .changed()
                {
                    self.grid_offset = off_ms / ms_per_sample;
                }
                if ui
                    .add_enabled(self.period().is_some(), egui::Button::new("Beat at play needle"))
                    .clicked()
                {
                    if let Some(p) = self.period() {
                        self.grid_offset = (self.shared.pos.load(Relaxed) as f64).rem_euclid(p);
                    }
                }
                ui.separator();

                if ui.checkbox(&mut self.snap, "Snap to").changed() && self.snap {
                    self.snap_selection();
                }
                let mut div_changed = false;
                egui::ComboBox::new("snap_div", "")
                    .selected_text(snap_label(self.snap_beats))
                    .width(70.0)
                    .show_ui(ui, |ui| {
                        for (v, l) in SNAP_CHOICES {
                            if ui.selectable_value(&mut self.snap_beats, v, l).changed() {
                                div_changed = true;
                            }
                        }
                    });
                if div_changed && self.snap {
                    self.snap_selection();
                }
                ui.separator();

                ui.add_enabled_ui(loaded, |ui| {
                    if ui.button("< Slide").clicked() {
                        self.slide_by(-1.0);
                    }
                    if ui.button("Slide >").clicked() {
                        self.slide_by(1.0);
                    }
                });
            });

            ui.horizontal(|ui| {
                ui.label("Volume");
                ui.add(egui::Slider::new(&mut self.gain_db, -36.0..=12.0).suffix(" dB").fixed_decimals(1));
                if ui.button("0 dB").clicked() {
                    self.gain_db = 0.0;
                }
                if ui.add_enabled(!self.samples.is_empty(), egui::Button::new("Normalize")).clicked() {
                    self.normalize();
                }
            });
        });

        self.shared.gain.store(self.gain().to_bits(), Relaxed);

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.label(&self.status);
        });

        egui::CentralPanel::default()
            .frame(egui::Frame::none())
            .show(ctx, |ui| self.waveform_ui(ui));

        // Drop overlay
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop")));
            let r = ctx.screen_rect();
            painter.rect_filled(r, 0.0, Color32::from_black_alpha(180));
            painter.text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                "Drop to load",
                egui::FontId::proportional(28.0),
                Color32::WHITE,
            );
        }

        if self.shared.playing.load(Relaxed) {
            ctx.request_repaint();
        }
    }
}

fn main() -> eframe::Result<()> {
    // winit's Wayland backend has no file drag-and-drop support, so when XWayland
    // is available (it is on KDE) run through X11 instead.
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_some() {
        std::env::remove_var("WAYLAND_DISPLAY");
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(Vec2::new(1200.0, 460.0))
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native("loopedit", options, Box::new(|_cc| Ok(Box::new(App::new()))))
}
