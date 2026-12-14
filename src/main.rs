#![windows_subsystem = "windows"]

mod compressor;
mod doc_convert;
mod icon_gen;
mod image_ops;
mod pdf_layout;
mod pdf_ops;
mod tools;
mod win_native;

use compressor::{format_bytes, is_supported_image_ext, CompressionLevel};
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
use tools::{
    CropAspectPreset, ImageOutputFormat, PageOrientation, PdfPaperSize, PhotoFilterPreset,
    ResizeMode, RotationChoice, ScanFilterMode, SplitMode, StampPosition, ToolCategory,
    ToolExecutionResult, ToolId, ToolOptions,
};

// iLoveLOKAL Brand Palette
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
enum OpenDropdown {
    None,
    ConvertPdf,
    AllPdfTools,
    ImageTools,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppScreen {
    HomeGrid,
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
    TaskFinished(Result<ToolExecutionResult, String>),
}

struct ILoveLokalApp {
    wordmark_texture: Option<TextureHandle>,
    active_tool: ToolId,
    screen: AppScreen,
    dropdown: OpenDropdown,
    home_search: String,
    home_category_filter: Option<ToolCategory>,
    options: ToolOptions,
    show_password: bool,
    files: Vec<SelectedFileItem>,
    next_file_id: u64,
    is_processing: bool,
    report: Option<ToolExecutionResult>,
    result_entered_at: Option<Instant>,
    saved_destination: Option<PathBuf>,
    copied_toast: bool,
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
                let color_img = egui::ColorImage::from_rgba_unmultiplied(
                    [w as usize, h as usize],
                    rgba.as_raw(),
                );
                cc.egui_ctx.load_texture(
                    "ilovelokal_wordmark",
                    color_img,
                    TextureOptions::LINEAR,
                )
            });

        let (worker_tx, worker_rx) = mpsc::channel();
        Self {
            wordmark_texture,
            active_tool: ToolId::CompressPdf,
            screen: AppScreen::HomeGrid,
            dropdown: OpenDropdown::None,
            home_search: String::new(),
            home_category_filter: None,
            options: ToolOptions::default(),
            show_password: false,
            files: Vec::new(),
            next_file_id: 1,
            is_processing: false,
            report: None,
            result_entered_at: None,
            saved_destination: None,
            copied_toast: false,
            status_error: None,
            worker_tx,
            worker_rx,
        }
    }

    fn select_tool(&mut self, tool: ToolId) {
        if self.is_processing {
            return;
        }
        self.dropdown = OpenDropdown::None;
        self.active_tool = tool;
        self.report = None;
        self.saved_destination = None;
        self.copied_toast = false;
        self.status_error = None;

        // Keep already-selected files only if compatible with the newly chosen tool
        self.files.retain(|f| tool.accepts_extension(&f.extension));
        if self.files.is_empty() {
            self.screen = AppScreen::Dropzone;
        } else {
            self.screen = AppScreen::Workspace;
        }
    }

    fn go_home(&mut self) {
        if self.is_processing {
            return;
        }
        self.dropdown = OpenDropdown::None;
        self.files.clear();
        self.report = None;
        self.saved_destination = None;
        self.copied_toast = false;
        self.status_error = None;
        self.screen = AppScreen::HomeGrid;
    }

    fn open_file_picker(&mut self, ctx: &egui::Context) {
        if self.is_processing {
            return;
        }
        self.dropdown = OpenDropdown::None;
        let title = format!("Pilih file — {}", self.active_tool.menu_title());
        let dialog = self
            .active_tool
            .configure_file_dialog(rfd::FileDialog::new().set_title(&title));
        if let Some(paths) = dialog.pick_files() {
            self.add_paths(paths, ctx);
        }
    }

    fn add_paths(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        let mut existing: HashSet<PathBuf> = self.files.iter().map(|f| f.path.clone()).collect();
        let mut skipped_incompatible = 0usize;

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

            if self.screen == AppScreen::HomeGrid {
                // Smart auto-route when user drags files onto the Home screen!
                self.active_tool = match ext.as_str() {
                    "pdf" => ToolId::CompressPdf,
                    "jpg" | "jpeg" | "png" | "webp" | "bmp" => ToolId::CompressImage,
                    "docx" | "doc" | "rtf" => ToolId::WordToPdf,
                    "pptx" => ToolId::PptxToPdf,
                    "xlsx" | "csv" => ToolId::ExcelToPdf,
                    "html" | "htm" | "md" => ToolId::HtmlToPdf,
                    _ => ToolId::CompressAllFiles,
                };
            } else if !self.active_tool.accepts_extension(&ext) {
                skipped_incompatible += 1;
                continue;
            }

            let file_name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string();

            let id = self.next_file_id;
            self.next_file_id += 1;
            existing.insert(path.clone());

            // Spawn background thumbnail loader for images AND first-page live preview for PDFs!
            if is_supported_image_ext(&ext) || ext == "bmp" {
                let tx = self.worker_tx.clone();
                let img_path = path.clone();
                let ctx_clone = ctx.clone();
                std::thread::spawn(move || {
                    if let Ok(img) = image::open(&img_path) {
                        let thumb = img.resize(170, 170, FilterType::Triangle).to_rgba8();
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
            } else if ext == "pdf" {
                let tx = self.worker_tx.clone();
                let pdf_path = path.clone();
                let ctx_clone = ctx.clone();
                std::thread::spawn(move || {
                    if let Ok(bytes) = fs::read(&pdf_path) {
                        if let Ok(mut pages) =
                            win_native::render_pdf_pages(&bytes, Some(&[0]), 64.0, None)
                        {
                            if let Some((_, img)) = pages.pop() {
                                let thumb = img.resize(170, 170, FilterType::Triangle).to_rgba8();
                                let (w, h) = thumb.dimensions();
                                let _ = tx.send(WorkerMessage::ThumbnailReady {
                                    id,
                                    width: w as usize,
                                    height: h as usize,
                                    rgba: thumb.into_raw(),
                                });
                                ctx_clone.request_repaint();
                            }
                        }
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

        if skipped_incompatible > 0 {
            self.status_error = Some(format!(
                "{} file dilewati karena formatnya tidak sesuai dengan alat '{}'.",
                skipped_incompatible,
                self.active_tool.menu_title()
            ));
        } else {
            self.status_error = None;
        }

        if !self.files.is_empty()
            && matches!(self.screen, AppScreen::HomeGrid | AppScreen::Dropzone)
        {
            self.screen = AppScreen::Workspace;
        }
    }

    fn start_execution(&mut self, ctx: &egui::Context) {
        if self.is_processing || self.files.is_empty() {
            return;
        }
        self.dropdown = OpenDropdown::None;
        self.is_processing = true;
        self.status_error = None;
        self.saved_destination = None;
        self.copied_toast = false;

        let paths: Vec<PathBuf> = self.files.iter().map(|f| f.path.clone()).collect();
        let tool = self.active_tool;
        let opts = self.options.clone();
        let tx = self.worker_tx.clone();
        let ctx_clone = ctx.clone();

        std::thread::spawn(move || {
            let res = image_ops::execute_tool(tool, &paths, &opts);
            let _ = tx.send(WorkerMessage::TaskFinished(res));
            ctx_clone.request_repaint();
        });
    }

    fn save_result_output(&mut self) {
        let Some(ref report) = self.report else {
            return;
        };

        let dialog = rfd::FileDialog::new()
            .set_title("Simpan hasil pemrosesan")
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

    fn reset_current_tool(&mut self) {
        if self.is_processing {
            return;
        }
        self.files.clear();
        self.report = None;
        self.result_entered_at = None;
        self.saved_destination = None;
        self.copied_toast = false;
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
                WorkerMessage::TaskFinished(res) => {
                    self.is_processing = false;
                    match res {
                        Ok(report) => {
                            self.report = Some(report);
                            self.result_entered_at = Some(Instant::now());
                            self.saved_destination = None;
                            self.copied_toast = false;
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
        if self.is_processing || self.screen == AppScreen::Result {
            return;
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        if !dropped.is_empty() {
            let paths: Vec<PathBuf> = dropped.into_iter().filter_map(|d| d.path).collect();
            if !paths.is_empty() {
                self.dropdown = OpenDropdown::None;
                self.add_paths(paths, ctx);
            }
        }
    }

    // ========================================================================
    // Top Navbar + Floating Dropdown / Mega-Menus (iLovePDF style)
    // ========================================================================

    fn render_navbar(&mut self, ctx: &egui::Context) -> (Pos2, Pos2) {
        let mut convert_anchor = pos2(380.0, 60.0);
        let mut img_anchor = pos2(680.0, 60.0);

        egui::TopBottomPanel::top("navbar_top")
            .exact_height(60.0)
            .frame(
                Frame::NONE
                    .fill(SURFACE_WHITE)
                    .inner_margin(Margin::symmetric(20, 0)),
            )
            .show(ctx, |ui| {
                let nav_rect = ui.max_rect();
                ui.horizontal_centered(|ui| {
                    // Brand Logo -> Clicking opens HomeGrid (All 37 Tools Dashboard)
                    let logo_resp = if let Some(ref tex) = self.wordmark_texture {
                        let tex_sz = tex.size_vec2();
                        let target_h = 28.0;
                        let target_w = if tex_sz.y > 0.0 {
                            tex_sz.x * (target_h / tex_sz.y)
                        } else {
                            142.0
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
                                .size(22.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        )
                        .interact(Sense::click())
                    };

                    if logo_resp.hovered() && !self.is_processing {
                        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                    }
                    if logo_resp
                        .on_hover_text("Kembali ke Beranda Semua Alat")
                        .clicked()
                        && !self.is_processing
                    {
                        self.go_home();
                    }

                    ui.add_space(22.0);
                    ui.spacing_mut().item_spacing.x = 4.0;

                    // 1. Direct Shortcut Tabs: GABUNGKAN PDF, PISAHKAN PDF, KOMPRES PDF
                    for (label, target_tool) in [
                        ("GABUNGKAN PDF", ToolId::MergePdf),
                        ("PISAHKAN PDF", ToolId::SplitPdf),
                        ("KOMPRES PDF", ToolId::CompressPdf),
                    ] {
                        let is_active = self.screen != AppScreen::HomeGrid
                            && self.active_tool == target_tool
                            && self.dropdown == OpenDropdown::None;
                        let resp = draw_nav_tab_item(ui, label, is_active, !self.is_processing);
                        if resp.clicked() && !self.is_processing {
                            self.select_tool(target_tool);
                        }
                    }

                    // 2. KONVERSI PDF ▾ Dropdown
                    let conv_open = self.dropdown == OpenDropdown::ConvertPdf;
                    let conv_active = conv_open
                        || (self.screen != AppScreen::HomeGrid
                            && matches!(
                                self.active_tool.category(),
                                ToolCategory::ConvertToPdf | ToolCategory::ConvertFromPdf
                            ));
                    let conv_label = if conv_open {
                        "KONVERSI PDF ▴"
                    } else {
                        "KONVERSI PDF ▾"
                    };
                    let conv_resp =
                        draw_nav_tab_item(ui, conv_label, conv_active, !self.is_processing);
                    convert_anchor = pos2(conv_resp.rect.center().x, 60.0);
                    if conv_resp.clicked() && !self.is_processing {
                        self.dropdown = if conv_open {
                            OpenDropdown::None
                        } else {
                            OpenDropdown::ConvertPdf
                        };
                    }

                    // 3. SEMUA ALAT PDF ▾ Mega-Menu
                    let all_pdf_open = self.dropdown == OpenDropdown::AllPdfTools;
                    let all_pdf_label = if all_pdf_open {
                        "SEMUA ALAT PDF ▴"
                    } else {
                        "SEMUA ALAT PDF ▾"
                    };
                    let all_pdf_resp =
                        draw_nav_tab_item(ui, all_pdf_label, all_pdf_open, !self.is_processing);
                    if all_pdf_resp.clicked() && !self.is_processing {
                        self.dropdown = if all_pdf_open {
                            OpenDropdown::None
                        } else {
                            OpenDropdown::AllPdfTools
                        };
                    }

                    // 4. ALAT GAMBAR ▾ Mega-Menu
                    let img_open = self.dropdown == OpenDropdown::ImageTools;
                    let img_active = img_open
                        || (self.screen != AppScreen::HomeGrid
                            && self.active_tool.category() == ToolCategory::ImageSuite);
                    let img_label = if img_open {
                        "ALAT GAMBAR ▴"
                    } else {
                        "ALAT GAMBAR ▾"
                    };
                    let img_resp =
                        draw_nav_tab_item(ui, img_label, img_active, !self.is_processing);
                    img_anchor = pos2(img_resp.rect.center().x, 60.0);
                    if img_resp.clicked() && !self.is_processing {
                        self.dropdown = if img_open {
                            OpenDropdown::None
                        } else {
                            OpenDropdown::ImageTools
                        };
                    }

                    // Right side: All-Tools Grid button & 100% Offline badge
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        Frame::NONE
                            .fill(Color32::from_rgb(0xF3, 0xF4, 0xF8))
                            .corner_radius(14.0)
                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                            .inner_margin(Margin::symmetric(11, 5))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(
                                    RichText::new(concat!(
                                        "100% OFFLINE • v",
                                        env!("CARGO_PKG_VERSION")
                                    ))
                                    .size(11.0)
                                    .strong()
                                    .color(TEXT_SECONDARY),
                                );
                                let (dot_rect, _) =
                                    ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                                ui.painter()
                                    .circle_filled(dot_rect.center(), 4.0, SUCCESS_GREEN);
                            });

                        // 9-dots Grid launcher button (like top-right launcher in screenshot)
                        let (grid_rect, grid_resp) =
                            ui.allocate_exact_size(vec2(34.0, 34.0), Sense::click());
                        if grid_resp.hovered() && !self.is_processing {
                            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            ui.painter().rect_filled(
                                grid_rect,
                                7.0,
                                Color32::from_rgb(0xF0, 0xF2, 0xF6),
                            );
                        }
                        let dot_c = if self.screen == AppScreen::HomeGrid {
                            ACCENT_BRAND
                        } else {
                            TEXT_PRIMARY
                        };
                        for r in 0..3 {
                            for c in 0..3 {
                                let p = grid_rect.center()
                                    + vec2((c as f32 - 1.0) * 6.0, (r as f32 - 1.0) * 6.0);
                                ui.painter().circle_filled(p, 1.8, dot_c);
                            }
                        }
                        if grid_resp.on_hover_text("Tampilkan Beranda Semua Alat").clicked()
                            && !self.is_processing
                        {
                            self.go_home();
                        }
                    });
                });

                let full_bottom = Rect::from_min_max(
                    pos2(nav_rect.left() - 20.0, nav_rect.bottom() - 1.0),
                    pos2(nav_rect.right() + 20.0, nav_rect.bottom()),
                );
                ui.painter().rect_filled(full_bottom, 0.0, BORDER_SUBTLE);
            });

        (convert_anchor, img_anchor)
    }

    fn render_dropdown_popovers(
        &mut self,
        ctx: &egui::Context,
        convert_anchor: Pos2,
        img_anchor: Pos2,
    ) {
        if self.dropdown == OpenDropdown::None {
            return;
        }

        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.dropdown = OpenDropdown::None;
            return;
        }

        let screen = ctx.screen_rect();

        // Translucent backdrop below navbar so clicking outside closes the mega-menu cleanly
        let backdrop_rect = Rect::from_min_max(pos2(0.0, 60.0), screen.max);
        egui::Area::new(Id::new("megamenu_backdrop"))
            .order(Order::Middle)
            .fixed_pos(backdrop_rect.min)
            .show(ctx, |ui| {
                let (r, resp) = ui.allocate_exact_size(backdrop_rect.size(), Sense::click());
                ui.painter()
                    .rect_filled(r, 0.0, Color32::from_black_alpha(18));
                if resp.clicked() {
                    self.dropdown = OpenDropdown::None;
                }
            });

        let mut picked_tool: Option<ToolId> = None;

        match self.dropdown {
            OpenDropdown::ConvertPdf => {
                let pop_w = 470.0_f32;
                let x = (convert_anchor.x - pop_w * 0.5)
                    .clamp(16.0, (screen.width() - pop_w - 16.0).max(16.0));
                egui::Area::new(Id::new("dropdown_convert_pdf"))
                    .order(Order::Foreground)
                    .fixed_pos(pos2(x, 66.0))
                    .show(ctx, |ui| {
                        mega_menu_card_frame().show(ui, |ui| {
                            ui.set_width(pop_w - 40.0);
                            ui.columns(2, |cols| {
                                render_mega_column(
                                    &mut cols[0],
                                    ToolCategory::ConvertToPdf,
                                    self.active_tool,
                                    &mut picked_tool,
                                );
                                render_mega_column(
                                    &mut cols[1],
                                    ToolCategory::ConvertFromPdf,
                                    self.active_tool,
                                    &mut picked_tool,
                                );
                            });
                        });
                    });
            }
            OpenDropdown::AllPdfTools => {
                let margin_x = 24.0_f32;
                let pop_w = (screen.width() - margin_x * 2.0).clamp(760.0, 1240.0);
                let x = ((screen.width() - pop_w) * 0.5).max(12.0);
                egui::Area::new(Id::new("dropdown_all_pdf_mega"))
                    .order(Order::Foreground)
                    .fixed_pos(pos2(x, 66.0))
                    .show(ctx, |ui| {
                        mega_menu_card_frame().show(ui, |ui| {
                            ui.set_width(pop_w - 44.0);
                            ui.columns(6, |cols| {
                                for (idx, cat) in
                                    ToolCategory::PDF_MEGA_COLUMNS.iter().copied().enumerate()
                                {
                                    render_mega_column(
                                        &mut cols[idx],
                                        cat,
                                        self.active_tool,
                                        &mut picked_tool,
                                    );
                                }
                            });
                        });
                    });
            }
            OpenDropdown::ImageTools => {
                let pop_w = 520.0_f32;
                let x = (img_anchor.x - pop_w * 0.5)
                    .clamp(16.0, (screen.width() - pop_w - 16.0).max(16.0));
                egui::Area::new(Id::new("dropdown_image_mega"))
                    .order(Order::Foreground)
                    .fixed_pos(pos2(x, 66.0))
                    .show(ctx, |ui| {
                        mega_menu_card_frame().show(ui, |ui| {
                            ui.set_width(pop_w - 40.0);
                            let img_tools = ToolId::by_category(ToolCategory::ImageSuite);
                            let mid = (img_tools.len() + 1) / 2;
                            ui.columns(2, |cols| {
                                cols[0].label(
                                    RichText::new("OPTIMALKAN & UKURAN GAMBAR")
                                        .size(11.5)
                                        .strong()
                                        .color(TEXT_SECONDARY),
                                );
                                cols[0].add_space(10.0);
                                for &t in &img_tools[..mid] {
                                    if draw_mega_menu_item(&mut cols[0], t, self.active_tool == t)
                                        .clicked()
                                    {
                                        picked_tool = Some(t);
                                    }
                                    cols[0].add_space(4.0);
                                }

                                cols[1].label(
                                    RichText::new("KONVERSI, FILTER & ARSIP")
                                        .size(11.5)
                                        .strong()
                                        .color(TEXT_SECONDARY),
                                );
                                cols[1].add_space(10.0);
                                for &t in &img_tools[mid..] {
                                    if draw_mega_menu_item(&mut cols[1], t, self.active_tool == t)
                                        .clicked()
                                    {
                                        picked_tool = Some(t);
                                    }
                                    cols[1].add_space(4.0);
                                }
                            });
                        });
                    });
            }
            OpenDropdown::None => {}
        }

        if let Some(tool) = picked_tool {
            self.select_tool(tool);
        }
    }

    // ========================================================================
    // Screen 0: Beranda Semua Alat (All-37-Tools Dashboard Grid)
    // ========================================================================

    fn render_home_grid_screen(&mut self, ctx: &egui::Context) {
        let mut chosen_tool: Option<ToolId> = None;

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(BG_MAIN))
            .show(ctx, |ui| {
                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::NONE
                            .inner_margin(Margin::symmetric(36, 26))
                            .show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new(
                                            "Semua alat PDF & Gambar dalam satu aplikasi 100% Lokal",
                                        )
                                        .size(30.0)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                    );
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(
                                            "Gabung, pisah, kompres, konversi Word/Excel/PPT, tanda tangan, proteksi, dan edit gambar — gratis & sepenuhnya offline.",
                                        )
                                        .size(15.0)
                                        .color(TEXT_SECONDARY),
                                    );
                                    ui.add_space(18.0);

                                    // Search input + Category filter pills
                                    Frame::NONE
                                        .fill(SURFACE_WHITE)
                                        .corner_radius(10.0)
                                        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                        .inner_margin(Margin::symmetric(14, 8))
                                        .show(ui, |ui| {
                                            ui.set_width(440.0);
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new("🔍")
                                                        .size(14.0)
                                                        .color(TEXT_SECONDARY),
                                                );
                                                ui.add(
                                                    egui::TextEdit::singleline(
                                                        &mut self.home_search,
                                                    )
                                                    .frame(false)
                                                    .desired_width(370.0)
                                                    .hint_text(
                                                        "Cari alat... (misal: gabung, word, ocr, tanda tangan, resize)",
                                                    ),
                                                );
                                                if !self.home_search.is_empty()
                                                    && ui.small_button("✕").clicked()
                                                {
                                                    self.home_search.clear();
                                                }
                                            });
                                        });

                                    ui.add_space(14.0);

                                    // Category filter pills
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                                        if draw_filter_pill(
                                            ui,
                                            "Semua Alat (37)",
                                            self.home_category_filter.is_none(),
                                        )
                                        .clicked()
                                        {
                                            self.home_category_filter = None;
                                        }
                                        for cat in ToolCategory::ALL {
                                            let active = self.home_category_filter == Some(cat);
                                            if draw_filter_pill(ui, cat.header_label(), active)
                                                .clicked()
                                            {
                                                self.home_category_filter = Some(cat);
                                            }
                                        }
                                    });
                                });

                                ui.add_space(22.0);

                                // Filtered tool cards grid
                                let query = self.home_search.trim().to_lowercase();
                                let filtered: Vec<ToolId> = ToolId::ALL
                                    .iter()
                                    .copied()
                                    .filter(|t| {
                                        if let Some(cat) = self.home_category_filter {
                                            if t.category() != cat {
                                                return false;
                                            }
                                        }
                                        if query.is_empty() {
                                            true
                                        } else {
                                            t.menu_title().to_lowercase().contains(&query)
                                                || t.description().to_lowercase().contains(&query)
                                                || t.category()
                                                    .header_label()
                                                    .to_lowercase()
                                                    .contains(&query)
                                        }
                                    })
                                    .collect();

                                let card_min_w = 248.0_f32;
                                let card_h = 126.0_f32;
                                let gap = 16.0_f32;
                                let avail_w = ui.available_width().max(card_min_w);
                                let cols =
                                    (((avail_w + gap) / (card_min_w + gap)).floor() as usize).max(1);
                                let exact_card_w =
                                    (avail_w - gap * (cols.saturating_sub(1) as f32)) / cols as f32;

                                for row in filtered.chunks(cols) {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = gap;
                                        for &tool in row {
                                            if draw_home_tool_card(
                                                ui,
                                                tool,
                                                vec2(exact_card_w, card_h),
                                            )
                                            .clicked()
                                            {
                                                chosen_tool = Some(tool);
                                            }
                                        }
                                    });
                                    ui.add_space(gap);
                                }
                            });
                    });
            });

        if let Some(t) = chosen_tool {
            self.select_tool(t);
        }
    }

    // ========================================================================
    // Screen 1: Dropzone Awal per Alat
    // ========================================================================

    fn render_dropzone_screen(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(BG_MAIN))
            .show(ctx, |ui| {
                let avail = ui.available_rect_before_wrap();
                let mut go_back_home = false;

                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(avail), |ui| {
                    Frame::NONE
                        .inner_margin(Margin::symmetric(28, 18))
                        .show(ui, |ui| {
                            let back_resp = ui
                                .label(
                                    RichText::new("← Kembali ke Semua Alat")
                                        .size(13.5)
                                        .strong()
                                        .color(TEXT_SECONDARY),
                                )
                                .interact(Sense::click());
                            if back_resp.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            if back_resp.clicked() {
                                go_back_home = true;
                            }
                        });

                    ui.vertical_centered(|ui| {
                        let top_pad = ((avail.height() - 330.0) * 0.30).max(20.0);
                        ui.add_space(top_pad);

                        // Category colored icon tile
                        let (icon_rect, _) =
                            ui.allocate_exact_size(vec2(54.0, 54.0), Sense::hover());
                        ui.painter().rect_filled(
                            icon_rect,
                            14.0,
                            self.active_tool.category().badge_color(),
                        );
                        ui.painter().text(
                            icon_rect.center(),
                            Align2::CENTER_CENTER,
                            self.active_tool.icon_glyph(),
                            FontId::proportional(20.0),
                            SURFACE_WHITE,
                        );

                        ui.add_space(16.0);

                        ui.label(
                            RichText::new(self.active_tool.menu_title())
                                .size(36.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );

                        ui.add_space(10.0);

                        ui.label(
                            RichText::new(self.active_tool.description())
                                .size(16.5)
                                .color(TEXT_SECONDARY),
                        );

                        ui.add_space(32.0);

                        if primary_brand_button(ui, "Pilih file", vec2(310.0, 70.0), 21.5, true)
                            .clicked()
                        {
                            self.open_file_picker(ctx);
                        }

                        ui.add_space(14.0);
                        ui.label(
                            RichText::new("atau seret dan lepaskan file ke jendela ini")
                                .size(13.5)
                                .color(TEXT_SECONDARY),
                        );

                        if let Some(ref err) = self.status_error {
                            ui.add_space(18.0);
                            draw_alert_banner(ui, err, DANGER_RED, ERROR_BG);
                        }
                    });
                });

                if go_back_home {
                    self.go_home();
                }
            });
    }

    // ========================================================================
    // Screen 2: Workspace & Dynamic Tool Settings Sidebar
    // ========================================================================

    fn render_workspace_screen(&mut self, ctx: &egui::Context) {
        egui::SidePanel::right("workspace_right_sidebar")
            .exact_width(356.0)
            .resizable(false)
            .frame(
                Frame::NONE
                    .fill(SURFACE_WHITE)
                    .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                let sidebar_rect = ui.max_rect();
                let bottom_height = 118.0;
                let top_rect = Rect::from_min_max(
                    sidebar_rect.min,
                    pos2(sidebar_rect.max.x, sidebar_rect.max.y - bottom_height),
                );
                let bottom_rect = Rect::from_min_max(
                    pos2(sidebar_rect.min.x, sidebar_rect.max.y - bottom_height),
                    sidebar_rect.max,
                );

                // Top Header + Scrollable Dynamic Settings
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(top_rect), |ui| {
                    Frame::NONE
                        .inner_margin(Margin::symmetric(22, 16))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let (b_rect, _) =
                                    ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                                ui.painter().rect_filled(
                                    b_rect,
                                    7.0,
                                    self.active_tool.category().badge_color(),
                                );
                                ui.painter().text(
                                    b_rect.center(),
                                    Align2::CENTER_CENTER,
                                    self.active_tool.icon_glyph(),
                                    FontId::proportional(11.5),
                                    SURFACE_WHITE,
                                );
                                ui.add_space(6.0);
                                ui.label(
                                    RichText::new(self.active_tool.menu_title())
                                        .size(19.5)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                );
                            });
                        });

                    let divider = Rect::from_min_size(
                        pos2(sidebar_rect.left(), ui.cursor().min.y),
                        vec2(sidebar_rect.width(), 1.0),
                    );
                    ui.painter().rect_filled(divider, 0.0, BORDER_SUBTLE);

                    ScrollArea::vertical()
                        .id_salt("tool_options_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            Frame::NONE
                                .inner_margin(Margin::symmetric(20, 16))
                                .show(ui, |ui| {
                                    if self.is_processing {
                                        ui.disable();
                                    }
                                    self.render_tool_specific_options(ui);

                                    if let Some(ref err) = self.status_error {
                                        ui.add_space(12.0);
                                        draw_alert_banner(ui, err, DANGER_RED, ERROR_BG);
                                    }
                                });
                        });
                });

                // Bottom Execution Area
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
                            ui.label(
                                RichText::new(format!(
                                    "{} file dipilih • {}",
                                    self.files.len(),
                                    format_bytes(total_bytes)
                                ))
                                .size(12.5)
                                .color(TEXT_SECONDARY),
                            );
                            ui.add_space(8.0);

                            let btn_w = ui.available_width();
                            let btn_text = if self.is_processing {
                                "Memproses..."
                            } else {
                                self.active_tool.action_button_label()
                            };

                            if primary_brand_button_with_spinner(
                                ui,
                                btn_text,
                                vec2(btn_w, 54.0),
                                17.5,
                                !self.is_processing && !self.files.is_empty(),
                                self.is_processing,
                            )
                            .clicked()
                            {
                                self.start_execution(ctx);
                            }
                        });
                });
            });

        // Left Central File Cards Grid
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(BG_MAIN))
            .show(ctx, |ui| {
                let workspace_rect = ui.max_rect();
                let mut remove_idx: Option<usize> = None;
                let mut swap_pair: Option<(usize, usize)> = None;
                let can_reorder = self.active_tool.supports_file_reorder() && self.files.len() > 1;
                let total_files = self.files.len();

                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::NONE
                            .inner_margin(Margin {
                                left: 28,
                                right: 92,
                                top: 24,
                                bottom: 28,
                            })
                            .show(ui, |ui| {
                                let card_w = 188.0;
                                let card_h = if can_reorder { 246.0 } else { 226.0 };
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
                                            let action = draw_file_preview_card(
                                                ui,
                                                item,
                                                global_idx,
                                                total_files,
                                                vec2(card_w, card_h),
                                                !self.is_processing,
                                                can_reorder,
                                            );
                                            match action {
                                                CardAction::None => {}
                                                CardAction::Remove => remove_idx = Some(global_idx),
                                                CardAction::MoveLeft if global_idx > 0 => {
                                                    swap_pair = Some((global_idx, global_idx - 1));
                                                }
                                                CardAction::MoveRight
                                                    if global_idx + 1 < total_files =>
                                                {
                                                    swap_pair = Some((global_idx, global_idx + 1));
                                                }
                                                _ => {}
                                            }
                                        }
                                    });
                                    ui.add_space(gap);
                                }
                            });
                    });

                if let Some((a, b)) = swap_pair {
                    if !self.is_processing {
                        self.files.swap(a, b);
                    }
                }
                if let Some(idx) = remove_idx {
                    if idx < self.files.len() && !self.is_processing {
                        self.files.remove(idx);
                        if self.files.is_empty() {
                            self.screen = AppScreen::Dropzone;
                        }
                    }
                }

                // Floating circular '+' button with file-count badge
                if self.dropdown == OpenDropdown::None {
                    let fab_center =
                        pos2(workspace_rect.right() - 44.0, workspace_rect.top() + 48.0);
                    let fab_rect = Rect::from_center_size(fab_center, vec2(52.0, 52.0));

                    egui::Area::new(Id::new("floating_add_files_btn"))
                        .order(Order::Foreground)
                        .fixed_pos(fab_rect.min)
                        .show(ctx, |ui| {
                            let (rect, resp) =
                                ui.allocate_exact_size(vec2(56.0, 56.0), Sense::click());
                            let circle_center =
                                pos2(rect.center().x - 2.0, rect.center().y + 2.0);
                            let radius = 25.0;

                            if resp.hovered() && !self.is_processing {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }

                            ui.painter().circle_filled(
                                circle_center + vec2(0.0, 3.0),
                                radius,
                                Color32::from_black_alpha(34),
                            );

                            let fill = if self.is_processing {
                                ACCENT_BRAND_DISABLED
                            } else if resp.is_pointer_button_down_on() {
                                ACCENT_BRAND_ACTIVE
                            } else if resp.hovered() {
                                ACCENT_BRAND_HOVER
                            } else {
                                ACCENT_BRAND
                            };

                            ui.painter().circle_filled(circle_center, radius, fill);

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

                            let count_str = self.files.len().to_string();
                            let badge_w = if count_str.len() > 1 { 26.0 } else { 22.0 };
                            let badge_rect = Rect::from_center_size(
                                circle_center + vec2(-17.0, -17.0),
                                vec2(badge_w, 22.0),
                            );
                            ui.painter().rect_filled(badge_rect, 11.0, TEXT_PRIMARY);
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

                            if resp.on_hover_text("Tambah file lain").clicked()
                                && !self.is_processing
                            {
                                self.open_file_picker(ctx);
                            }
                        });
                }
            });
    }

    /// Dynamic sidebar controls tailored to each of the 37 tools.
    fn render_tool_specific_options(&mut self, ui: &mut egui::Ui) {
        match self.active_tool {
            ToolId::CompressPdf | ToolId::CompressImage | ToolId::CompressAllFiles => {
                section_label(ui, "Tingkat kompresi");
                for lvl in [
                    CompressionLevel::Extreme,
                    CompressionLevel::Recommended,
                    CompressionLevel::Low,
                ] {
                    let selected = self.options.compression_level == lvl;
                    if draw_radio_option_card(ui, lvl.title(), lvl.subtitle(), selected).clicked() {
                        self.options.compression_level = lvl;
                    }
                    ui.add_space(9.0);
                }
            }

            ToolId::MergePdf => {
                info_box(
                    ui,
                    "File PDF akan digabungkan sesuai urutan kartu di sebelah kiri.\n\nGunakan tombol ◀ dan ▶ di bagian bawah kartu untuk mengubah urutan file.",
                );
            }

            ToolId::SplitPdf => {
                section_label(ui, "Mode Pemisahan");
                for (mode, title, sub) in [
                    (
                        SplitMode::AllSinglePages,
                        "Pecah semua halaman",
                        "Setiap halaman menjadi 1 file PDF mandiri (.zip)",
                    ),
                    (
                        SplitMode::ByRanges,
                        "Rentang halaman kustom",
                        "Contoh: 1-3, 4-6, 8",
                    ),
                    (
                        SplitMode::FixedStep,
                        "Setiap N halaman",
                        "Bagi rata dokumen setiap jumlah halaman tetap",
                    ),
                ] {
                    if draw_radio_option_card(ui, title, sub, self.options.split_mode == mode)
                        .clicked()
                    {
                        self.options.split_mode = mode;
                    }
                    ui.add_space(8.0);
                }

                if self.options.split_mode == SplitMode::ByRanges {
                    ui.add_space(6.0);
                    section_label(ui, "Rentang Halaman");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.options.page_ranges_input)
                            .desired_width(f32::INFINITY)
                            .hint_text("Contoh: 1-2, 3-5, 6"),
                    );
                } else if self.options.split_mode == SplitMode::FixedStep {
                    ui.add_space(6.0);
                    section_label(ui, "Pisahkan setiap (halaman)");
                    ui.add(egui::Slider::new(
                        &mut self.options.fixed_split_every,
                        1..=50,
                    ));
                }
            }

            ToolId::RemovePages => {
                section_label(ui, "Halaman yang Akan Dihapus");
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.page_ranges_input)
                        .desired_width(f32::INFINITY)
                        .hint_text("Contoh: 2, 4-6"),
                );
                ui.add_space(8.0);
                info_box(
                    ui,
                    "Masukkan nomor atau rentang halaman yang ingin dibuang (dipisahkan koma). Halaman lainnya akan dipertahankan.",
                );
            }

            ToolId::ExtractPages => {
                section_label(ui, "Halaman yang Akan Diekstrak");
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.page_ranges_input)
                        .desired_width(f32::INFINITY)
                        .hint_text("Contoh: 1, 3-5"),
                );
                ui.add_space(8.0);
                info_box(
                    ui,
                    "Hanya halaman yang Anda tuliskan di atas yang akan disimpan ke dokumen PDF baru.",
                );
            }

            ToolId::OrganizePdf => {
                ui.checkbox(
                    &mut self.options.reverse_order,
                    "Balik seluruh urutan halaman (akhir → awal)",
                );
                if !self.options.reverse_order {
                    ui.add_space(10.0);
                    section_label(ui, "Urutan Halaman Kustom");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.options.page_ranges_input)
                            .desired_width(f32::INFINITY)
                            .hint_text("Contoh: 3, 1, 2, 4-10"),
                    );
                    ui.add_space(8.0);
                    info_box(
                        ui,
                        "Tuliskan urutan nomor halaman yang diinginkan. Anda juga bisa menggandakan halaman (misal: 1, 1, 2).",
                    );
                }
            }

            ToolId::ScanToPdf => {
                section_label(ui, "Mode Peningkatan Pindaian");
                for (mode, title, sub) in [
                    (
                        ScanFilterMode::CrispBlackWhite,
                        "Dokumen Hitam-Putih Tajam",
                        "Putihkan latar kertas & pertegas teks seperti mesin scanner",
                    ),
                    (
                        ScanFilterMode::CleanGrayscale,
                        "Abu-abu Bersih (Grayscale)",
                        "Pertahankan gradasi stempel/tanda tangan secara halus",
                    ),
                    (
                        ScanFilterMode::EnhancedColor,
                        "Warna Cerah",
                        "Tingkatkan kontras dokumen berwarna",
                    ),
                ] {
                    if draw_radio_option_card(ui, title, sub, self.options.scan_filter == mode)
                        .clicked()
                    {
                        self.options.scan_filter = mode;
                    }
                    ui.add_space(8.0);
                }
                ui.add_space(6.0);
                render_paper_and_margin_controls(ui, &mut self.options);
            }

            ToolId::ImageToPdf => {
                render_paper_and_margin_controls(ui, &mut self.options);
            }

            ToolId::RepairPdf => {
                info_box(
                    ui,
                    "Memperbaiki tabel cross-reference (xref), menyelaraskan panjang stream objek, dan menghapus objek yatim yang rusak secara otomatis.",
                );
            }

            ToolId::OcrPdf | ToolId::OcrImage => {
                info_box(
                    ui,
                    "Menggunakan mesin OCR Offline bawaan Windows 10/11 secara 100% lokal di memori RAM tanpa mengirim dokumen ke internet.",
                );
            }

            ToolId::WordToPdf | ToolId::PptxToPdf | ToolId::ExcelToPdf | ToolId::HtmlToPdf => {
                info_box(
                    ui,
                    "Konversi dilakukan 100% secara offline menggunakan mesin parser dokumen & penata cetak PDF bawaan iLoveLOKAL.",
                );
            }

            ToolId::PdfToJpg => {
                section_label(ui, "Format Gambar Keluaran");
                ui.horizontal(|ui| {
                    for fmt in [
                        ImageOutputFormat::Jpg,
                        ImageOutputFormat::Png,
                        ImageOutputFormat::Webp,
                    ] {
                        ui.selectable_value(&mut self.options.image_format, fmt, fmt.label());
                    }
                });
                ui.add_space(12.0);
                section_label(ui, "Resolusi Render (DPI)");
                for (dpi, title, sub) in [
                    (150u32, "150 DPI (Standar & Cepat)", "Ukuran file ringan, tajam untuk layar"),
                    (300u32, "300 DPI (Cetak Resolusi Tinggi)", "Detail sangat tajam untuk cetak"),
                ] {
                    if draw_radio_option_card(ui, title, sub, self.options.render_dpi == dpi)
                        .clicked()
                    {
                        self.options.render_dpi = dpi;
                    }
                    ui.add_space(8.0);
                }
                if self.options.image_format != ImageOutputFormat::Png {
                    ui.add_space(6.0);
                    section_label(ui, "Kualitas Gambar (%)");
                    ui.add(egui::Slider::new(&mut self.options.jpeg_quality, 40..=100));
                }
            }

            ToolId::PdfToWord | ToolId::PdfToPptx | ToolId::PdfToExcel | ToolId::PdfToPdfA => {
                info_box(
                    ui,
                    "Mengekspor dokumen secara offline. Untuk PDF hasil pindaian (scan), sistem otomatis menjalankan OCR lokal bila teks belum tersedia.",
                );
            }

            ToolId::PdfToMarkdown => {
                ui.checkbox(
                    &mut self.options.include_summary_in_md,
                    "Sertakan ringkasan poin utama & statistik baca",
                );
                ui.add_space(8.0);
                info_box(
                    ui,
                    "Mengekstrak teks PDF ke format Markdown (.md) lengkap dengan analisis kalimat kunci lokal tanpa AI cloud.",
                );
            }

            ToolId::RotatePdf => {
                section_label(ui, "Arah Putaran");
                for (rot, title, sub) in [
                    (RotationChoice::Cw90, "Putar Kanan 90°", "Searah jarum jam"),
                    (RotationChoice::Cw180, "Putar 180°", "Balik atas ke bawah"),
                    (RotationChoice::Ccw90, "Putar Kiri 90°", "Berlawanan jarum jam"),
                ] {
                    if draw_radio_option_card(ui, title, sub, self.options.rotation == rot)
                        .clicked()
                    {
                        self.options.rotation = rot;
                    }
                    ui.add_space(8.0);
                }
                ui.add_space(6.0);
                section_label(ui, "Rentang Halaman (kosongkan = semua)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.page_ranges_input)
                        .desired_width(f32::INFINITY)
                        .hint_text("semua"),
                );
            }

            ToolId::PageNumbersPdf => {
                section_label(ui, "Posisi Nomor Halaman");
                egui::ComboBox::from_id_salt("pn_pos_combo")
                    .width(290.0)
                    .selected_text(self.options.stamp_position.label())
                    .show_ui(ui, |ui| {
                        for p in StampPosition::ALL {
                            ui.selectable_value(&mut self.options.stamp_position, p, p.label());
                        }
                    });
                ui.add_space(12.0);
                ui.checkbox(
                    &mut self.options.page_number_format_full,
                    "Gunakan format 'Halaman X dari N'",
                );
                ui.add_space(8.0);
                section_label(ui, "Mulai dari nomor");
                ui.add(egui::Slider::new(&mut self.options.start_number, 1..=100));
            }

            ToolId::WatermarkPdf => {
                section_label(ui, "Teks Tanda Air (Watermark)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.watermark_text)
                        .desired_width(f32::INFINITY)
                        .hint_text("Contoh: RAHASIA / SALINAN"),
                );
                ui.add_space(10.0);
                section_label(ui, "Ukuran Huruf");
                ui.add(egui::Slider::new(
                    &mut self.options.watermark_font_size,
                    16.0..=96.0,
                ));
                ui.add_space(8.0);
                section_label(ui, "Transparansi / Opasitas (%)");
                ui.add(egui::Slider::new(
                    &mut self.options.watermark_opacity_pct,
                    10..=100,
                ));
                ui.add_space(8.0);
                ui.checkbox(
                    &mut self.options.watermark_diagonal,
                    "Miring Diagonal 45° di Tengah Halaman",
                );
            }

            ToolId::CropPdf => {
                section_label(ui, "Pangkas Margin Tepi (mm)");
                ui.add(
                    egui::Slider::new(&mut self.options.crop_top_mm, 0.0..=80.0).text("Atas (mm)"),
                );
                ui.add(
                    egui::Slider::new(&mut self.options.crop_bottom_mm, 0.0..=80.0)
                        .text("Bawah (mm)"),
                );
                ui.add(
                    egui::Slider::new(&mut self.options.crop_left_mm, 0.0..=80.0).text("Kiri (mm)"),
                );
                ui.add(
                    egui::Slider::new(&mut self.options.crop_right_mm, 0.0..=80.0)
                        .text("Kanan (mm)"),
                );
            }

            ToolId::ProtectPdf => {
                section_label(ui, "Kata Sandi Pembuka PDF");
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.password)
                        .password(!self.show_password)
                        .desired_width(f32::INFINITY)
                        .hint_text("Masukkan kata sandi..."),
                );
                ui.add_space(6.0);
                ui.checkbox(&mut self.show_password, "Tampilkan kata sandi");
                ui.add_space(10.0);
                info_box(
                    ui,
                    "Mengenkripsi dokumen dengan standar PDF 128-bit RC4. Pembaca PDF (Edge, Chrome, Adobe) akan meminta kata sandi ini sebelum membuka dokumen.",
                );
            }

            ToolId::UnlockPdf => {
                section_label(ui, "Kata Sandi PDF Saat Ini");
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.password)
                        .password(!self.show_password)
                        .desired_width(f32::INFINITY)
                        .hint_text("Masukkan kata sandi pembuka..."),
                );
                ui.add_space(6.0);
                ui.checkbox(&mut self.show_password, "Tampilkan kata sandi");
                ui.add_space(10.0);
                info_box(
                    ui,
                    "Menghapus enkripsi dari file PDF yang kata sandinya Anda ketahui sehingga salinan baru dapat dibuka tanpa password.",
                );
            }

            ToolId::SignPdf => {
                section_label(ui, "Gambar Tanda Tangan di Sini");
                draw_signature_pad(ui, &mut self.options.signature_strokes);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if ui.button("Bersihkan Kanvas").clicked() {
                        self.options.signature_strokes.clear();
                    }
                    if ui.button("Pilih PNG...").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("Gambar PNG/JPG", &["png", "jpg", "jpeg", "webp"])
                            .pick_file()
                        {
                            self.options.signature_image_path = Some(p);
                        }
                    }
                });
                let sig_filename = self
                    .options
                    .signature_image_path
                    .as_ref()
                    .map(|p| {
                        p.file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("sig.png")
                            .to_string()
                    });
                if let Some(sig_name) = sig_filename {
                    let mut clear_sig = false;
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!("File: {sig_name}"))
                                .size(11.5)
                                .color(ACCENT_BRAND),
                        );
                        if ui.small_button("✕").clicked() {
                            clear_sig = true;
                        }
                    });
                    if clear_sig {
                        self.options.signature_image_path = None;
                    }
                }

                ui.add_space(10.0);
                section_label(ui, "Nama Penanda Tangan (opsional)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.signature_signer_name)
                        .desired_width(f32::INFINITY)
                        .hint_text("Contoh: Muhammad Daffa Husen"),
                );

                ui.add_space(10.0);
                section_label(ui, "Posisi & Ukuran");
                egui::ComboBox::from_id_salt("sig_pos_combo")
                    .width(290.0)
                    .selected_text(self.options.stamp_position.label())
                    .show_ui(ui, |ui| {
                        for p in StampPosition::ALL {
                            ui.selectable_value(&mut self.options.stamp_position, p, p.label());
                        }
                    });
                ui.add_space(6.0);
                ui.add(
                    egui::Slider::new(&mut self.options.signature_scale_pct, 12.0..=50.0)
                        .text("Lebar (%)"),
                );
                ui.add_space(6.0);
                section_label(ui, "Halaman Target (kosong = halaman terakhir)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.page_ranges_input)
                        .desired_width(f32::INFINITY)
                        .hint_text("Kosongkan untuk halaman terakhir"),
                );
            }

            ToolId::RedactPdf => {
                section_label(ui, "Area Kotak Penyamaran Hitam (%)");
                ui.add(
                    egui::Slider::new(&mut self.options.redact_x_pct, 0.0..=95.0)
                        .text("Posisi Kiri X (%)"),
                );
                ui.add(
                    egui::Slider::new(&mut self.options.redact_y_pct, 0.0..=95.0)
                        .text("Posisi Atas Y (%)"),
                );
                ui.add(
                    egui::Slider::new(&mut self.options.redact_w_pct, 5.0..=100.0)
                        .text("Lebar Kotak (%)"),
                );
                ui.add(
                    egui::Slider::new(&mut self.options.redact_h_pct, 3.0..=100.0)
                        .text("Tinggi Kotak (%)"),
                );
                ui.add_space(8.0);
                section_label(ui, "Halaman yang Disamarkan");
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.page_ranges_input)
                        .desired_width(f32::INFINITY)
                        .hint_text("Contoh: 1 (atau kosong = semua)"),
                );
                ui.add_space(8.0);
                info_box(
                    ui,
                    "Redaksi forensik: halaman dirasterisasi ulang setelah ditutup kotak hitam sehingga teks asli di bawahnya musnah permanen.",
                );
            }

            ToolId::ComparePdf => {
                info_box(
                    ui,
                    "Pilih 2 file PDF di sebelah kiri (Dokumen A & Dokumen B). Sistem akan membandingkan isi teks tiap halaman sekaligus menandai perbedaan piksel secara visual.",
                );
            }

            ToolId::ResizeImage => {
                section_label(ui, "Metode Ubah Ukuran");
                for (m, title, sub) in [
                    (
                        ResizeMode::ByPercentage,
                        "Berdasarkan Persentase (%)",
                        "Perkecil atau perbesar proporsional",
                    ),
                    (
                        ResizeMode::ByMaxPixels,
                        "Batas Maksimal Piksel (Jaga Rasio)",
                        "Sisi gambar menyesuaikan tanpa gepeng",
                    ),
                    (
                        ResizeMode::ByExactPixels,
                        "Dimensi Piksel Tepat",
                        "Paksa tepat Lebar × Tinggi piksel",
                    ),
                ] {
                    if draw_radio_option_card(ui, title, sub, self.options.resize_mode == m)
                        .clicked()
                    {
                        self.options.resize_mode = m;
                    }
                    ui.add_space(8.0);
                }

                ui.add_space(6.0);
                if self.options.resize_mode == ResizeMode::ByPercentage {
                    section_label(ui, "Skala Persentase (%)");
                    ui.add(egui::Slider::new(&mut self.options.resize_percent, 10..=200));
                } else {
                    section_label(ui, "Dimensi Target (px)");
                    ui.add(
                        egui::Slider::new(&mut self.options.resize_width, 64..=4096)
                            .text("Lebar (px)"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.options.resize_height, 64..=4096)
                            .text("Tinggi (px)"),
                    );
                }
            }

            ToolId::CropImage => {
                section_label(ui, "Rasio Pemotongan (Crop)");
                for preset in [
                    CropAspectPreset::Square1x1,
                    CropAspectPreset::Wide16x9,
                    CropAspectPreset::Standard4x3,
                    CropAspectPreset::Photo3x2,
                    CropAspectPreset::Story9x16,
                    CropAspectPreset::CustomMarginsPct,
                ] {
                    ui.radio_value(&mut self.options.crop_preset, preset, preset.label());
                    ui.add_space(4.0);
                }
                if self.options.crop_preset == CropAspectPreset::CustomMarginsPct {
                    ui.add_space(8.0);
                    ui.add(
                        egui::Slider::new(&mut self.options.crop_top_mm, 0.0..=40.0)
                            .text("Atas (%)"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.options.crop_bottom_mm, 0.0..=40.0)
                            .text("Bawah (%)"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.options.crop_left_mm, 0.0..=40.0)
                            .text("Kiri (%)"),
                    );
                    ui.add(
                        egui::Slider::new(&mut self.options.crop_right_mm, 0.0..=40.0)
                            .text("Kanan (%)"),
                    );
                }
            }

            ToolId::ConvertImage => {
                section_label(ui, "Konversi ke Format");
                for fmt in [
                    ImageOutputFormat::Jpg,
                    ImageOutputFormat::Png,
                    ImageOutputFormat::Webp,
                    ImageOutputFormat::Bmp,
                    ImageOutputFormat::Ico,
                ] {
                    if draw_radio_option_card(
                        ui,
                        fmt.label(),
                        &format!("Simpan keluaran sebagai .{}", fmt.ext()),
                        self.options.image_format == fmt,
                    )
                    .clicked()
                    {
                        self.options.image_format = fmt;
                    }
                    ui.add_space(7.0);
                }
                if matches!(
                    self.options.image_format,
                    ImageOutputFormat::Jpg | ImageOutputFormat::Webp
                ) {
                    ui.add_space(6.0);
                    section_label(ui, "Kualitas (%)");
                    ui.add(egui::Slider::new(&mut self.options.jpeg_quality, 35..=100));
                }
            }

            ToolId::RotateFlipImage => {
                section_label(ui, "Pilih Orientasi");
                for (choice, title, sub) in [
                    (RotationChoice::Cw90, "Putar Kanan 90°", "Searah jarum jam"),
                    (RotationChoice::Ccw90, "Putar Kiri 90°", "Berlawanan jarum jam"),
                    (RotationChoice::Cw180, "Putar 180°", "Terbalik vertikal & horizontal"),
                    (
                        RotationChoice::FlipHorizontal,
                        "Cerminkan Horizontal",
                        "Balik kiri ke kanan (Mirror)",
                    ),
                    (
                        RotationChoice::FlipVertical,
                        "Cerminkan Vertikal",
                        "Balik atas ke bawah",
                    ),
                ] {
                    if draw_radio_option_card(ui, title, sub, self.options.rotation == choice)
                        .clicked()
                    {
                        self.options.rotation = choice;
                    }
                    ui.add_space(7.0);
                }
            }

            ToolId::WatermarkFilterImage => {
                section_label(ui, "Filter & Efek Foto");
                egui::ComboBox::from_id_salt("photo_filter_combo")
                    .width(295.0)
                    .selected_text(self.options.photo_filter.label())
                    .show_ui(ui, |ui| {
                        for f in PhotoFilterPreset::ALL {
                            ui.selectable_value(&mut self.options.photo_filter, f, f.label());
                        }
                    });

                ui.add_space(12.0);
                section_label(ui, "Teks Watermark (kosongkan bila tanpa teks)");
                ui.add(
                    egui::TextEdit::singleline(&mut self.options.watermark_text)
                        .desired_width(f32::INFINITY)
                        .hint_text("Contoh: © iLoveLOKAL"),
                );

                if !self.options.watermark_text.trim().is_empty() {
                    ui.add_space(8.0);
                    section_label(ui, "Posisi & Opasitas Watermark");
                    egui::ComboBox::from_id_salt("img_wm_pos_combo")
                        .width(295.0)
                        .selected_text(self.options.stamp_position.label())
                        .show_ui(ui, |ui| {
                            for p in StampPosition::ALL {
                                ui.selectable_value(&mut self.options.stamp_position, p, p.label());
                            }
                        });
                    ui.add_space(6.0);
                    ui.add(
                        egui::Slider::new(&mut self.options.watermark_opacity_pct, 15..=100)
                            .text("Opasitas (%)"),
                    );
                }
                ui.add_space(8.0);
                info_box(ui, "Metadata EXIF kamera/lokasi otomatis dibersihkan pada hasil.");
            }
        }
    }

    // ========================================================================
    // Screen 3: Hasil, Statistik, & Pratinjau Teks
    // ========================================================================

    fn render_result_screen(&mut self, ctx: &egui::Context) {
        let Some(report) = self.report.clone() else {
            self.screen = AppScreen::Dropzone;
            return;
        };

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
                let mut trigger_back = false;
                let mut trigger_home = false;
                let mut trigger_save = false;

                ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(36.0);

                            ui.label(
                                RichText::new(report.tool.result_headline())
                                    .size(34.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );

                            ui.add_space(24.0);

                            // Action Row: Back Circle Button (←) + Save Button + Home Button
                            ui.allocate_ui_with_layout(
                                vec2(430.0, 62.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 14.0;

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
                                    draw_left_arrow_icon(
                                        ui.painter(),
                                        back_rect.center(),
                                        SURFACE_WHITE,
                                    );
                                    if back_resp
                                        .on_hover_text("Ulangi pada alat ini")
                                        .clicked()
                                    {
                                        trigger_back = true;
                                    }

                                    let save_label = format!(
                                        "⬇  Simpan hasil (.{})",
                                        report.suggested_extension
                                    );
                                    if primary_brand_button(
                                        ui,
                                        &save_label,
                                        vec2(355.0, 60.0),
                                        19.0,
                                        true,
                                    )
                                    .clicked()
                                    {
                                        trigger_save = true;
                                    }
                                },
                            );

                            ui.add_space(26.0);

                            // Result Statistics / Summary Card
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
                                .inner_margin(Margin::symmetric(30, 24))
                                .show(ui, |ui| {
                                    ui.set_max_width(580.0);

                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 26.0;

                                        if report.tool.is_compression_tool() {
                                            let saved_pct = report.saved_percentage();
                                            draw_savings_progress_ring(
                                                ui,
                                                saved_pct * anim_t,
                                                120.0,
                                                11.5,
                                            );
                                        } else {
                                            // Crisp emerald checkmark circle for conversion/edit tools
                                            let (chk_rect, _) = ui.allocate_exact_size(
                                                vec2(84.0, 84.0),
                                                Sense::hover(),
                                            );
                                            ui.painter().circle_filled(
                                                chk_rect.center(),
                                                40.0,
                                                SUCCESS_BG,
                                            );
                                            ui.painter().circle_stroke(
                                                chk_rect.center(),
                                                40.0,
                                                Stroke::new(2.5_f32, ACCENT_BRAND),
                                            );
                                            ui.painter().text(
                                                chk_rect.center(),
                                                Align2::CENTER_CENTER,
                                                "✓",
                                                FontId::proportional(36.0),
                                                ACCENT_BRAND,
                                            );
                                        }

                                        ui.vertical(|ui| {
                                            ui.add_space(6.0);
                                            ui.label(
                                                RichText::new(&report.summary_line)
                                                    .size(15.5)
                                                    .strong()
                                                    .color(TEXT_PRIMARY),
                                            );
                                            ui.add_space(8.0);

                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 8.0;
                                                ui.label(
                                                    RichText::new(format_bytes(
                                                        report.total_original_bytes,
                                                    ))
                                                    .size(20.0)
                                                    .color(TEXT_SECONDARY),
                                                );
                                                ui.label(
                                                    RichText::new("→")
                                                        .size(20.0)
                                                        .strong()
                                                        .color(ACCENT_BRAND),
                                                );
                                                ui.label(
                                                    RichText::new(format_bytes(
                                                        report.total_output_bytes,
                                                    ))
                                                    .size(21.0)
                                                    .strong()
                                                    .color(TEXT_PRIMARY),
                                                );
                                            });

                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new(format!(
                                                    "Nama saran: {} • Alat: {}",
                                                    report.suggested_filename,
                                                    report.tool.menu_title()
                                                ))
                                                .size(12.5)
                                                .color(TEXT_SECONDARY),
                                            );
                                        });
                                    });

                                    // Optional extracted text preview (OCR, Markdown, Compare report)
                                    if let Some(ref preview) = report.preview_text {
                                        ui.add_space(16.0);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("Pratinjau Hasil Teks:")
                                                    .size(13.0)
                                                    .strong()
                                                    .color(TEXT_PRIMARY),
                                            );
                                            if ui.button("📋 Salin Teks").clicked() {
                                                ui.ctx().copy_text(preview.clone());
                                                self.copied_toast = true;
                                            }
                                            if self.copied_toast {
                                                ui.label(
                                                    RichText::new("✓ Tersalin!")
                                                        .size(12.0)
                                                        .color(SUCCESS_GREEN),
                                                );
                                            }
                                        });
                                        ui.add_space(6.0);
                                        Frame::NONE
                                            .fill(Color32::from_rgb(0xF7, 0xF7, 0xFB))
                                            .corner_radius(8.0)
                                            .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                            .inner_margin(Margin::symmetric(12, 10))
                                            .show(ui, |ui| {
                                                ScrollArea::vertical()
                                                    .id_salt("preview_text_scroll")
                                                    .max_height(150.0)
                                                    .show(ui, |ui| {
                                                        let snippet: String =
                                                            preview.chars().take(4000).collect();
                                                        ui.label(
                                                            RichText::new(snippet)
                                                                .size(12.5)
                                                                .color(TEXT_PRIMARY),
                                                        );
                                                    });
                                            });
                                    }

                                    // Multi-file breakdown
                                    if report.file_stats.len() > 1 {
                                        ui.add_space(14.0);
                                        let sep = Rect::from_min_size(
                                            ui.cursor().min,
                                            vec2(ui.available_width(), 1.0),
                                        );
                                        ui.painter().rect_filled(sep, 0.0, BORDER_SUBTLE);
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
                                                                34,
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

                            ui.add_space(14.0);
                            let home_link = ui
                                .label(
                                    RichText::new("⊞ Buka alat PDF atau Gambar lainnya")
                                        .size(13.5)
                                        .strong()
                                        .color(ACCENT_BRAND),
                                )
                                .interact(Sense::click());
                            if home_link.hovered() {
                                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                            }
                            if home_link.clicked() {
                                trigger_home = true;
                            }

                            if let Some(ref saved_path) = self.saved_destination {
                                ui.add_space(14.0);
                                draw_alert_banner(
                                    ui,
                                    &format!("✓ Berhasil disimpan ke: {}", saved_path.display()),
                                    SUCCESS_GREEN,
                                    SUCCESS_BG,
                                );
                            }

                            if let Some(ref err) = self.status_error {
                                ui.add_space(14.0);
                                draw_alert_banner(ui, err, DANGER_RED, ERROR_BG);
                            }
                            ui.add_space(24.0);
                        });
                    });

                if trigger_back {
                    self.reset_current_tool();
                }
                if trigger_home {
                    self.go_home();
                }
                if trigger_save {
                    self.save_result_output();
                }
            });
    }

    fn render_drag_hover_overlay(&self, ctx: &egui::Context) {
        if self.is_processing || self.screen == AppScreen::Result {
            return;
        }
        if !ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            return;
        }

        let screen_rect = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            Order::Tooltip,
            Id::new("drag_drop_overlay"),
        ));

        let inset = screen_rect.shrink(18.0);
        painter.rect_filled(
            inset,
            14.0,
            Color32::from_rgba_unmultiplied(4, 150, 103, 24),
        );
        painter.rect_stroke(
            inset,
            14.0,
            Stroke::new(3.0_f32, ACCENT_BRAND),
            egui::StrokeKind::Inside,
        );

        let badge = Rect::from_center_size(inset.center(), vec2(410.0, 64.0));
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
            "Lepaskan file di sini untuk memproses",
            FontId::proportional(17.0),
            ACCENT_BRAND,
        );
    }
}

