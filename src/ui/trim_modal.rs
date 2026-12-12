use std::path::{Path, PathBuf};

use eframe::egui;

use crate::postprocess::target_size::calculate_target_size_plan;
use crate::postprocess::{derived_output_path, PostProcessJob};
use crate::ui::theme::{ACCENT_CYAN, BG_CARD, BORDER_SUBTLE, TEXT_MUTED};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportPresetUi {
    HighQualityMp4,
    TargetSizeMp4,
    WebmVp9,
    PaletteGif,
}

pub struct QuickTrimState {
    pub open: bool,
    pub source_path: PathBuf,
    pub total_duration: f64,
    pub has_audio: bool,
    pub start_secs: f64,
    pub end_secs: f64,
    pub preset: ExportPresetUi,
    pub target_mb: f64,
    pub gif_fps: u32,
    pub gif_max_width: u32,
}

impl QuickTrimState {
    pub fn new() -> Self {
        Self {
            open: false,
            source_path: PathBuf::new(),
            total_duration: 1.0,
            has_audio: true,
            start_secs: 0.0,
            end_secs: 1.0,
            preset: ExportPresetUi::HighQualityMp4,
            target_mb: 10.0,
            gif_fps: 15,
            gif_max_width: 960,
        }
    }

    pub fn open_for(&mut self, source_path: PathBuf, duration_secs: f64, has_audio: bool) {
        let dur = duration_secs.max(0.2);
        self.open = true;
        self.source_path = source_path;
        self.total_duration = dur;
        self.has_audio = has_audio;
        self.start_secs = 0.0;
        self.end_secs = dur;
    }

