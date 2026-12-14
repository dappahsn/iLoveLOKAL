#![windows_subsystem = "windows"]

mod compressor;
mod icon_gen;

use compressor::{
    compress_files_parallel, format_bytes, is_supported_image_ext, CompressionLevel,
    CompressionReport,
};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, CursorIcon, FontData, FontDefinitions,
    FontFamily, FontId, Frame, Id, Key, Layout, Margin, Order, Pos2, Rect, RichText, ScrollArea,
    Sense, Shadow, Shape, Stroke, TextureHandle, TextureOptions, Vec2,
};
use image::imageops::FilterType;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    mpsc::{self, Receiver, Sender},
    Arc,
};
use std::time::Instant;

// iLoveLOKAL Brand Color Palette (Emerald Green matching official logo)
const BG_MAIN: Color32 = Color32::from_rgb(0xF5, 0xF5, 0xFA);
const SURFACE_WHITE: Color32 = Color32::from_rgb(0xFF, 0xFF, 0xFF);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(0x33, 0x33, 0x3B);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x6E, 0x6E, 0x78);
const ACCENT_BRAND: Color32 = Color32::from_rgb(0x04, 0x96, 0x67);
const ACCENT_BRAND_HOVER: Color32 = Color32::from_rgb(0x03, 0x7E, 0x56);
const ACCENT_BRAND_ACTIVE: Color32 = Color32::from_rgb(0x02, 0x67, 0x46);
const ACCENT_BRAND_DISABLED: Color32 = Color32::from_rgb(0x7C, 0xC5, 0xAE);
const DANGER_RED: Color32 = Color32::from_rgb(0xE5, 0x32, 0x2D);
const RING_TRACK_GRAY: Color32 = Color32::from_rgb(0xE2, 0xE2, 0xE8);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(0xE5, 0xE5, 0xEE);
const SUCCESS_GREEN: Color32 = Color32::from_rgb(0x04, 0x96, 0x67);
const SUCCESS_BG: Color32 = Color32::from_rgb(0xE8, 0xF7, 0xF1);
const ERROR_BG: Color32 = Color32::from_rgb(0xFD, 0xEC, 0xEC);

const EMBEDDED_ICO: &[u8] = include_bytes!("../assets/app.ico");
const EMBEDDED_WORDMARK_PNG: &[u8] = include_bytes!("../assets/logo_wordmark.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavTab {
    AllFiles,
    Pdf,
    Images,
    Archives,
}