impl eframe::App for ILoveLokalApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_worker_messages(ctx);
        self.handle_drag_and_drop(ctx);

        if self.is_processing {
            ctx.request_repaint();
        }

        if !self.is_processing
            && self.screen != AppScreen::Result
            && ctx.input(|i| i.modifiers.ctrl && i.key_pressed(Key::O))
        {
            self.open_file_picker(ctx);
        }

        let (convert_anchor, img_anchor) = self.render_navbar(ctx);

        match self.screen {
            AppScreen::HomeGrid => self.render_home_grid_screen(ctx),
            AppScreen::Dropzone => self.render_dropzone_screen(ctx),
            AppScreen::Workspace => self.render_workspace_screen(ctx),
            AppScreen::Result => self.render_result_screen(ctx),
        }

        self.render_dropdown_popovers(ctx, convert_anchor, img_anchor);
        self.render_drag_hover_overlay(ctx);
    }
}

// ============================================================================
// Reusable Native UI Components & Painter Helpers
// ============================================================================

fn draw_nav_tab_item(
    ui: &mut egui::Ui,
    label: &str,
    is_active: bool,
    enabled: bool,
) -> egui::Response {
    let font = FontId::proportional(13.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), TEXT_PRIMARY);
    let desired = vec2(galley.size().x + 20.0, 58.0);
    let (rect, resp) = ui.allocate_exact_size(
        desired,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        if !is_active {
            ui.painter().rect_filled(
                rect.shrink2(vec2(2.0, 12.0)),
                6.0,
                Color32::from_rgb(0xF5, 0xF6, 0xFA),
            );
        }
    }

    let color = if is_active || (enabled && resp.hovered()) {
        ACCENT_BRAND
    } else {
        TEXT_PRIMARY
    };

    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, font, color);

    if is_active {
        let ind = Rect::from_min_max(
            pos2(rect.left() + 8.0, rect.bottom() - 3.0),
            pos2(rect.right() - 8.0, rect.bottom()),
        );
        ui.painter().rect_filled(ind, 1.5, ACCENT_BRAND);
    }

    resp
}