    /// Renders the post-recording Quick Trim & Export panel inside the main window.
    /// Returns `Some(PostProcessJob)` when the user clicks Export.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        ffmpeg_path: Option<&Path>,
        busy: bool,
    ) -> Option<PostProcessJob> {
        if !self.open {
            return None;
        }

        let mut submitted_job = None;

        egui::Frame::NONE
            .fill(BG_CARD)
            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE))
            .corner_radius(8.0_f32)
            .inner_margin(egui::Margin::same(12))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("Quick Trim & Export")
                            .strong()
                            .color(ACCENT_CYAN),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Dismiss").clicked() {
                            self.open = false;
                        }
                    });
                });

                if let Some(name) = self.source_path.file_name().and_then(|s| s.to_str()) {
                    ui.label(egui::RichText::new(name).small().color(TEXT_MUTED));
                }

                ui.add_space(4.0);

                // Visual trim timeline bar
                let bar_size = egui::vec2(ui.available_width().max(200.0), 14.0);
                let (bar_rect, _) = ui.allocate_exact_size(bar_size, egui::Sense::hover());
                let painter = ui.painter();
                painter.rect_filled(bar_rect, 3.0, egui::Color32::from_gray(42));
                let start_frac = (self.start_secs / self.total_duration).clamp(0.0, 1.0) as f32;
                let end_frac = (self.end_secs / self.total_duration).clamp(0.0, 1.0) as f32;
                let active_rect = egui::Rect::from_min_max(
                    egui::pos2(
                        bar_rect.left() + bar_rect.width() * start_frac,
                        bar_rect.top(),
                    ),
                    egui::pos2(
                        bar_rect.left() + bar_rect.width() * end_frac,
                        bar_rect.bottom(),
                    ),
                );
                painter.rect_filled(active_rect, 3.0, egui::Color32::from_rgb(70, 185, 245));

                // Start / End sliders
                let max_start = (self.end_secs - 0.2).max(0.0);
                ui.horizontal(|ui| {
                    ui.label("Start:");
                    ui.add(
                        egui::Slider::new(&mut self.start_secs, 0.0..=max_start)
                            .fixed_decimals(2)
                            .suffix("s"),
                    );
                });
                let min_end = (self.start_secs + 0.2).min(self.total_duration);
                ui.horizontal(|ui| {
                    ui.label("End:  ");
                    ui.add(
                        egui::Slider::new(&mut self.end_secs, min_end..=self.total_duration)
                            .fixed_decimals(2)
                            .suffix("s"),
                    );
                });

                let trimmed_dur = (self.end_secs - self.start_secs).max(0.1);
                let is_trimmed =
                    self.start_secs > 0.05 || (self.total_duration - self.end_secs) > 0.05;
                ui.small(format!(
                    "Kept duration: {trimmed_dur:.2}s / {:.2}s{}",
                    self.total_duration,
                    if is_trimmed { " (trimmed)" } else { " (full)" }
                ));

                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("Preset:");
                    ui.selectable_value(
                        &mut self.preset,
                        ExportPresetUi::HighQualityMp4,
                        "Master MP4",
                    );
                    ui.selectable_value(
                        &mut self.preset,
                        ExportPresetUi::TargetSizeMp4,
                        "Target Size (MB)",
                    );
                    ui.selectable_value(
                        &mut self.preset,
                        ExportPresetUi::WebmVp9,
                        "WebM (VP9)",
                    );
                    ui.selectable_value(
                        &mut self.preset,
                        ExportPresetUi::PaletteGif,
                        "GIF",
                    );
                });

                match self.preset {
                    ExportPresetUi::TargetSizeMp4 => {
                        ui.horizontal(|ui| {
                            ui.label("Cap:");
                            for preset_mb in [10.0_f64, 25.0, 50.0] {
                                if ui
                                    .selectable_label(
                                        (self.target_mb - preset_mb).abs() < 0.05,
                                        format!("{} MB", preset_mb as u32),
                                    )
                                    .clicked()
                                {
                                    self.target_mb = preset_mb;
                                }
                            }
                            ui.add(
                                egui::DragValue::new(&mut self.target_mb)
                                    .range(1.0..=2000.0)
                                    .speed(0.5)
                                    .suffix(" MB"),
                            );
                        });
                        let plan =
                            calculate_target_size_plan(trimmed_dur, self.target_mb, self.has_audio);
                        let res_note = match plan.max_height {
                            Some(h) => format!("scaled ≤ {h}p"),
                            None => "native res".to_string(),
                        };
                        ui.small(format!(
                            "2-pass plan: video {} kbps, audio {} kbps ({res_note})",
                            plan.video_bitrate_kbps, plan.audio_bitrate_kbps
                        ));
                    }
                    ExportPresetUi::PaletteGif => {
                        ui.horizontal(|ui| {
                            ui.label("FPS:");
                            for f in [10u32, 15, 20] {
                                ui.selectable_value(&mut self.gif_fps, f, format!("{f}"));
                            }
                            ui.separator();
                            ui.label("Max Width:");
                            for w in [640u32, 960, 1280] {
                                ui.selectable_value(&mut self.gif_max_width, w, format!("{w}px"));
                            }
                        });
                    }
                    ExportPresetUi::HighQualityMp4 | ExportPresetUi::WebmVp9 => {}
                }

                ui.add_space(6.0);
                let trim_range = is_trimmed.then_some((self.start_secs, self.end_secs));

                ui.horizontal(|ui| {
                    let can_export = ffmpeg_path.is_some() && !busy;
                    if ui
                        .add_enabled(
                            can_export,
                            egui::Button::new(egui::RichText::new("Export Now").strong()),
                        )
                        .clicked()
                    {
                        if let Some(ffmpeg) = ffmpeg_path {
                            submitted_job = Some(match self.preset {
                                ExportPresetUi::HighQualityMp4 => {
                                    if let Some((s, e)) = trim_range {
                                        PostProcessJob::Trim {
                                            ffmpeg_path: ffmpeg.to_path_buf(),
                                            input: self.source_path.clone(),
                                            output: derived_output_path(
                                                &self.source_path,
                                                "trimmed",
                                                "mp4",
                                            ),
                                            start_secs: s,
                                            end_secs: e,
                                        }
                                    } else {
                                        PostProcessJob::RemuxMp4 {
                                            ffmpeg_path: ffmpeg.to_path_buf(),
                                            input_mkv: self.source_path.clone(),
                                            output_mp4: derived_output_path(
                                                &self.source_path,
                                                "",
                                                "mp4",
                                            ),
                                        }
                                    }
                                }
                                ExportPresetUi::TargetSizeMp4 => PostProcessJob::TargetSizeMp4 {
                                    ffmpeg_path: ffmpeg.to_path_buf(),
                                    input: self.source_path.clone(),
                                    output_mp4: derived_output_path(
                                        &self.source_path,
                                        &format!("{}MB", self.target_mb.round() as u32),
                                        "mp4",
                                    ),
                                    duration_secs: self.total_duration,
                                    target_mb: self.target_mb,
                                    has_audio: self.has_audio,
                                    trim_range,
                                },
                                ExportPresetUi::WebmVp9 => PostProcessJob::ExportWebm {
                                    ffmpeg_path: ffmpeg.to_path_buf(),
                                    input: self.source_path.clone(),
                                    output_webm: derived_output_path(
                                        &self.source_path,
                                        if is_trimmed { "trimmed" } else { "" },
                                        "webm",
                                    ),
                                    trim_range,
                                },
                                ExportPresetUi::PaletteGif => PostProcessJob::ExportGif {
                                    ffmpeg_path: ffmpeg.to_path_buf(),
                                    input: self.source_path.clone(),
                                    output_gif: derived_output_path(
                                        &self.source_path,
                                        if is_trimmed { "trimmed" } else { "" },
                                        "gif",
                                    ),
                                    fps: self.gif_fps,
                                    max_width: self.gif_max_width,
                                    trim_range,
                                },
                            });
                        }
                    }

                    if ui.button("Open Output Folder").clicked() {
                        if let Some(dir) = self.source_path.parent() {
                            let _ = std::process::Command::new("explorer").arg(dir).spawn();
                        }
                    }
                });
            });

        submitted_job
    }
}