impl NavTab {
    const ALL: [NavTab; 4] = [
        NavTab::AllFiles,
        NavTab::Pdf,
        NavTab::Images,
        NavTab::Archives,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::AllFiles => "KOMPRES SEMUA FILE",
            Self::Pdf => "KOMPRES PDF",
            Self::Images => "KOMPRES GAMBAR",
            Self::Archives => "KOMPRES ARSIP",
        }
    }

    fn hero_title(self) -> &'static str {
        match self {
            Self::AllFiles => "Kompres Semua File",
            Self::Pdf => "Kompres file PDF",
            Self::Images => "Kompres GAMBAR",
            Self::Archives => "Kompres ARSIP & File",
        }
    }

    fn hero_subtitle(self) -> &'static str {
        match self {
            Self::AllFiles => {
                "Perkecil ukuran PDF, gambar (JPG, PNG, WebP), dan file jenis apa pun 100% secara offline."
            }
            Self::Pdf => {
                "Kurangi ukuran file PDF sambil menjaga kualitas dokumen tetap tajam tanpa koneksi internet."
            }
            Self::Images => {
                "Kompres JPG, PNG, dan WebP dengan kualitas terbaik serta efisiensi ukuran maksimal di perangkat Anda."
            }
            Self::Archives => {
                "Kemas dan kompres file atau arsip menggunakan algoritma Zstandard & Deflate secara lokal."
            }
        }
    }

    fn pick_button_label(self) -> &'static str {
        "Pilih file"
    }

    fn configure_dialog(self, dialog: rfd::FileDialog) -> rfd::FileDialog {
        match self {
            Self::AllFiles => dialog
                .add_filter("Semua File (*.*)", &["*"])
                .add_filter("Dokumen PDF", &["pdf"])
                .add_filter("Gambar (JPG, PNG, WebP)", &["jpg", "jpeg", "png", "webp"]),
            Self::Pdf => dialog.add_filter("Dokumen PDF (*.pdf)", &["pdf"]),
            Self::Images => {
                dialog.add_filter("Gambar (*.jpg, *.jpeg, *.png, *.webp)", &["jpg", "jpeg", "png", "webp"])
            }
            Self::Archives => dialog
                .add_filter(
                    "Arsip & Dokumen",
                    &[
                        "zip", "tar", "7z", "rar", "gz", "txt", "csv", "json", "xml", "log",
                        "docx", "xlsx", "pptx", "bmp",
                    ],
                )
                .add_filter("Semua File (*.*)", &["*"]),
        }
    }

    fn matches_extension(self, ext: &str) -> bool {
        match self {
            Self::AllFiles | Self::Archives => true,
            Self::Pdf => ext == "pdf",
            Self::Images => is_supported_image_ext(ext),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppScreen {
    Dropzone,
    Workspace,
    Result,
}

struct SelectedFileItem {
    id: u64,
    path: PathBuf,
    file_name: String,
    extension: String,
    size_bytes: u64,
    thumbnail: Option<TextureHandle>,
}

enum WorkerMessage {
    ThumbnailReady {
        id: u64,
        width: usize,
        height: usize,
        rgba: Vec<u8>,
    },
    CompressionFinished(Result<CompressionReport, String>),
}

struct ILoveLokalApp {
    wordmark_texture: Option<TextureHandle>,
    active_tab: NavTab,
    screen: AppScreen,
    level: CompressionLevel,
    files: Vec<SelectedFileItem>,
    next_file_id: u64,
    is_compressing: bool,
    report: Option<CompressionReport>,
    result_entered_at: Option<Instant>,
    saved_destination: Option<PathBuf>,
    status_error: Option<String>,
    worker_tx: Sender<WorkerMessage>,
    worker_rx: Receiver<WorkerMessage>,
}

impl ILoveLokalApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_fonts(&cc.egui_ctx);
        configure_theme(&cc.egui_ctx);

        let wordmark_texture = image::load_from_memory(EMBEDDED_WORDMARK_PNG)
            .ok()
            .map(|img| {
                let rgba = img.to_rgba8();
                let (w, h) = rgba.dimensions();
                let color_img =
                    egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], rgba.as_raw());
                cc.egui_ctx.load_texture(
                    "ilovelokal_wordmark",
                    color_img,
                    TextureOptions::LINEAR,
                )
            });

        let (worker_tx, worker_rx) = mpsc::channel();
        Self {
            wordmark_texture,
            active_tab: NavTab::AllFiles,
            screen: AppScreen::Dropzone,
            level: CompressionLevel::Recommended,
            files: Vec::new(),
            next_file_id: 1,
            is_compressing: false,
            report: None,
            result_entered_at: None,
            saved_destination: None,
            status_error: None,
            worker_tx,
            worker_rx,
        }
    }

    fn open_file_picker(&mut self, ctx: &egui::Context) {
        if self.is_compressing {
            return;
        }
        let dialog = self.active_tab.configure_dialog(
            rfd::FileDialog::new().set_title("Pilih file untuk dikompres"),
        );
        if let Some(paths) = dialog.pick_files() {
            self.add_paths(paths, ctx);
        }
    }

    fn add_paths(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        let mut existing: HashSet<PathBuf> = self.files.iter().map(|f| f.path.clone()).collect();
        let mut switched_to_all = false;

        for path in paths {
            if !path.is_file() || existing.contains(&path) {
                continue;
            }
            let size_bytes = match fs::metadata(&path) {
                Ok(m) => m.len(),
                Err(_) => continue,
            };
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();

            if !self.active_tab.matches_extension(&ext) {
                self.active_tab = NavTab::AllFiles;
                switched_to_all = true;
            }

            let file_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string();

            let id = self.next_file_id;
            self.next_file_id += 1;
            existing.insert(path.clone());

            if is_supported_image_ext(&ext) || ext == "bmp" {
                let tx = self.worker_tx.clone();
                let img_path = path.clone();
                let ctx_clone = ctx.clone();
                std::thread::spawn(move || {
                    if let Ok(img) = image::open(&img_path) {
                        let thumb = img.resize(160, 160, FilterType::Triangle).to_rgba8();
                        let (w, h) = thumb.dimensions();
                        let _ = tx.send(WorkerMessage::ThumbnailReady {
                            id,
                            width: w as usize,
                            height: h as usize,
                            rgba: thumb.into_raw(),
                        });
                        ctx_clone.request_repaint();
                    }
                });
            }

            self.files.push(SelectedFileItem {
                id,
                path,
                file_name,
                extension: ext,
                size_bytes,
                thumbnail: None,
            });
        }

        if switched_to_all {
            self.status_error = None;
        }

        if !self.files.is_empty() && self.screen == AppScreen::Dropzone {
            self.screen = AppScreen::Workspace;
            self.status_error = None;
        }
    }

    fn start_compression(&mut self, ctx: &egui::Context) {
        if self.is_compressing || self.files.is_empty() {
            return;
        }
        self.is_compressing = true;
        self.status_error = None;
        self.saved_destination = None;

        let paths: Vec<PathBuf> = self.files.iter().map(|f| f.path.clone()).collect();
        let level = self.level;
        let tx = self.worker_tx.clone();
        let ctx_clone = ctx.clone();

        std::thread::spawn(move || {
            let result = compress_files_parallel(&paths, level);
            let _ = tx.send(WorkerMessage::CompressionFinished(result));
            ctx_clone.request_repaint();
        });
    }

    fn save_compressed_output(&mut self) {
        let Some(ref report) = self.report else {
            return;
        };

        let dialog = rfd::FileDialog::new()
            .set_title("Simpan file dikompres")
            .set_file_name(&report.suggested_filename)
            .add_filter(
                report.suggested_filter_name,
                &[report.suggested_extension.as_str()],
            );

        if let Some(dest) = dialog.save_file() {
            match fs::write(&dest, &report.output_bytes) {
                Ok(()) => {
                    self.saved_destination = Some(dest);
                    self.status_error = None;
                }
                Err(e) => {
                    self.status_error = Some(format!("Gagal menyimpan file: {e}"));
                }
            }
        }
    }

    fn reset_to_start(&mut self) {
        if self.is_compressing {
            return;
        }
        self.files.clear();
        self.report = None;
        self.result_entered_at = None;
        self.saved_destination = None;
        self.status_error = None;
        self.screen = AppScreen::Dropzone;
    }

    fn poll_worker_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.worker_rx.try_recv() {
            match msg {
                WorkerMessage::ThumbnailReady {
                    id,
                    width,
                    height,
                    rgba,
                } => {
                    if let Some(item) = self.files.iter_mut().find(|f| f.id == id) {
                        let color_img =
                            egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba);
                        let tex = ctx.load_texture(
                            format!("thumb_{id}"),
                            color_img,
                            TextureOptions::LINEAR,
                        );
                        item.thumbnail = Some(tex);
                    }
                }
                WorkerMessage::CompressionFinished(res) => {
                    self.is_compressing = false;
                    match res {
                        Ok(report) => {
                            self.report = Some(report);
                            self.result_entered_at = Some(Instant::now());
                            self.saved_destination = None;
                            self.status_error = None;
                            self.screen = AppScreen::Result;
                        }
                        Err(err) => {
                            self.status_error = Some(err);
                        }
                    }
                }
            }
        }
    }

    fn handle_drag_and_drop(&mut self, ctx: &egui::Context) {
        if self.is_compressing || self.screen == AppScreen::Result {
            return;
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            let paths: Vec<PathBuf> = dropped.into_iter().filter_map(|d| d.path).collect();
            if !paths.is_empty() {
                self.add_paths(paths, ctx);
            }
        }
    }

    fn render_navbar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("navbar_top")
            .exact_height(60.0)
            .frame(
                Frame::NONE
                    .fill(SURFACE_WHITE)
                    .inner_margin(Margin::symmetric(24, 0)),
            )
            .show(ctx, |ui| {
                let nav_rect = ui.max_rect();
                ui.horizontal_centered(|ui| {
                    // Official iLoveLOKAL Wordmark Logo
                    let logo_resp = if let Some(ref tex) = self.wordmark_texture {
                        let tex_sz = tex.size_vec2();
                        let target_h = 30.0;
                        let target_w = if tex_sz.y > 0.0 {
                            tex_sz.x * (target_h / tex_sz.y)
                        } else {
                            150.0
                        };
                        let (rect, resp) =
                            ui.allocate_exact_size(vec2(target_w, target_h), Sense::click());
                        ui.painter().image(
                            tex.id(),
                            rect,
                            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        resp
                    } else {
                        ui.label(
                            RichText::new("iLoveLOKAL")
                                .size(23.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        )
                        .interact(Sense::click())
                    };

                    if logo_resp.hovered() && !self.is_compressing {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if logo_resp.clicked() && !self.is_compressing && self.screen == AppScreen::Result
                    {
                        self.reset_to_start();
                    }

                    ui.add_space(36.0);

                    // Interactive Navigation Tabs
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for tab in NavTab::ALL {
                        let is_active = self.active_tab == tab;
                        let text_color = if is_active { ACCENT_BRAND } else { TEXT_PRIMARY };
                        let font = FontId::proportional(13.5);
                        let galley =
                            ui.painter().layout_no_wrap(tab.label().to_string(), font, text_color);
                        let desired = vec2(galley.size().x + 24.0, 58.0);
                        let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());

                        if resp.hovered() && !self.is_compressing {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            if !is_active {
                                ui.painter().rect_filled(
                                    rect.shrink2(vec2(2.0, 12.0)),
                                    6.0,
                                    Color32::from_rgb(0xF6, 0xF6, 0xFA),
                                );
                            }
                        }

                        let draw_color = if is_active || resp.hovered() {
                            ACCENT_BRAND
                        } else {
                            TEXT_PRIMARY
                        };

                        ui.painter().text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            tab.label(),
                            FontId::proportional(13.5),
                            draw_color,
                        );

                        if is_active {
                            let indicator = Rect::from_min_max(
                                pos2(rect.left() + 10.0, rect.bottom() - 3.0),
                                pos2(rect.right() - 10.0, rect.bottom()),
                            );
                            ui.painter().rect_filled(indicator, 1.5, ACCENT_BRAND);
                        }

                        if resp.clicked() && !self.is_compressing {
                            self.active_tab = tab;
                        }
                    }

                    // Offline status badge on the far right
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        Frame::NONE
                            .fill(Color32::from_rgb(0xF3, 0xF4, 0xF8))
                            .corner_radius(14.0)
                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .inner_margin(Margin::symmetric(12, 5))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(
                                    RichText::new(concat!("100% OFFLINE • v", env!("CARGO_PKG_VERSION")))
                                        .size(11.5)
                                        .strong()
                                        .color(TEXT_SECONDARY),
                                );
                                let (dot_rect, _) =
                                    ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                                ui.painter()
                                    .circle_filled(dot_rect.center(), 4.0, SUCCESS_GREEN);
                            });
                    });
                });

                // Subtle bottom divider line
                let full_bottom = Rect::from_min_max(
                    pos2(nav_rect.left() - 24.0, nav_rect.bottom() - 1.0),
                    pos2(nav_rect.right() + 24.0, nav_rect.bottom()),
                );
                ui.painter().rect_filled(full_bottom, 0.0, BORDER_SUBTLE);
            });
    }

    fn render_dropzone_screen(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(BG_MAIN))
            .show(ctx, |ui| {
                let avail = ui.available_rect_before_wrap();

                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(avail), |ui| {
                    ui.vertical_centered(|ui| {
                        let top_pad = ((avail.height() - 270.0) * 0.36).max(40.0);
                        ui.add_space(top_pad);

                        // Big centered title
                        ui.label(
                            RichText::new(self.active_tab.hero_title())
                                .size(38.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );

                        ui.add_space(10.0);

                        // Subtitle explanation
                        ui.label(
                            RichText::new(self.active_tab.hero_subtitle())
                                .size(17.0)
                                .color(TEXT_SECONDARY),
                        );

                        ui.add_space(34.0);

                        // Large red "Pilih file" button (rounding: 10.0)
                        if primary_red_button(
                            ui,
                            self.active_tab.pick_button_label(),
                            vec2(310.0, 72.0),
                            22.0,
                            true,
                        )
                        .clicked()
                        {
                            self.open_file_picker(ctx);
                        }

                        ui.add_space(16.0);
                        ui.label(
                            RichText::new("atau jatuhkan file di sini")
                                .size(13.5)
                                .color(TEXT_SECONDARY),
                        );

                        if let Some(ref err) = self.status_error {
                            ui.add_space(20.0);
                            draw_alert_banner(ui, err, DANGER_RED, ERROR_BG);
                        }
                    });
                });
            });
    }

    fn render_workspace_screen(&mut self, ctx: &egui::Context) {
        // Right Sidebar (exact width 340px, white background)
        egui::SidePanel::right("workspace_right_sidebar")
            .exact_width(340.0)
            .resizable(false)
            .frame(
                Frame::NONE
                    .fill(SURFACE_WHITE)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                let sidebar_rect = ui.max_rect();

                // Reserve bottom section for execution button
                let bottom_height = 118.0;
                let top_rect = Rect::from_min_max(
                    sidebar_rect.min,
                    pos2(sidebar_rect.max.x, sidebar_rect.max.y - bottom_height),
                );
                let bottom_rect = Rect::from_min_max(
                    pos2(sidebar_rect.min.x, sidebar_rect.max.y - bottom_height),
                    sidebar_rect.max,
                );

                // Top settings area
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(top_rect), |ui| {
                    // Header
                    Frame::NONE
                        .inner_margin(Margin::symmetric(24, 20))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new("Tingkat kompresi")
                                    .size(21.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                        });

                    let divider = Rect::from_min_size(
                        pos2(sidebar_rect.left(), ui.cursor().min.y),
                        vec2(sidebar_rect.width(), 1.0),
                    );
                    ui.painter().rect_filled(divider, 0.0, BORDER_SUBTLE);
                    ui.add_space(16.0);

                    // 3 Interactive Compression Level Cards
                    Frame::NONE
                        .inner_margin(Margin::symmetric(18, 0))
                        .show(ui, |ui| {
                            let levels = [
                                CompressionLevel::Extreme,
                                CompressionLevel::Recommended,
                                CompressionLevel::Low,
                            ];

                            for lvl in levels {
                                let selected = self.level == lvl;
                                if draw_compression_level_card(
                                    ui,
                                    lvl.title(),
                                    lvl.subtitle(),
                                    selected,
                                    !self.is_compressing,
                                )
                                .clicked()
                                    && !self.is_compressing
                                {
                                    self.level = lvl;
                                }
                                ui.add_space(10.0);
                            }

                            if let Some(ref err) = self.status_error {
                                ui.add_space(8.0);
                                draw_alert_banner(ui, err, DANGER_RED, ERROR_BG);
                            }
                        });
                });

                // Bottom action area
                ui.painter().rect_filled(
                    Rect::from_min_size(bottom_rect.min, vec2(bottom_rect.width(), 1.0)),
                    0.0,
                    BORDER_SUBTLE,
                );

                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(bottom_rect), |ui| {
                    Frame::NONE
                        .inner_margin(Margin::symmetric(20, 14))
                        .show(ui, |ui| {
                            let total_bytes: u64 = self.files.iter().map(|f| f.size_bytes).sum();
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{} file dipilih • {}",
                                        self.files.len(),
                                        format_bytes(total_bytes)
                                    ))
                                    .size(12.5)
                                    .color(TEXT_SECONDARY),
                                );
                            });
                            ui.add_space(8.0);

                            let btn_width = ui.available_width();
                            let btn_label = if self.is_compressing {
                                "Mengompres..."
                            } else {
                                "Kompres file ➔"
                            };

                            let resp = primary_red_button_with_spinner(
                                ui,
                                btn_label,
                                vec2(btn_width, 56.0),
                                18.5,
                                !self.is_compressing && !self.files.is_empty(),
                                self.is_compressing,
                            );

                            if resp.clicked() {
                                self.start_compression(ctx);
                            }
                        });
                });
            });

        // Left Central Workspace (File Grid + Floating '+' Button with Count Badge)
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(BG_MAIN))
            .show(ctx, |ui| {
                let workspace_rect = ui.max_rect();
                let mut remove_idx: Option<usize> = None;

                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::NONE
                            .inner_margin(Margin {
                                left: 28,
                                right: 92, // leave breathing room for floating '+' button
                                top: 28,
                                bottom: 28,
                            })
                            .show(ui, |ui| {
                                let card_w = 186.0;
                                let card_h = 228.0;
                                let gap = 18.0;
                                let avail_w = ui.available_width().max(card_w);
                                let cols =
                                    (((avail_w + gap) / (card_w + gap)).floor() as usize).max(1);

                                for (chunk_idx, row_items) in
                                    self.files.chunks(cols).enumerate()
                                {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = gap;
                                        for (col_idx, item) in row_items.iter().enumerate() {
                                            let global_idx = chunk_idx * cols + col_idx;
                                            if draw_file_preview_card(
                                                ui,
                                                item,
                                                vec2(card_w, card_h),
                                                !self.is_compressing,
                                            ) {
                                                remove_idx = Some(global_idx);
                                            }
                                        }
                                    });
                                    ui.add_space(gap);
                                }
                            });
                    });

                if let Some(idx) = remove_idx {
                    if idx < self.files.len() && !self.is_compressing {
                        self.files.remove(idx);
                        if self.files.is_empty() {
                            self.screen = AppScreen::Dropzone;
                        }
                    }
                }

                // Floating red circular '+' button + file count badge at top-right of workspace
                let fab_center = pos2(workspace_rect.right() - 44.0, workspace_rect.top() + 50.0);
                let fab_rect = Rect::from_center_size(fab_center, vec2(52.0, 52.0));

                egui::Area::new(Id::new("floating_add_files_btn"))
                    .order(Order::Foreground)
                    .fixed_pos(fab_rect.min)
                    .show(ctx, |ui| {
                        let (rect, resp) = ui.allocate_exact_size(vec2(56.0, 56.0), Sense::click());
                        let circle_center = pos2(rect.center().x - 2.0, rect.center().y + 2.0);
                        let radius = 25.0;

                        if resp.hovered() && !self.is_compressing {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                        }

                        // Soft drop shadow
                        ui.painter().circle_filled(
                            circle_center + vec2(0.0, 3.0),
                            radius,
                            Color32::from_black_alpha(36),
                        );

                        let fill = if self.is_compressing {
                            ACCENT_BRAND_DISABLED
                        } else if resp.is_pointer_button_down_on() {
                            ACCENT_BRAND_ACTIVE
                        } else if resp.hovered() {
                            ACCENT_BRAND_HOVER
                        } else {
                            ACCENT_BRAND
                        };

                        ui.painter().circle_filled(circle_center, radius, fill);

                        // Crisp white '+' icon
                        let plus_stroke = Stroke::new(2.8_f32, SURFACE_WHITE);
                        ui.painter().line_segment(
                            [
                                circle_center - vec2(8.5, 0.0),
                                circle_center + vec2(8.5, 0.0),
                            ],
                            plus_stroke,
                        );
                        ui.painter().line_segment(
                            [
                                circle_center - vec2(0.0, 8.5),
                                circle_center + vec2(0.0, 8.5),
                            ],
                            plus_stroke,
                        );

                        // File count badge on top-left/top-right corner of the '+' button
                        let count_str = self.files.len().to_string();
                        let badge_w = if count_str.len() > 1 { 26.0 } else { 22.0 };
                        let badge_rect = Rect::from_center_size(
                            circle_center + vec2(-17.0, -17.0),
                            vec2(badge_w, 22.0),
                        );
                        ui.painter()
                            .rect_filled(badge_rect, 11.0, TEXT_PRIMARY);
                        ui.painter().rect_stroke(
                            badge_rect,
                            11.0,
                            Stroke::new(2.0_f32, SURFACE_WHITE),
                            egui::StrokeKind::Outside,
                        );
                        ui.painter().text(
                            badge_rect.center(),
                            Align2::CENTER_CENTER,
                            count_str,
                            FontId::proportional(11.5),
                            SURFACE_WHITE,
                        );

                        if resp.on_hover_text("Tambah file lain").clicked() && !self.is_compressing
                        {
                            self.open_file_picker(ctx);
                        }
                    });
            });
    }

    fn render_result_screen(&mut self, ctx: &egui::Context) {
        let Some(report) = self.report.clone() else {
            self.screen = AppScreen::Dropzone;
            return;
        };

        // Smooth animation factor (0.0 -> 1.0 over 500ms) for the custom Painter progress ring
        let anim_t = if let Some(t0) = self.result_entered_at {
            let elapsed = t0.elapsed().as_secs_f32();
            if elapsed < 0.55 {
                ctx.request_repaint();
                let x = (elapsed / 0.55).clamp(0.0, 1.0);
                1.0 - (1.0 - x).powi(3)
            } else {
                1.0
            }
        } else {
            1.0
        };

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(BG_MAIN))
            .show(ctx, |ui| {
                let avail = ui.available_rect_before_wrap();
                let mut trigger_back = false;
                let mut trigger_save = false;

                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(avail), |ui| {
                    ui.vertical_centered(|ui| {
                        let top_pad = ((avail.height() - 390.0) * 0.30).max(28.0);
                        ui.add_space(top_pad);

                        // Title
                        ui.label(
                            RichText::new("File sudah dikompres!")
                                .size(35.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );

                        ui.add_space(28.0);

                        // Action row: Dark circular back button (←) + Large red save button
                        let row_w = 408.0;
                        ui.allocate_ui_with_layout(
                            vec2(row_w, 64.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 16.0;

                                // Dark circular back button (←)
                                let (back_rect, back_resp) =
                                    ui.allocate_exact_size(vec2(52.0, 52.0), Sense::click());
                                if back_resp.hovered() {
                                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                }
                                let back_fill = if back_resp.is_pointer_button_down_on() {
                                    Color32::from_rgb(0x18, 0x18, 0x1D)
                                } else if back_resp.hovered() {
                                    Color32::from_rgb(0x23, 0x23, 0x2A)
                                } else {
                                    TEXT_PRIMARY
                                };
                                ui.painter().circle_filled(
                                    back_rect.center() + vec2(0.0, 2.0),
                                    25.0,
                                    Color32::from_black_alpha(25),
                                );
                                ui.painter()
                                    .circle_filled(back_rect.center(), 25.0, back_fill);

                                // Crisp left arrow drawn with Painter so it never depends on glyph metrics
                                draw_left_arrow_icon(ui.painter(), back_rect.center(), SURFACE_WHITE);

                                if back_resp.on_hover_text("Kembali & ulangi dari awal").clicked()
                                {
                                    trigger_back = true;
                                }

                                // Large red save button
                                if primary_red_button(
                                    ui,
                                    "⬇  Simpan file dikompres",
                                    vec2(340.0, 62.0),
                                    19.5,
                                    true,
                                )
                                .clicked()
                                {
                                    trigger_save = true;
                                }
                            },
                        );

                        ui.add_space(30.0);

                        // Statistics Card with custom egui::Painter progress ring
                        Frame::NONE
                            .fill(SURFACE_WHITE)
                            .corner_radius(14.0)
                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .shadow(Shadow {
                                offset: [0, 4],
                                blur: 16,
                                spread: 0,
                                color: Color32::from_black_alpha(12),
                            })
                            .inner_margin(Margin::symmetric(32, 26))
                            .show(ui, |ui| {
                                ui.set_max_width(520.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 28.0;

                                    // Manual egui::Painter Progress Ring
                                    let saved_pct = report.saved_percentage();
                                    let displayed_pct = saved_pct * anim_t;
                                    draw_savings_progress_ring(ui, displayed_pct, 122.0, 11.5);

                                    // Size comparison summary alongside the ring
                                    ui.vertical(|ui| {
                                        ui.add_space(10.0);
                                        let headline = if saved_pct >= 1.0 {
                                            format!(
                                                "Ukuran file berkurang {:.0}% dari ukuran asli!",
                                                saved_pct
                                            )
                                        } else {
                                            "File sudah berada pada ukuran paling optimal.".to_string()
                                        };
                                        ui.label(
                                            RichText::new(headline)
                                                .size(16.0)
                                                .color(TEXT_SECONDARY),
                                        );

                                        ui.add_space(8.0);

                                        // Before -> After comparison (e.g. 1.99 MB -> 153.20 KB)
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 8.0;
                                            ui.label(
                                                RichText::new(format_bytes(
                                                    report.total_original_bytes,
                                                ))
                                                .size(22.0)
                                                .color(TEXT_SECONDARY),
                                            );
                                            ui.label(
                                                RichText::new("→")
                                                    .size(22.0)
                                                    .strong()
                                                    .color(ACCENT_BRAND),
                                            );
                                            ui.label(
                                                RichText::new(format_bytes(
                                                    report.total_compressed_bytes,
                                                ))
                                                .size(23.0)
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                            );
                                        });

                                        ui.add_space(10.0);
                                        let meta_desc = if report.file_stats.len() > 1 {
                                            format!(
                                                "{} file digabung ke {} • {}",
                                                report.file_stats.len(),
                                                report.suggested_filename,
                                                self.level.title()
                                            )
                                        } else {
                                            format!(
                                                "{} • {}",
                                                report.suggested_filename,
                                                self.level.title()
                                            )
                                        };
                                        ui.label(
                                            RichText::new(meta_desc)
                                                .size(12.5)
                                                .color(TEXT_SECONDARY),
                                        );
                                    });
                                });

                                if report.file_stats.len() > 1 {
                                    ui.add_space(14.0);
                                    let sep_rect = Rect::from_min_size(
                                        ui.cursor().min,
                                        vec2(ui.available_width(), 1.0),
                                    );
                                    ui.painter().rect_filled(sep_rect, 0.0, BORDER_SUBTLE);
                                    ui.add_space(10.0);

                                    ScrollArea::vertical()
                                        .id_salt("per_file_stats_scroll")
                                        .max_height(105.0)
                                        .show(ui, |ui| {
                                            for stat in &report.file_stats {
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(truncate_middle(
                                                            &stat.file_name,
                                                            32,
                                                        ))
                                                        .size(12.0)
                                                        .color(TEXT_PRIMARY),
                                                    );
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "{} → {}",
                                                                    format_bytes(
                                                                        stat.original_size
                                                                    ),
                                                                    format_bytes(
                                                                        stat.compressed_size
                                                                    )
                                                                ))
                                                                .size(12.0)
                                                                .color(TEXT_SECONDARY),
                                                            );
                                                        },
                                                    );
                                                });
                                            }
                                        });
                                }
                            });

                        if let Some(ref saved_path) = self.saved_destination {
                            ui.add_space(18.0);
                            draw_alert_banner(
                                ui,
                                &format!("✓ Berhasil disimpan ke: {}", saved_path.display()),
                                SUCCESS_GREEN,
                                SUCCESS_BG,
                            );
                        }

                        if let Some(ref err) = self.status_error {
                            ui.add_space(18.0);
                            draw_alert_banner(ui, err, DANGER_RED, ERROR_BG);
                        }
                    });
                });

                if trigger_back {
                    self.reset_to_start();
                }
                if trigger_save {
                    self.save_compressed_output();
                }
            });
    }

    fn render_drag_hover_overlay(&self, ctx: &egui::Context) {
        if self.is_compressing || self.screen == AppScreen::Result {
            return;
        }
        let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if !hovering_files {
            return;
        }

        let screen_rect = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            Order::Tooltip,
            Id::new("drag_drop_overlay"),
        ));

        let inset = screen_rect.shrink(18.0);
        painter.rect_filled(inset, 14.0, Color32::from_rgba_unmultiplied(4, 150, 103, 22));
        painter.rect_stroke(
            inset,
            14.0,
            Stroke::new(3.0_f32, ACCENT_BRAND),
            egui::StrokeKind::Inside,
        );

        let badge = Rect::from_center_size(inset.center(), vec2(380.0, 64.0));
        painter.rect_filled(badge, 12.0, SURFACE_WHITE);
        painter.rect_stroke(
            badge,
            12.0,
            Stroke::new(1.5_f32, ACCENT_BRAND),
            egui::StrokeKind::Inside,
        );
        painter.text(
            badge.center(),
            Align2::CENTER_CENTER,
            "Lepaskan file di sini untuk menambahkan",
            FontId::proportional(17.0),
            ACCENT_BRAND,
        );
    }
}