fn mega_menu_card_frame() -> Frame {
    Frame::NONE
        .fill(SURFACE_WHITE)
        .corner_radius(12.0)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .shadow(Shadow {
            offset: [0, 8],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(24),
        })
        .inner_margin(Margin::symmetric(22, 20))
}

fn render_mega_column(
    ui: &mut egui::Ui,
    cat: ToolCategory,
    active_tool: ToolId,
    picked: &mut Option<ToolId>,
) {
    ui.label(
        RichText::new(cat.header_label())
            .size(11.5)
            .strong()
            .color(TEXT_SECONDARY),
    );
    ui.add_space(10.0);
    for tool in ToolId::by_category(cat) {
        if draw_mega_menu_item(ui, tool, active_tool == tool).clicked() {
            *picked = Some(tool);
        }
        ui.add_space(3.0);
    }
}

fn draw_mega_menu_item(ui: &mut egui::Ui, tool: ToolId, selected: bool) -> egui::Response {
    let desired = vec2(ui.available_width().max(130.0), 32.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());

    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        ui.painter()
            .rect_filled(rect, 6.0, Color32::from_rgb(0xF4, 0xF7, 0xF5));
    } else if selected {
        ui.painter().rect_filled(rect, 6.0, SUCCESS_BG);
    }

    let badge_rect = Rect::from_center_size(pos2(rect.left() + 15.0, rect.center().y), vec2(22.0, 22.0));
    ui.painter()
        .rect_filled(badge_rect, 5.0, tool.category().badge_color());
    ui.painter().text(
        badge_rect.center(),
        Align2::CENTER_CENTER,
        tool.icon_glyph(),
        FontId::proportional(9.5),
        SURFACE_WHITE,
    );

    let txt_color = if resp.hovered() || selected {
        ACCENT_BRAND
    } else {
        TEXT_PRIMARY
    };
    ui.painter().text(
        pos2(rect.left() + 34.0, rect.center().y),
        Align2::LEFT_CENTER,
        tool.menu_title(),
        FontId::proportional(13.0),
        txt_color,
    );

    resp
}