impl eframe::App for ILoveLokalApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker_messages(ctx);
        self.handle_drag_and_drop(ctx);

        if self.is_compressing {
            ctx.request_repaint();
        }

        // Keyboard shortcut: Ctrl+O to pick files on Dropzone/Workspace
        if !self.is_compressing
            && self.screen != AppScreen::Result
            && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::O))
        {
            self.open_file_picker(ctx);
        }

        self.render_navbar(ctx);

        match self.screen {
            AppScreen::Dropzone => self.render_dropzone_screen(ctx),
            AppScreen::Workspace => self.render_workspace_screen(ctx),
            AppScreen::Result => self.render_result_screen(ctx),
        }

        self.render_drag_hover_overlay(ctx);
    }
}

/// Primary rounded red button (`rounding: 10.0`).
fn primary_red_button(
    ui: &mut egui::Ui,
    label: &str,
    size: Vec2,
    font_size: f32,
    enabled: bool,
) -> egui::Response {
    primary_red_button_with_spinner(ui, label, size, font_size, enabled, false)
}

fn primary_red_button_with_spinner(
    ui: &mut egui::Ui,
    label: &str,
    size: Vec2,
    font_size: f32,
    enabled: bool,
    show_spinner: bool,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);

    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let fill = if !enabled {
        ACCENT_BRAND_DISABLED
    } else if resp.is_pointer_button_down_on() {
        ACCENT_BRAND_ACTIVE
    } else if resp.hovered() {
        ACCENT_BRAND_HOVER
    } else {
        ACCENT_BRAND
    };

    if enabled {
        ui.painter().rect_filled(
            rect.translate(vec2(0.0, 3.0)),
            10.0,
            Color32::from_rgba_unmultiplied(4, 150, 103, 46),
        );
    }

    ui.painter().rect_filled(rect, 10.0, fill);

    if show_spinner {
        let t = ui.input(|i| i.time) as f32;
        let spin_center = pos2(rect.center().x - 66.0, rect.center().y);
        draw_inline_spinner(ui.painter(), spin_center, 8.5, 2.4, t * 5.0, SURFACE_WHITE);
        ui.painter().text(
            pos2(rect.center().x + 12.0, rect.center().y),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(font_size),
            SURFACE_WHITE,
        );
    } else {
        ui.painter().text(
            rect.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(font_size),
            SURFACE_WHITE,
        );
    }

    resp
}