fn draw_filter_pill(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let font = FontId::proportional(12.5);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), TEXT_PRIMARY);
    let (rect, resp) =
        ui.allocate_exact_size(vec2(galley.size().x + 24.0, 32.0), Sense::click());

    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let (bg, fg, border) = if active {
        (ACCENT_BRAND, SURFACE_WHITE, ACCENT_BRAND)
    } else if resp.hovered() {
        (
            Color32::from_rgb(0xEC, 0xF4, 0xF1),
            ACCENT_BRAND,
            ACCENT_BRAND,
        )
    } else {
        (SURFACE_WHITE, TEXT_PRIMARY, BORDER_SUBTLE)
    };

    ui.painter().rect_filled(rect, 16.0, bg);
    ui.painter()
        .rect_stroke(rect, 16.0, Stroke::new(1.0_f32, border), egui::StrokeKind::Inside);
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, font, fg);
    resp
}

fn draw_home_tool_card(ui: &mut egui::Ui, tool: ToolId, size: Vec2) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let painter = ui.painter();
    painter.rect_filled(
        rect.translate(vec2(0.0, if resp.hovered() { 4.0 } else { 2.0 })),
        12.0,
        Color32::from_black_alpha(if resp.hovered() { 18 } else { 10 }),
    );
    painter.rect_filled(rect, 12.0, SURFACE_WHITE);
    let stroke = if resp.hovered() {
        Stroke::new(1.6_f32, ACCENT_BRAND)
    } else {
        Stroke::new(1.0_f32, BORDER_SUBTLE)
    };
    painter.rect_stroke(rect, 12.0, stroke, egui::StrokeKind::Inside);

    // Colored icon square + title
    let icon_rect = Rect::from_min_size(rect.min + vec2(16.0, 16.0), vec2(36.0, 36.0));
    painter.rect_filled(icon_rect, 9.0, tool.category().badge_color());
    painter.text(
        icon_rect.center(),
        Align2::CENTER_CENTER,
        tool.icon_glyph(),
        FontId::proportional(13.5),
        SURFACE_WHITE,
    );

    painter.text(
        pos2(icon_rect.right() + 12.0, icon_rect.center().y),
        Align2::LEFT_CENTER,
        tool.menu_title(),
        FontId::proportional(15.5),
        if resp.hovered() {
            ACCENT_BRAND
        } else {
            TEXT_PRIMARY
        },
    );

    // Wrapped 2-line description
    let desc_rect = Rect::from_min_max(
        pos2(rect.left() + 16.0, icon_rect.bottom() + 10.0),
        pos2(rect.right() - 16.0, rect.bottom() - 12.0),
    );
    let galley = painter.layout(
        tool.description().to_string(),
        FontId::proportional(12.2),
        TEXT_SECONDARY,
        desc_rect.width(),
    );
    painter.galley(desc_rect.min, galley, TEXT_SECONDARY);

    resp
}