fn draw_inline_spinner(
    painter: &egui::Painter,
    center: Pos2,
    radius: f32,
    thickness: f32,
    start_angle: f32,
    color: Color32,
) {
    painter.circle_stroke(
        center,
        radius,
        Stroke::new(thickness, Color32::from_white_alpha(70)),
    );
    let sweep = std::f32::consts::TAU * 0.68;
    let steps = 20usize;
    let pts: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let a = start_angle + (i as f32 / steps as f32) * sweep;
            pos2(center.x + radius * a.cos(), center.y + radius * a.sin())
        })
        .collect();
    painter.add(Shape::line(pts, Stroke::new(thickness, color)));
}

/// Interactive compression level option card with radio indicator and dark border when selected.
fn draw_compression_level_card(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    selected: bool,
    enabled: bool,
) -> egui::Response {
    let desired = vec2(ui.available_width(), 80.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);

    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let bg = if selected {
        Color32::from_rgb(0xF8, 0xF8, 0xFC)
    } else if enabled && resp.hovered() {
        Color32::from_rgb(0xFB, 0xFB, 0xFE)
    } else {
        SURFACE_WHITE
    };

    let border = if selected {
        Stroke::new(2.0_f32, TEXT_PRIMARY)
    } else if enabled && resp.hovered() {
        Stroke::new(1.2_f32, Color32::from_rgb(0xC5, 0xC5, 0xD2))
    } else {
        Stroke::new(1.0_f32, BORDER_SUBTLE)
    };

    ui.painter().rect_filled(rect, 10.0, bg);
    ui.painter()
        .rect_stroke(rect, 10.0, border, egui::StrokeKind::Inside);

    // Radio indicator circle on left
    let radio_center = pos2(rect.left() + 24.0, rect.center().y);
    if selected {
        ui.painter()
            .circle_stroke(radio_center, 9.0, Stroke::new(2.0_f32, ACCENT_BRAND));
        ui.painter().circle_filled(radio_center, 5.0, ACCENT_BRAND);
    } else {
        ui.painter().circle_stroke(
            radio_center,
            9.0,
            Stroke::new(1.6_f32, Color32::from_rgb(0xB8, 0xB8, 0xC6)),
        );
    }

    // Title & subtitle
    let text_x = rect.left() + 46.0;
    ui.painter().text(
        pos2(text_x, rect.top() + 25.0),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(15.5),
        if selected { ACCENT_BRAND } else { TEXT_PRIMARY },
    );
    ui.painter().text(
        pos2(text_x, rect.top() + 51.0),
        Align2::LEFT_CENTER,
        subtitle,
        FontId::proportional(13.0),
        TEXT_SECONDARY,
    );

    resp
}

/// File preview card in workspace grid (`rounding: 10.0`, subtle shadow, thumbnail/extension box, delete `✕`).
/// Returns `true` if the `✕` remove button was clicked.
fn draw_file_preview_card(
    ui: &mut egui::Ui,
    item: &SelectedFileItem,
    size: Vec2,
    can_remove: bool,
) -> bool {
    let (rect, card_resp) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();

    // Soft shadow + white rounded card
    painter.rect_filled(
        rect.translate(vec2(0.0, 3.0)),
        10.0,
        Color32::from_black_alpha(12),
    );
    painter.rect_filled(rect, 10.0, SURFACE_WHITE);
    let card_border = if card_resp.hovered() {
        Stroke::new(1.2_f32, Color32::from_rgb(0xD0, 0xD0, 0xDC))
    } else {
        Stroke::new(1.0_f32, BORDER_SUBTLE)
    };
    painter.rect_stroke(rect, 10.0, card_border, egui::StrokeKind::Inside);

    // Preview box (thumbnail or styled extension icon)
    let preview_rect = Rect::from_min_max(
        pos2(rect.left() + 14.0, rect.top() + 14.0),
        pos2(rect.right() - 14.0, rect.top() + 152.0),
    );
    painter.rect_filled(preview_rect, 8.0, Color32::from_rgb(0xF6, 0xF6, 0xFA));

    if let Some(ref tex) = item.thumbnail {
        let tex_size = tex.size_vec2();
        if tex_size.x > 0.0 && tex_size.y > 0.0 {
            let avail = preview_rect.shrink(8.0).size();
            let scale = (avail.x / tex_size.x).min(avail.y / tex_size.y).min(1.0);
            let draw_sz = tex_size * scale;
            let img_rect = Rect::from_center_size(preview_rect.center(), draw_sz);
            painter.image(
                tex.id(),
                img_rect,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
    } else {
        draw_extension_badge(painter, preview_rect.center(), &item.extension);
    }

    // Truncated filename
    let display_name = truncate_middle(&item.file_name, 21);
    painter.text(
        pos2(rect.center().x, rect.top() + 174.0),
        Align2::CENTER_CENTER,
        display_name,
        FontId::proportional(13.5),
        TEXT_PRIMARY,
    );

    // Original file size pill
    painter.text(
        pos2(rect.center().x, rect.top() + 199.0),
        Align2::CENTER_CENTER,
        format_bytes(item.size_bytes),
        FontId::proportional(12.0),
        TEXT_SECONDARY,
    );

    // Remove button `✕` at top-right corner of card
    let del_rect = Rect::from_center_size(
        pos2(rect.right() - 19.0, rect.top() + 19.0),
        vec2(26.0, 26.0),
    );
    let del_resp = ui.interact(
        del_rect,
        ui.make_persistent_id(("del_file_btn", item.id)),
        if can_remove {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    if can_remove && del_resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let (del_bg, del_fg) = if can_remove && del_resp.hovered() {
        (DANGER_RED, SURFACE_WHITE)
    } else {
        (Color32::from_rgba_unmultiplied(255, 255, 255, 235), TEXT_SECONDARY)
    };

    painter.circle_filled(del_rect.center(), 12.5, del_bg);
    painter.circle_stroke(
        del_rect.center(),
        12.5,
        Stroke::new(
            1.0_f32,
            if can_remove && del_resp.hovered() {
                DANGER_RED
            } else {
                BORDER_SUBTLE
            },
        ),
    );
    painter.text(
        del_rect.center(),
        Align2::CENTER_CENTER,
        "✕",
        FontId::proportional(12.5),
        del_fg,
    );

    card_resp.on_hover_text(format!(
        "{}\nUkuran asli: {}",
        item.path.display(),
        format_bytes(item.size_bytes)
    ));

    can_remove && del_resp.on_hover_text("Hapus file").clicked()
}

fn draw_extension_badge(painter: &egui::Painter, center: Pos2, ext: &str) {
    let badge_text = if ext.is_empty() {
        "FILE".to_string()
    } else {
        ext.to_ascii_uppercase()
    };
    let short_label: String = badge_text.chars().take(5).collect();

    let badge_color = match ext {
        "pdf" => DANGER_RED,
        "jpg" | "jpeg" | "png" | "webp" | "bmp" => ACCENT_BRAND,
        "zip" | "rar" | "7z" | "tar" | "gz" => Color32::from_rgb(0xD9, 0x77, 0x06),
        _ => Color32::from_rgb(0x55, 0x5B, 0x6E),
    };

    // Document outline sheet
    let doc_rect = Rect::from_center_size(center, vec2(62.0, 78.0));
    painter.rect_filled(
        doc_rect.translate(vec2(0.0, 2.0)),
        8.0,
        Color32::from_black_alpha(12),
    );
    painter.rect_filled(doc_rect, 8.0, SURFACE_WHITE);
    painter.rect_stroke(
        doc_rect,
        8.0,
        Stroke::new(1.5_f32, Color32::from_rgb(0xDC, 0xDC, 0xE6)),
        egui::StrokeKind::Inside,
    );

    // Decorative document text lines
    for i in 0..3 {
        let y = doc_rect.top() + 17.0 + (i as f32) * 8.0;
        let w = if i == 2 { 24.0 } else { 36.0 };
        painter.line_segment(
            [
                pos2(doc_rect.left() + 13.0, y),
                pos2(doc_rect.left() + 13.0 + w, y),
            ],
            Stroke::new(2.0_f32, Color32::from_rgb(0xE4, 0xE4, 0xEE)),
        );
    }

    // Extension color pill inside bottom of document sheet
    let pill_rect = Rect::from_center_size(
        pos2(center.x, doc_rect.bottom() - 19.0),
        vec2(50.0, 22.0),
    );
    painter.rect_filled(pill_rect, 5.0, badge_color);
    painter.text(
        pill_rect.center(),
        Align2::CENTER_CENTER,
        short_label,
        FontId::proportional(11.5),
        SURFACE_WHITE,
    );
}

/// Manual circular progress ring drawn via `egui::Painter` (`arc` `#E5322D` over `#E2E2E8`).
fn draw_savings_progress_ring(
    ui: &mut egui::Ui,
    saved_percentage: f32,
    diameter: f32,
    thickness: f32,
) {
    let (rect, _) = ui.allocate_exact_size(vec2(diameter, diameter), Sense::hover());
    let painter = ui.painter();
    let center = rect.center();
    let radius = (diameter - thickness) * 0.5 - 1.0;

    // Base gray track circle (#E2E2E8)
    painter.circle_stroke(center, radius, Stroke::new(thickness, RING_TRACK_GRAY));

    // Brand emerald foreground arc (#049667) starting from 12 o'clock (-PI/2)
    let fraction = (saved_percentage / 100.0).clamp(0.0, 1.0);
    if fraction >= 0.999 {
        painter.circle_stroke(center, radius, Stroke::new(thickness, ACCENT_BRAND));
    } else if fraction > 0.003 {
        let start_angle = -std::f32::consts::FRAC_PI_2;
        let sweep = fraction * std::f32::consts::TAU;
        let steps = ((fraction * 96.0).ceil() as usize).max(10);

        let pts: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let t = i as f32 / steps as f32;
                let a = start_angle + t * sweep;
                pos2(center.x + radius * a.cos(), center.y + radius * a.sin())
            })
            .collect();

        if let (Some(&first), Some(&last)) = (pts.first(), pts.last()) {
            painter.circle_filled(first, thickness * 0.5, ACCENT_BRAND);
            painter.circle_filled(last, thickness * 0.5, ACCENT_BRAND);
        }
        painter.add(Shape::line(pts, Stroke::new(thickness, ACCENT_BRAND)));
    }

    // Center percentage text ("XX%" + "TERSIMPAN")
    painter.text(
        pos2(center.x, center.y - 7.0),
        Align2::CENTER_CENTER,
        format!("{:.0}%", saved_percentage.round()),
        FontId::proportional(24.0),
        TEXT_PRIMARY,
    );
    painter.text(
        pos2(center.x, center.y + 14.0),
        Align2::CENTER_CENTER,
        "TERSIMPAN",
        FontId::proportional(10.5),
        TEXT_SECONDARY,
    );
}

fn draw_left_arrow_icon(painter: &egui::Painter, center: Pos2, color: Color32) {
    let stroke = Stroke::new(2.4_f32, color);
    let left = pos2(center.x - 8.0, center.y);
    let right = pos2(center.x + 8.0, center.y);
    painter.line_segment([left, right], stroke);
    painter.line_segment([left, pos2(center.x - 2.0, center.y - 6.0)], stroke);
    painter.line_segment([left, pos2(center.x - 2.0, center.y + 6.0)], stroke);
}

fn draw_alert_banner(ui: &mut egui::Ui, message: &str, fg: Color32, bg: Color32) {
    Frame::NONE
        .fill(bg)
        .corner_radius(8.0)
        .stroke(Stroke::new(1.0_f32, fg.gamma_multiply(0.35)))
        .inner_margin(Margin::symmetric(16, 10))
        .show(ui, |ui| {
            ui.label(RichText::new(message).size(13.0).color(fg));
        });
}

fn truncate_middle(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars || max_chars < 8 {
        return s.to_string();
    }
    let head = (max_chars - 3) / 2 + 1;
    let tail = max_chars - 3 - head;
    let prefix: String = chars[..head].iter().collect();
    let suffix: String = chars[chars.len() - tail..].iter().collect();
    format!("{prefix}...{suffix}")
}

fn configure_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    // Load native Windows Segoe UI & Segoe UI Symbol so Indonesian text and Unicode icons
    // (❤, ➔, ✕, ←, ⬇) render crisply without any missing glyphs.
    let win_fonts_dir = Path::new(r"C:\Windows\Fonts");
    if let Ok(segoe) = fs::read(win_fonts_dir.join("segoeui.ttf")) {
        fonts
            .font_data
            .insert("segoe_ui".to_owned(), Arc::new(FontData::from_owned(segoe)));
        if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
            prop.insert(0, "segoe_ui".to_owned());
        }
    }

    if let Ok(sym) = fs::read(win_fonts_dir.join("seguisym.ttf")) {
        fonts
            .font_data
            .insert("segoe_sym".to_owned(), Arc::new(FontData::from_owned(sym)));
        if let Some(prop) = fonts.families.get_mut(&FontFamily::Proportional) {
            prop.insert(1.min(prop.len()), "segoe_sym".to_owned());
        }
    }

    ctx.set_fonts(fonts);
}