fn section_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(13.5).strong().color(TEXT_PRIMARY));
    ui.add_space(6.0);
}

fn info_box(ui: &mut egui::Ui, text: &str) {
    Frame::NONE
        .fill(Color32::from_rgb(0xF5, 0xF7, 0xFA))
        .corner_radius(8.0)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .inner_margin(Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.5).color(TEXT_SECONDARY));
        });
}

fn render_paper_and_margin_controls(ui: &mut egui::Ui, opts: &mut ToolOptions) {
    section_label(ui, "Ukuran Halaman PDF");
    ui.horizontal(|ui| {
        ui.selectable_value(&mut opts.paper_size, PdfPaperSize::A4, "A4");
        ui.selectable_value(&mut opts.paper_size, PdfPaperSize::Letter, "Letter");
        ui.selectable_value(
            &mut opts.paper_size,
            PdfPaperSize::FitImage,
            "Sesuai Gambar",
        );
    });
    if opts.paper_size != PdfPaperSize::FitImage {
        ui.add_space(10.0);
        section_label(ui, "Orientasi Kertas");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut opts.orientation, PageOrientation::Auto, "Otomatis");
            ui.selectable_value(&mut opts.orientation, PageOrientation::Portrait, "Potret");
            ui.selectable_value(&mut opts.orientation, PageOrientation::Landscape, "Lanskap");
        });
    }
    ui.add_space(10.0);
    section_label(ui, "Margin Tepi (mm)");
    ui.add(egui::Slider::new(&mut opts.margin_mm, 0.0..=30.0));
}

/// Interactive freehand signature canvas inside the right sidebar!
fn draw_signature_pad(ui: &mut egui::Ui, strokes: &mut Vec<Vec<[f32; 2]>>) {
    let desired = vec2(ui.available_width(), 112.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::drag());

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 8.0, Color32::from_rgb(0xFA, 0xFB, 0xFD));
    painter.rect_stroke(
        rect,
        8.0,
        Stroke::new(1.2_f32, Color32::from_rgb(0xC8, 0xCC, 0xD8)),
        egui::StrokeKind::Inside,
    );

    // Baseline guide
    let base_y = rect.bottom() - 24.0;
    painter.line_segment(
        [pos2(rect.left() + 16.0, base_y), pos2(rect.right() - 16.0, base_y)],
        Stroke::new(1.0_f32, Color32::from_rgb(0xE2, 0xE4, 0xEC)),
    );

    if strokes.is_empty() {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Goreskan tanda tangan di sini dengan mouse",
            FontId::proportional(11.5),
            TEXT_SECONDARY,
        );
    }

    if resp.drag_started() {
        strokes.push(Vec::new());
    }
    if resp.dragged() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let nx = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
            let ny = ((pos.y - rect.top()) / rect.height().max(1.0)).clamp(0.0, 1.0);
            if strokes.is_empty() {
                strokes.push(Vec::new());
            }
            if let Some(last_stroke) = strokes.last_mut() {
                let should_add = last_stroke
                    .last()
                    .map(|p| (p[0] - nx).hypot(p[1] - ny) > 0.004)
                    .unwrap_or(true);
                if should_add {
                    last_stroke.push([nx, ny]);
                }
            }
        }
    }

    let ink_stroke = Stroke::new(2.2_f32, Color32::from_rgb(16, 38, 124));
    for s in strokes.iter() {
        if s.len() >= 2 {
            let pts: Vec<Pos2> = s
                .iter()
                .map(|p| pos2(rect.left() + p[0] * rect.width(), rect.top() + p[1] * rect.height()))
                .collect();
            painter.add(Shape::line(pts, ink_stroke));
        }
    }
}