fn configure_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = BG_MAIN;
    visuals.window_fill = SURFACE_WHITE;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.widgets.noninteractive.bg_fill = SURFACE_WHITE;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(10);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(10);
    visuals.widgets.active.corner_radius = CornerRadius::same(10);
    visuals.selection.bg_fill = ACCENT_BRAND;
    ctx.set_visuals(visuals);
}

fn load_viewport_icon() -> Arc<egui::IconData> {
    if let Ok(decoded) = image::load_from_memory(EMBEDDED_ICO) {
        let rgba = decoded.to_rgba8();
        let (width, height) = rgba.dimensions();
        return Arc::new(egui::IconData {
            rgba: rgba.into_raw(),
            width,
            height,
        });
    }

    let fallback = icon_gen::render_icon_256();
    let (width, height) = fallback.dimensions();
    Arc::new(egui::IconData {
        rgba: fallback.into_raw(),
        width,
        height,
    })
}

#[cfg(target_os = "windows")]
fn register_app_mutex() -> isize {
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            lp_mutex_attributes: *const core::ffi::c_void,
            b_initial_owner: i32,
            lp_name: *const u16,
        ) -> isize;
    }
    let mut wide_name: Vec<u16> = "iLoveLOKAL_AppMutex_v1".encode_utf16().collect();
    wide_name.push(0);
    // Keep handle alive for the process lifetime so Inno Setup detects running instances cleanly
    unsafe { CreateMutexW(core::ptr::null(), 0, wide_name.as_ptr()) }
}

fn main() -> eframe::Result<()> {
    #[cfg(target_os = "windows")]
    let _mutex_guard = register_app_mutex();

    let viewport = egui::ViewportBuilder::default()
        .with_title("iLoveLOKAL")
        .with_inner_size([1120.0, 720.0])
        .with_min_inner_size([860.0, 560.0])
        .with_icon(load_viewport_icon());

    let native_options = eframe::NativeOptions {
        viewport,
        // Disable persistent window/storage files in %APPDATA% for zero-footprint offline operation
        persist_window: false,
        ..Default::default()
    };

    eframe::run_native(
        "iLoveLOKAL",
        native_options,
        Box::new(|cc| Ok(Box::new(ILoveLokalApp::new(cc)))),
    )
}