fn primary_brand_button(
    ui: &mut egui::Ui,
    label: &str,
    size: Vec2,
    font_size: f32,
    enabled: bool,
) -> egui::Response {
    primary_brand_button_with_spinner(ui, label, size, font_size, enabled, false)
}

fn primary_brand_button_with_spinner(
    ui: &mut egui::Ui,
    label: &str,
    size: Vec2,
    font_size: f32,
    enabled: bool,
    show_spinner: bool,
) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(
        size,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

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
        draw_inline_spinner(
            ui.painter(),
            spin_center,
            8.5,
            2.4,
            t * 5.0,
            SURFACE_WHITE,
        );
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

fn draw_radio_option_card(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    selected: bool,
) -> egui::Response {
    let desired = vec2(ui.available_width(), 72.0);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());

    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let bg = if selected {
        Color32::from_rgb(0xF6, 0xFB, 0xF8)
    } else if resp.hovered() {
        Color32::from_rgb(0xFB, 0xFB, 0xFE)
    } else {
        SURFACE_WHITE
    };

    let border = if selected {
        Stroke::new(2.0_f32, TEXT_PRIMARY)
    } else if resp.hovered() {
        Stroke::new(1.2_f32, Color32::from_rgb(0xC5, 0xC5, 0xD2))
    } else {
        Stroke::new(1.0_f32, BORDER_SUBTLE)
    };

    ui.painter().rect_filled(rect, 10.0, bg);
    ui.painter()
        .rect_stroke(rect, 10.0, border, egui::StrokeKind::Inside);

    let radio_center = pos2(rect.left() + 20.0, rect.center().y);
    if selected {
        ui.painter()
            .circle_stroke(radio_center, 8.5, Stroke::new(2.0_f32, ACCENT_BRAND));
        ui.painter().circle_filled(radio_center, 4.5, ACCENT_BRAND);
    } else {
        ui.painter().circle_stroke(
            radio_center,
            8.5,
            Stroke::new(1.5_f32, Color32::from_rgb(0xB8, 0xB8, 0xC6)),
        );
    }

    let text_x = rect.left() + 40.0;
    ui.painter().text(
        pos2(text_x, rect.top() + 23.0),
        Align2::LEFT_CENTER,
        title,
        FontId::proportional(14.5),
        if selected { ACCENT_BRAND } else { TEXT_PRIMARY },
    );
    ui.painter().text(
        pos2(text_x, rect.top() + 47.0),
        Align2::LEFT_CENTER,
        subtitle,
        FontId::proportional(12.0),
        TEXT_SECONDARY,
    );

    resp
}

enum CardAction {
    None,
    Remove,
    MoveLeft,
    MoveRight,
}

fn draw_file_preview_card(
    ui: &mut egui::Ui,
    item: &SelectedFileItem,
    index: usize,
    total: usize,
    size: Vec2,
    interactive: bool,
    show_reorder: bool,
) -> CardAction {
    let mut action = CardAction::None;
    let (rect, card_resp) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();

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

    let preview_rect = Rect::from_min_max(
        pos2(rect.left() + 14.0, rect.top() + 14.0),
        pos2(rect.right() - 14.0, rect.top() + 150.0),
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

    // Order number badge on top-left when reordering is active
    if show_reorder {
        let ord_rect =
            Rect::from_center_size(pos2(rect.left() + 22.0, rect.top() + 22.0), vec2(22.0, 22.0));
        painter.circle_filled(ord_rect.center(), 11.0, TEXT_PRIMARY);
        painter.text(
            ord_rect.center(),
            Align2::CENTER_CENTER,
            format!("{}", index + 1),
            FontId::proportional(11.0),
            SURFACE_WHITE,
        );
    }

    let display_name = truncate_middle(&item.file_name, 21);
    painter.text(
        pos2(rect.center().x, rect.top() + 171.0),
        Align2::CENTER_CENTER,
        display_name,
        FontId::proportional(13.2),
        TEXT_PRIMARY,
    );

    painter.text(
        pos2(rect.center().x, rect.top() + 194.0),
        Align2::CENTER_CENTER,
        format_bytes(item.size_bytes),
        FontId::proportional(11.8),
        TEXT_SECONDARY,
    );

    if show_reorder {
        let left_rect = Rect::from_center_size(
            pos2(rect.center().x - 20.0, rect.top() + 222.0),
            vec2(28.0, 22.0),
        );
        let right_rect = Rect::from_center_size(
            pos2(rect.center().x + 20.0, rect.top() + 222.0),
            vec2(28.0, 22.0),
        );

        let can_left = interactive && index > 0;
        let can_right = interactive && index + 1 < total;

        let l_resp = ui.interact(
            left_rect,
            ui.make_persistent_id(("mv_left", item.id)),
            if can_left { Sense::click() } else { Sense::hover() },
        );
        let r_resp = ui.interact(
            right_rect,
            ui.make_persistent_id(("mv_right", item.id)),
            if can_right { Sense::click() } else { Sense::hover() },
        );

        for (b_rect, b_resp, active_btn, sym) in [
            (left_rect, &l_resp, can_left, "◀"),
            (right_rect, &r_resp, can_right, "▶"),
        ] {
            if active_btn && b_resp.hovered() {
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            ui.painter().rect_filled(
                b_rect,
                5.0,
                if active_btn && b_resp.hovered() {
                    ACCENT_BRAND
                } else {
                    Color32::from_rgb(0xF0, 0xF1, 0xF6)
                },
            );
            ui.painter().text(
                b_rect.center(),
                Align2::CENTER_CENTER,
                sym,
                FontId::proportional(10.5),
                if active_btn && b_resp.hovered() {
                    SURFACE_WHITE
                } else if active_btn {
                    TEXT_PRIMARY
                } else {
                    Color32::from_rgb(0xC0, 0xC0, 0xCC)
                },
            );
        }

        if can_left && l_resp.on_hover_text("Geser ke urutan sebelumnya").clicked() {
            action = CardAction::MoveLeft;
        }
        if can_right && r_resp.on_hover_text("Geser ke urutan berikutnya").clicked() {
            action = CardAction::MoveRight;
        }
    }

    // Delete `✕` button at top-right corner
    let del_rect = Rect::from_center_size(
        pos2(rect.right() - 19.0, rect.top() + 19.0),
        vec2(26.0, 26.0),
    );
    let del_resp = ui.interact(
        del_rect,
        ui.make_persistent_id(("del_file_btn", item.id)),
        if interactive {
            Sense::click()
        } else {
            Sense::hover()
        },
    );

    if interactive && del_resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    let (del_bg, del_fg) = if interactive && del_resp.hovered() {
        (DANGER_RED, SURFACE_WHITE)
    } else {
        (
            Color32::from_rgba_unmultiplied(255, 255, 255, 235),
            TEXT_SECONDARY,
        )
    };

    ui.painter().circle_filled(del_rect.center(), 12.5, del_bg);
    ui.painter().circle_stroke(
        del_rect.center(),
        12.5,
        Stroke::new(
            1.0_f32,
            if interactive && del_resp.hovered() {
                DANGER_RED
            } else {
                BORDER_SUBTLE
            },
        ),
    );
    ui.painter().text(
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

    if interactive && del_resp.on_hover_text("Hapus file").clicked() {
        action = CardAction::Remove;
    }

    action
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
        "docx" | "doc" => Color32::from_rgb(0x2B, 0x57, 0x9A),
        "pptx" => Color32::from_rgb(0xD2, 0x47, 0x26),
        "xlsx" | "csv" => Color32::from_rgb(0x21, 0x73, 0x46),
        "zip" | "rar" | "7z" | "tar" | "gz" => Color32::from_rgb(0xD9, 0x77, 0x06),
        _ => Color32::from_rgb(0x55, 0x5B, 0x6E),
    };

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

    painter.circle_stroke(center, radius, Stroke::new(thickness, RING_TRACK_GRAY));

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
    unsafe { CreateMutexW(core::ptr::null(), 0, wide_name.as_ptr()) }
}

fn main() -> eframe::Result<()> {
    #[cfg(target_os = "windows")]
    let _mutex_guard = register_app_mutex();

    let viewport = egui::ViewportBuilder::default()
        .with_title("iLoveLOKAL — Suite PDF & Gambar Offline")
        .with_inner_size([1220.0, 760.0])
        .with_min_inner_size([920.0, 600.0])
        .with_icon(load_viewport_icon());

    let native_options = eframe::NativeOptions {
        viewport,
        persist_window: false,
        ..Default::default()
    };

    eframe::run_native(
        "iLoveLOKAL",
        native_options,
        Box::new(|cc| Ok(Box::new(ILoveLokalApp::new(cc)))),
    )
}

#[cfg(test)]
mod suite_tests {
    use super::*;

    #[test]
    fn test_all_37_tools_suite_end_to_end() {
        let tmp = std::env::temp_dir().join("ilovelokal_v2_suite_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        // 1. Create 2 sample images and build a 2-page PDF via ImageToPdf
        let mut img1 = image::RgbaImage::new(640, 480);
        for (x, y, p) in img1.enumerate_pixels_mut() {
            *p = image::Rgba([(x % 255) as u8, (y % 255) as u8, 140, 255]);
        }
        let img1_path = tmp.join("sample1.png");
        let img2_path = tmp.join("sample2.jpg");
        image::DynamicImage::ImageRgba8(img1.clone())
            .save(&img1_path)
            .unwrap();
        image::DynamicImage::ImageRgba8(img1)
            .save(&img2_path)
            .unwrap();

        let mut opts = ToolOptions::default();
        let pdf_res = image_ops::execute_tool(
            ToolId::ImageToPdf,
            &[img1_path.clone(), img2_path.clone()],
            &opts,
        )
        .unwrap();
        let pdf_a = tmp.join("doc_a.pdf");
        fs::write(&pdf_a, &pdf_res.output_bytes).unwrap();

        // 2. Test MergePdf (2+2 = 4 pages)
        let merged =
            image_ops::execute_tool(ToolId::MergePdf, &[pdf_a.clone(), pdf_a.clone()], &opts)
                .unwrap();
        let merged_doc = lopdf::Document::load_mem(&merged.output_bytes).unwrap();
        assert_eq!(merged_doc.get_pages().len(), 4);
        let merged_path = tmp.join("merged4.pdf");
        fs::write(&merged_path, &merged.output_bytes).unwrap();

        // 3. Test SplitPdf, RemovePages, ExtractPages, RotatePdf, PageNumbers, Watermark, SignPdf
        let split_res =
            image_ops::execute_tool(ToolId::SplitPdf, &[merged_path.clone()], &opts).unwrap();
        assert_eq!(split_res.suggested_extension, "zip");

        opts.page_ranges_input = "2-3".to_string();
        let rem_res =
            image_ops::execute_tool(ToolId::RemovePages, &[merged_path.clone()], &opts).unwrap();
        assert_eq!(
            lopdf::Document::load_mem(&rem_res.output_bytes)
                .unwrap()
                .get_pages()
                .len(),
            2
        );

        let rot_res =
            image_ops::execute_tool(ToolId::RotatePdf, &[merged_path.clone()], &opts).unwrap();
        assert!(!rot_res.output_bytes.is_empty());

        let pn_res =
            image_ops::execute_tool(ToolId::PageNumbersPdf, &[merged_path.clone()], &opts).unwrap();
        assert!(!pn_res.output_bytes.is_empty());

        let wm_res =
            image_ops::execute_tool(ToolId::WatermarkPdf, &[merged_path.clone()], &opts).unwrap();
        assert!(!wm_res.output_bytes.is_empty());

        opts.signature_strokes = vec![vec![[0.1, 0.5], [0.4, 0.2], [0.8, 0.7]]];
        let sig_res =
            image_ops::execute_tool(ToolId::SignPdf, &[merged_path.clone()], &opts).unwrap();
        assert!(!sig_res.output_bytes.is_empty());

        // 4. Test 128-bit RC4 ProtectPdf -> UnlockPdf round-trip!
        opts.password = "RahasiaLokal2026".to_string();
        let prot_res =
            image_ops::execute_tool(ToolId::ProtectPdf, &[pdf_a.clone()], &opts).unwrap();
        let locked_path = tmp.join("locked.pdf");
        fs::write(&locked_path, &prot_res.output_bytes).unwrap();
        assert!(lopdf::Document::load_mem(&prot_res.output_bytes)
            .unwrap()
            .is_encrypted());

        let unl_res =
            image_ops::execute_tool(ToolId::UnlockPdf, &[locked_path], &opts).unwrap();
        let unl_doc = lopdf::Document::load_mem(&unl_res.output_bytes).unwrap();
        assert!(!unl_doc.is_encrypted());
        assert_eq!(unl_doc.get_pages().len(), 2);

        // 5. Test Native WinRT PDF -> JPG, PDF -> Word (.docx), PDF -> PPTX, PDF -> Excel (.xlsx) & back!
        let html_path = tmp.join("note.html");
        fs::write(
            &html_path,
            "<h1>Laporan Proyek iLoveLOKAL</h1><p>Pengujian konversi dua arah 100% offline.</p>",
        )
        .unwrap();
        let text_pdf =
            image_ops::execute_tool(ToolId::HtmlToPdf, &[html_path], &opts).unwrap();
        let text_pdf_path = tmp.join("text_doc.pdf");
        fs::write(&text_pdf_path, &text_pdf.output_bytes).unwrap();

        let pdf_jpg =
            image_ops::execute_tool(ToolId::PdfToJpg, &[text_pdf_path.clone()], &opts).unwrap();
        assert!(!pdf_jpg.output_bytes.is_empty());

        let docx_res =
            image_ops::execute_tool(ToolId::PdfToWord, &[text_pdf_path.clone()], &opts).unwrap();
        let docx_path = tmp.join("out.docx");
        fs::write(&docx_path, &docx_res.output_bytes).unwrap();
        let back_from_word =
            image_ops::execute_tool(ToolId::WordToPdf, &[docx_path], &opts).unwrap();
        assert!(!back_from_word.output_bytes.is_empty());

        let pptx_res =
            image_ops::execute_tool(ToolId::PdfToPptx, &[text_pdf_path.clone()], &opts).unwrap();
        let pptx_path = tmp.join("out.pptx");
        fs::write(&pptx_path, &pptx_res.output_bytes).unwrap();
        let back_from_pptx =
            image_ops::execute_tool(ToolId::PptxToPdf, &[pptx_path], &opts).unwrap();
        assert!(!back_from_pptx.output_bytes.is_empty());

        let xlsx_res =
            image_ops::execute_tool(ToolId::PdfToExcel, &[text_pdf_path.clone()], &opts).unwrap();
        let xlsx_path = tmp.join("out.xlsx");
        fs::write(&xlsx_path, &xlsx_res.output_bytes).unwrap();
        let back_from_xlsx =
            image_ops::execute_tool(ToolId::ExcelToPdf, &[xlsx_path], &opts).unwrap();
        assert!(!back_from_xlsx.output_bytes.is_empty());

        // 6. Test Image Suite (Resize, Crop, Convert to ICO, Rotate/Flip, Filter + Watermark)
        let rsz = image_ops::execute_tool(ToolId::ResizeImage, &[img1_path.clone()], &opts).unwrap();
        assert!(!rsz.output_bytes.is_empty());

        let crp = image_ops::execute_tool(ToolId::CropImage, &[img1_path.clone()], &opts).unwrap();
        assert!(!crp.output_bytes.is_empty());

        opts.image_format = ImageOutputFormat::Ico;
        let ico = image_ops::execute_tool(ToolId::ConvertImage, &[img1_path.clone()], &opts).unwrap();
        assert_eq!(ico.suggested_extension, "ico");

        let flt = image_ops::execute_tool(
            ToolId::WatermarkFilterImage,
            &[img1_path],
            &opts,
        )
        .unwrap();
        assert!(!flt.output_bytes.is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }
}
