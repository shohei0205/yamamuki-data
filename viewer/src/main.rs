#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

use yamamuki_terrain_view::{OBSERVER_MIN_FOV_DEGREES, direct_material::Interpolation};
mod appearance;
mod area_labels;
mod boundaries;
mod coverage;
mod diagnostics;
mod elevation;
mod elevation_render;
mod gps;
mod graphics_settings;
mod lod_fade;
mod map;
mod map_zoom;
mod markers;
mod name_history;
mod operation_recording;
mod performance;
mod photos;
mod photo_export;
mod photo_compare;
mod photo_align;
mod photo_view;
mod label_geometry;
mod mountain_areas;
mod point_detail;
mod point_list;
mod points;
mod range_data;
mod range_progress;
mod online_progress;
mod snapshot;
mod surface;
mod surface_palette;
mod surface_shade;
mod terrain_info;
mod terrain_material;
mod tile_atlas;
mod tile_cache;
#[cfg(windows)]
mod window_move;

use anyhow::{Result, ensure};
use eframe::egui::{self, Color32, FontData, FontFamily, Pos2, Rect};
use points::{Mark, Points};
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
};

#[cfg(target_os = "macos")]
const _: () = assert!(
    eframe::wgpu::Instance::enabled_backend_features().contains(eframe::wgpu::Backends::METAL),
    "macOSのビューワにはMetalが必要です"
);

const APP_ID: &str = "yamamuki-viewer";
const MAP_SOURCE_KEY: &str = "map_source";
const LOD_KEY: &str = "auto_lod";
const SURFACE_LOD_KEY: &str = "surface_auto_lod";
const POINT_SHAPES_KEY: &str = "show_point_shapes";
const POINT_NAMES_KEY: &str = "show_point_names";
const SURFACE_PALETTE_KEY: &str = "surface_palette";
const ELEVATION_PREFERENCES_KEY: &str = "surface_elevation_preferences";
const DEFAULT_WINDOW_SIZE: egui::Vec2 = egui::vec2(1150., 800.);
const NORMAL_WINDOW_SIZE_KEY: &str = "normal_window_size";
const NORMAL_WINDOW_POSITION_KEY: &str = "normal_window_position";

enum OpenedFile {
    Track(gps::Track),
    Snapshot(Box<snapshot::Prepared>),
    Terrain(PathBuf),
    TerrainReady(
        Box<yamamuki_terrain_view::TerrainView>,
        Option<surface::Source>,
        Box<terrain_info::Info>,
    ),
    Points(Points),
    Surface(surface::Source),
    Range(range_data::Source),
}

fn read_file(path: PathBuf) -> Result<OpenedFile> {
    if let Some(format) = gps::format(&path) {
        return gps::Track::open(path, format).map(OpenedFile::Track);
    }
    if range_data::recognizes(&path) {
        return range_data::Source::open(path).map(OpenedFile::Range);
    }
    if path.to_string_lossy().ends_with(".range-surface.json") {
        return surface::Source::open(path).map(OpenedFile::Surface);
    }
    if path.to_string_lossy().ends_with(".snapshot.json")
        || path.to_string_lossy().ends_with(".snapshot.json.gz")
    {
        return snapshot::prepare(&path).map(|v| OpenedFile::Snapshot(Box::new(v)));
    }
    if yamamuki_terrain_view::terrain_shards::recognizes(&path) {
        return Ok(OpenedFile::Terrain(path));
    }
    if points::is_sqlite(&path) {
        if yamamuki_terrain_view::is_terrain(&path)? {
            return Ok(OpenedFile::Terrain(path));
        }
        Points::try_open_sqlite(&path).and_then(|points| match points {
            Some(points) => Ok(OpenedFile::Points(points)),
            None => surface::Source::open(path).map(OpenedFile::Surface),
        })
    } else {
        Points::open(&path).map(OpenedFile::Points)
    }
}

fn lod_settings(ui: &mut egui::Ui, lod: &mut map::Lod, slider_max: u32) {
    let mut max = lod.max_level.unwrap_or(slider_max).min(slider_max);
    if ui
        .add(
            egui::Slider::new(&mut max, 0..=slider_max)
                .prefix("z")
                .text("レベル上限"),
        )
        .changed()
    {
        lod.max_level = (max < slider_max).then_some(max);
    }
    ui.add(
        egui::Slider::new(&mut lod.bias, map::Lod::BIAS_RANGE)
            .step_by(0.25)
            .text("選択基準（ズーム補正）"),
    )
    .on_hover_text("＋で細かめ、−で粗め。＋1で目標の画素密度が2倍になります。");
    if ui.button("LODを既定値に戻す").clicked() {
        *lod = map::Lod::default();
    }
}

fn shape_elevation(elevation: f64, terrain: bool) -> f64 {
    if terrain { elevation } else { 0. }
}

fn observer_height(point: f64, terrain: Option<f64>, from_pin: bool, offset: f64) -> f64 {
    let terrain = terrain.unwrap_or(0.);
    let ground = if from_pin {
        terrain
    } else {
        point.max(terrain)
    };
    ground + offset
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Observer {
    #[serde(skip)]
    turn: Option<ObserverTurn>,
    from_pin: bool,
    point_index: Option<usize>,
    terrain_elevation: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    camera_ground_elevation: Option<f64>,
    height_revision: Option<(u32, i32, i32, u32)>,
    world: [f64; 2],
    elevation: f64,
    eye_offset: f64,
    yaw: f64,
    pitch: f64,
    fov: f64,
    #[serde(skip)]
    panorama_aspect: f64,
    saved_view: map::View,
    saved_height: f64,
}

const DEFAULT_OBSERVER_EYE_OFFSET: f64 = 2.;
const DEFAULT_OBSERVER_FOV: f64 = std::f64::consts::FRAC_PI_4;

#[derive(Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum SettingsSection {
    #[default]
    OnlineMap,
    Graphics,
    Surface,
    Terrain,
    Points,
    Observer,
    Downloads,
}

enum MarkerPopup {
    Point([f64; 2]),
    Pin([f64; 2]),
}

struct Viewer {
    photos: photos::List,
    photo_overlay: Option<photos::Overlay>,
    photo_history: photo_view::History,
    photo_blend: photo_view::BlendSettings,
    photo_export: photo_export::Export,
    settings_open: bool,
    vsync: bool,
    running_vsync: bool,
    haze: graphics_settings::Haze,
    grid: graphics_settings::Grid,
    drag_anchor: Option<yamamuki_terrain_view::Hit>,
    drag_hit_job: Option<mpsc::Receiver<Result<Option<yamamuki_terrain_view::Hit>>>>,
    drag_started_in_sky: bool,
    drag_wait_delta: egui::Vec2,
    settings_section: SettingsSection,
    snapshot_frozen: bool,
    snapshot_canvas: Option<[f32; 2]>,
    last_canvas_size: [f32; 2],
    performance: performance::Overlay,
    frame_timings: performance::Timings,
    snapshot_status: String,
    snapshot_jobs: Vec<mpsc::Receiver<Result<PathBuf>>>,
    snapshot_notice: Option<(String, std::time::Instant)>,
    operation_recording: Option<operation_recording::Active>,
    operation_trace: Option<Arc<operation_recording::Recording>>,
    operation_playback: Option<operation_recording::Playback>,
    operation_release_pending: bool,
    observer: Option<Observer>,
    pin_height_job: Option<([f64; 2], mpsc::Receiver<Result<f64>>)>,
    map_pin_elevation: Option<([f64; 2], f64)>,
    map_hit_job: Option<mpsc::Receiver<Result<Option<yamamuki_terrain_view::Hit>>>>,
    pin_observer_pending_yaw: Option<f64>,
    show_point_names: bool,
    show_point_shapes: bool,
    observer_height_job: Option<(
        [f64; 2],
        Option<(u32, i32, i32, u32)>,
        mpsc::Receiver<Result<f64>>,
    )>,
    terrain: Option<yamamuki_terrain_view::TerrainView>,
    terrain_overlay: Option<PathBuf>,
    terrain_capture: Option<PathBuf>,
    show_terrain: bool,
    terrain_info: Option<terrain_info::Info>,
    terrain_display: yamamuki_terrain_view::DisplaySettings,
    terrain_coverage_visibility: coverage::Visibility,
    surface_coverage_defaults: coverage::Visibility,
    flat_terrain: Option<yamamuki_terrain_view::TerrainView>,
    flat_loading: Option<mpsc::Receiver<Result<yamamuki_terrain_view::TerrainView>>>,
    normal_window_size: egui::Vec2,
    normal_window_position: Option<Pos2>,
    startup_expanded_rect: Option<Rect>,
    restore_normal_size: Option<bool>,
    view: map::View,
    tiles: Vec<map::Tiles>,
    map_source: map::Source,
    map_levels: Vec<(map::Source, u32)>,
    lod: map::Lod,
    surface_lod: map::Lod,
    map_borders: bool,
    map_level_colors: bool,
    map_lod_animation: bool,
    map_edge_filter: Interpolation,
    surface_borders: bool,
    surface_level_colors: bool,
    surface_lod_animation: bool,
    surface_edge_filter: Interpolation,
    surface_palette: surface_palette::Palette,
    lod_renderer: Option<lod_fade::Renderer>,
    show_online_map: bool,
    points: Option<Points>,
    show_point_markers: bool,
    point_coverage_visibility: coverage::Visibility,
    observer_eye_offset: f64,
    observer_fov: f64,
    tracks: Vec<gps::Track>,
    coverage_fit: Option<[[f64; 2]; 2]>,
    client: reqwest::blocking::Client,
    boundaries: Arc<boundaries::BoundaryCache>,
    location_job: Option<mpsc::Receiver<Result<Vec<boundaries::Location>>>>,
    locations_pending: bool,
    detail: point_detail::Detail,
    list: point_list::PointList,
    layer_list_height: Option<f32>,
    selected: Option<usize>,
    marker_popup: bool,
    map_pin: Option<[f64; 2]>,
    loading: Option<(PathBuf, mpsc::Receiver<Result<OpenedFile>>)>,
    loading_from_drop: bool,
    range_sources: Vec<range_data::Source>,
    range_enabled: std::collections::HashMap<String, bool>,
    coarse_download_prompt: Option<String>,
    range_events: Option<mpsc::Receiver<range_progress::Event>>,
    range_activity: range_progress::Activity,
    online_activity: Arc<std::sync::Mutex<online_progress::Activity>>,
    range_job: Option<mpsc::Receiver<Result<Vec<(String, PathBuf)>>>>,
    range_clear_job: Option<mpsc::Receiver<Result<()>>>,
    range_queue: std::collections::VecDeque<(String, PathBuf)>,
    range_loading: Option<(String, PathBuf)>,
    range_displayed: std::collections::HashMap<String, PathBuf>,
    range_status: String,
    range_clear_status: String,
    range_finished_at: Option<std::time::Instant>,
    range_bounds: Option<[[f64; 2]; 2]>,
    show_range_zones: bool,
    point_info: Option<usize>,
    file_queue: std::collections::VecDeque<(PathBuf, bool)>,
    surfaces: Vec<surface::Surface>,
    elevation_preferences: surface::ElevationPreferences,
    elevation: Option<elevation::Layer>,
    loading_surface: Option<mpsc::Receiver<Result<surface::Source>>>,
    error: Option<String>,
    marks: Vec<Mark>,
    water_anchors: std::collections::HashMap<usize, [f64; 2]>,
    name_history: name_history::History,
    marker_mesh: Option<Arc<egui::Mesh>>,
    marker_sprites: Option<markers::Sprites>,
    mark_view: Option<(map::View, Rect, Option<usize>)>,
}

impl Viewer {
    fn save_graphics_settings(&mut self) {
        let settings = graphics_settings::Settings {
            vsync: self.vsync,
            haze: self.haze,
            grid: self.grid,
        };
        if let Err(e) = settings.save() {
            self.error = Some(format!("描画設定を保存できません: {e:#}"));
        }
    }

    fn reset_settings_section(&mut self) {
        match self.settings_section {
            SettingsSection::Graphics => {
                self.vsync = false;
                self.haze = graphics_settings::Haze::default();
                self.grid = graphics_settings::Grid::default();
                self.save_graphics_settings();
            }
            SettingsSection::OnlineMap => {
                self.map_borders = false;
                self.map_level_colors = false;
                self.map_lod_animation = true;
                self.map_edge_filter = Interpolation::default();
                self.lod = map::Lod::default();
            }
            SettingsSection::Surface => {
                self.surface_coverage_defaults = Default::default();
                self.surface_borders = false;
                self.surface_level_colors = false;
                self.surface_lod_animation = true;
                self.surface_edge_filter = Interpolation::default();
                self.surface_lod = map::Lod::default();
                self.surface_palette = surface_palette::Palette::default();
                for surface in &mut self.surfaces {
                    surface.palette = self.surface_palette;
                    surface.set_coverage_visibility(self.surface_coverage_defaults);
                    surface.reset_elevation_settings();
                }
                if let Some(layer) = &mut self.elevation {
                    layer.reset_display_settings();
                }
            }
            SettingsSection::Terrain => {
                self.terrain_coverage_visibility = Default::default();
                self.terrain_display = Default::default();
                if let Some(terrain) = &mut self.terrain {
                    terrain.apply_display_settings(&self.terrain_display);
                }
            }
            SettingsSection::Points => {
                self.show_point_names = false;
                self.show_point_shapes = true;
                self.point_coverage_visibility = Default::default();
                self.mark_view = None;
            }
            SettingsSection::Downloads => {}
            SettingsSection::Observer => {
                self.observer_eye_offset = DEFAULT_OBSERVER_EYE_OFFSET;
                self.observer_fov = DEFAULT_OBSERVER_FOV;
                if let Some(observer) = &mut self.observer {
                    observer.camera_ground_elevation = None;
                    observer.eye_offset = self.observer_eye_offset;
                    observer.fov = self.observer_fov;
                }
            }
        }
    }

    fn coverage_settings(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.strong("提供範囲");
        match self.settings_section {
            SettingsSection::Surface => {
                if self.surfaces.is_empty() {
                    self.surface_coverage_defaults.controls(ui, true);
                }
                for surface in &mut self.surfaces {
                    if let Some(bounds) = surface.coverage_menu(ui) {
                        self.coverage_fit = Some(bounds);
                    }
                }
            }
            SettingsSection::Terrain => {
                if let Some(terrain) = &self.terrain_info {
                    if let Some(bounds) = terrain.coverage_menu(ui, &mut self.terrain_coverage_visibility) {
                        self.coverage_fit = Some(bounds);
                    }
                } else {
                    self.terrain_coverage_visibility.controls(ui, true);
                }
            }
            SettingsSection::Points => {
                if let Some(points) = &self.points {
                    for file in &points.files {
                        let name = file.path.file_name().unwrap_or_default().to_string_lossy();
                        if let Some(bounds) = file.info.coverage.menu(ui, &mut self.point_coverage_visibility, &name) {
                            self.coverage_fit = Some(bounds);
                        }
                    }
                } else {
                    self.point_coverage_visibility.controls(ui, true);
                }
            }
            _ => {}
        }
    }

    fn show_cache_path(ui: &mut egui::Ui, path: Option<&std::path::Path>) {
        ui.label("キャッシュ保存先");
        if let Some(path) = path {
            ui.add(egui::Label::new(path.display().to_string()).wrap().selectable(true));
        } else {
            ui.label("保存先を取得できません");
        }
    }

    fn download_settings(&mut self, ui: &mut egui::Ui) {
        let range_cache = eframe::storage_dir(APP_ID).map(|root| root.join("range-data"));
        let map_cache = self.map_source.cache_root();
        ui.heading("範囲配布");
        Self::show_cache_path(ui, range_cache.as_deref());
        if self.range_job.is_some() {
            ui.spinner();
            ui.label("範囲データを取得中");
        } else if !self.range_status.is_empty() {
            ui.label(&self.range_status);
        }
        ui.checkbox(&mut self.show_range_zones, "取得済みの区画を地図に表示");
        if self.show_range_zones {
            ui.label("青は粗い区画（z5）、橙は詳細区画（z9）");
        }
        self.range_activity.ui(ui);
        ui.separator();
        if ui.add_enabled(
            !self.range_busy() && self.loading.is_none() && self.loading_surface.is_none(),
            egui::Button::new("範囲キャッシュを消去"),
        ).clicked() {
            if let Some(path) = range_cache {
                self.clear_range_cache(&ui.ctx().clone(), path);
            } else {
                self.range_clear_status = "範囲データの保存先がありません".into();
            }
        }
        if self.range_clear_job.is_some() {
            ui.spinner();
            ui.label("範囲キャッシュを消去中");
        } else if !self.range_clear_status.is_empty() {
            ui.label(&self.range_clear_status);
        }
        ui.separator();
        ui.heading("オンライン地図");
        Self::show_cache_path(ui, map_cache.as_deref());
        self.online_activity.lock().unwrap().ui(ui);
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let mut open = self.settings_open;
        egui::Window::new("設定")
            .id(egui::Id::new("viewer-settings"))
            .open(&mut open)
            .default_width(540.)
            .default_height(620.)
            .collapsible(false)
            .vscroll(true)
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (section, label) in [
                        (SettingsSection::Graphics, "描画"),
                        (SettingsSection::OnlineMap, "オンライン地図"),
                        (SettingsSection::Surface, "地表"),
                        (SettingsSection::Terrain, "地形"),
                        (SettingsSection::Points, "地点"),
                        (SettingsSection::Observer, "地点視点"),
                        (SettingsSection::Downloads, "ダウンロード管理"),
                    ] {
                        ui.selectable_value(&mut self.settings_section, section, label);
                    }
                });
                ui.separator();
                if self.settings_section != SettingsSection::Downloads
                    && ui.button("このタブを初期値に戻す").clicked()
                {
                    self.reset_settings_section();
                }
                ui.add_space(6.);
                match self.settings_section {
                    SettingsSection::Graphics => {
                        let mut changed = ui.checkbox(&mut self.haze.enabled, "霞を表示").changed();
                        changed |= ui.add_enabled(self.haze.enabled,
                            egui::Slider::new(&mut self.haze.strength, 0.0..=2.0).text("霞の強さ")).changed();
                        if ui.checkbox(&mut self.grid.enabled, "グリッドを表示").changed() {
                            self.grid.reference_y = self.grid.enabled.then_some(self.view.center[1]);
                            changed = true;
                        }
                        ui.add_enabled_ui(self.grid.enabled, |ui| {
                            egui::ComboBox::from_label("グリッド間隔")
                                .selected_text(format!("{} m", self.grid.spacing_m))
                                .show_ui(ui, |ui| {
                                    for spacing in [10, 25, 50, 100, 250, 500, 1000] {
                                        changed |= ui.selectable_value(
                                            &mut self.grid.spacing_m, spacing, format!("{spacing} m"),
                                        ).changed();
                                    }
                                });
                        });
                        changed |= ui.checkbox(&mut self.vsync, "垂直同期（VSync）を待つ").changed();
                        if changed {
                            self.save_graphics_settings();
                        }
                        if self.vsync != self.running_vsync {ui.label("垂直同期の変更は再起動後に反映されます。");}
                    }
                    SettingsSection::OnlineMap => {
                        ui.checkbox(&mut self.map_borders, "タイル境界を表示");
                        ui.checkbox(&mut self.map_level_colors, "タイルをレベル別に色分け");
                        ui.checkbox(&mut self.map_lod_animation, "レベル切り替えをアニメーション");
                        egui::ComboBox::from_label("拡大時の補間")
                            .selected_text(self.map_edge_filter.label())
                            .show_ui(ui, |ui| {
                                for mode in Interpolation::ALL {
                                    ui.selectable_value(&mut self.map_edge_filter, mode, mode.label());
                                }
                            });
                        ui.small("RGB全成分から輪郭方向を求め、細線と色の面境界を滑らかにつなぎます。地図の種類によらず同じ補間を使います。");
                        ui.strong("自動LOD");
                        let maximum = self.lod_slider_max();
                        lod_settings(ui, &mut self.lod, maximum);
                    }
                    SettingsSection::Surface => {
                        ui.checkbox(&mut self.surface_borders, "タイル境界を表示");
                        ui.checkbox(&mut self.surface_level_colors, "タイルをレベル別に色分け");
                        ui.checkbox(&mut self.surface_lod_animation, "レベル切り替えをアニメーション");
                        egui::ComboBox::from_label("拡大時の補間")
                            .selected_text(self.surface_edge_filter.label())
                            .show_ui(ui, |ui| {
                                for mode in Interpolation::ALL {
                                    ui.selectable_value(&mut self.surface_edge_filter, mode, mode.label());
                                }
                            });
                        ui.small("各レイヤーを個別に補間してから、収録された描画順で合成します。");
                        ui.strong("自動LOD");
                        let maximum = self.surface_lod_slider_max();
                        lod_settings(ui, &mut self.surface_lod, maximum);
                        ui.separator();
                        ui.strong("配色");
                        if self.surface_palette.menu(ui) {
                            for surface in &mut self.surfaces {
                                surface.palette = self.surface_palette;
                            }
                        }
                        if self.elevation.is_some() || self.surfaces.iter().any(surface::Surface::has_elevation_layer) {
                            ui.separator();
                            ui.strong("標高の陰影");
                            for surface in &mut self.surfaces {
                                surface.elevation_settings(ui);
                            }
                            if let Some(layer) = &mut self.elevation {
                                ui.push_id("standalone-elevation", |ui| {
                                    ui.strong("標高データ（比較用）");
                                    layer.display_settings(ui);
                                });
                            }
                        }
                    }
                    SettingsSection::Terrain => {
                        let before = self.terrain_display;
                        self.terrain_display.controls(ui, self.terrain.as_ref());
                        if self.terrain_display != before && let Some(terrain) = &mut self.terrain {
                            terrain.apply_display_settings(&self.terrain_display);
                        }
                    }
                    SettingsSection::Points => {
                        markers::legend(ui);
                        ui.checkbox(&mut self.show_point_shapes, "地点の形状を表示")
                            .on_hover_text("山域の境界、湖面と岸の輪郭、ダムの堤頂線を表示します。");
                        ui.checkbox(&mut self.show_point_names, "地点名を常時表示")
                            .on_hover_text("丸印の横に名前を表示します。重なる名前は省きます。");
                    }
                    SettingsSection::Downloads => self.download_settings(ui),
                    SettingsSection::Observer => {
                        if let Some(observer) = self.observer.as_mut() {
                            if !observer.from_pin {
                                ui.label(format!("地点標高 {:.1} m", observer.elevation));
                            }
                            if let Some(height) = observer.terrain_elevation {
                                ui.label(format!("表示地形の標高 {height:.1} m"));
                            } else {
                                ui.label("地形標高を取得中");
                            }
                        }
                        let mut height = self.observer.as_ref().map_or(self.observer_eye_offset, |o| o.eye_offset);
                        if ui.add(egui::Slider::new(&mut height, 0.5..=200.)
                            .clamping(egui::SliderClamping::Never)
                            .text("加算する高さ（m）")).changed() {
                            self.observer_eye_offset = height;
                            if let Some(observer) = &mut self.observer {
                                observer.camera_ground_elevation = None;
                                observer.eye_offset = height;
                            }
                        }
                        let mut degrees = self.observer.as_ref().map_or(self.observer_fov, |o| o.fov).to_degrees();
                        if ui.add(egui::Slider::new(&mut degrees, OBSERVER_MIN_FOV_DEGREES..=100.0)
                            .text("視野角（度）")).changed() {
                            self.observer_fov = degrees.to_radians();
                            if let Some(observer) = &mut self.observer {
                                observer.fov = self.observer_fov;
                            }
                        }
                        ui.label("左ドラッグ：位置を固定して見回す ／ 右ドラッグ：回転・傾き ／ ホイール：視野角 ／ Shift＋ホイール：高さ");
                    }
                }
                if matches!(self.settings_section, SettingsSection::Surface | SettingsSection::Terrain | SettingsSection::Points) {
                    self.coverage_settings(ui);
                }
            });
        self.settings_open = open;
    }

    fn new(ctx: &egui::Context, client: reqwest::blocking::Client, file: Option<PathBuf>) -> Self {
        appearance::install(ctx);
        install_japanese_font(ctx);
        let graphics = graphics_settings::Settings::load();
        let mut viewer = Self {
            photos: photos::List::default(),
            photo_overlay: None,
            photo_history: Default::default(),
            photo_blend: Default::default(),
            photo_export: Default::default(),
            settings_open: false,
            vsync: graphics.vsync,
            running_vsync: graphics.vsync,
            haze: graphics.haze,
            grid: graphics.grid,
            drag_anchor: None,
            drag_hit_job: None,
            drag_started_in_sky: false,
            drag_wait_delta: egui::Vec2::ZERO,
            settings_section: SettingsSection::default(),
            snapshot_frozen: false,
            snapshot_canvas: None,
            last_canvas_size: [800., 600.],
            performance: performance::Overlay::default(),
            frame_timings: performance::Timings::default(),
            snapshot_status: String::new(),
            snapshot_jobs: Vec::new(),
            snapshot_notice: None,
            operation_recording: None,
            operation_trace: None,
            operation_playback: None,
            operation_release_pending: false,
            observer: None,
            pin_height_job: None,
            map_pin_elevation: None,
            map_hit_job: None,
            pin_observer_pending_yaw: None,
            show_point_names: false,
            show_point_shapes: true,
            observer_height_job: None,
            terrain: None,
            terrain_overlay: None,
            terrain_capture: None,
            show_terrain: true,
            terrain_info: None,
            terrain_display: Default::default(),
            terrain_coverage_visibility: Default::default(),
            surface_coverage_defaults: Default::default(),
            flat_terrain: None,
            flat_loading: None,
            normal_window_size: DEFAULT_WINDOW_SIZE,
            normal_window_position: None,
            startup_expanded_rect: None,
            restore_normal_size: None,
            view: map::View {
                center: points::project(36.2, 138.3),
                zoom: 5.,
                orientation: map::Orientation::default(),
            },
            tiles: Vec::new(),
            map_source: map::Source::Gsi,
            map_levels: Vec::new(),
            lod: map::Lod::default(),
            surface_lod: map::Lod::default(),
            map_borders: false,
            map_level_colors: false,
            map_lod_animation: true,
            map_edge_filter: Interpolation::default(),
            surface_borders: false,
            surface_level_colors: false,
            surface_lod_animation: true,
            surface_edge_filter: Interpolation::default(),
            surface_palette: surface_palette::Palette::default(),
            lod_renderer: None,
            show_online_map: true,
            client,
            boundaries: Arc::default(),
            location_job: None,
            locations_pending: false,
            detail: point_detail::Detail::default(),
            points: None,
            show_point_markers: true,
            point_coverage_visibility: coverage::Visibility::default(),
            observer_eye_offset: DEFAULT_OBSERVER_EYE_OFFSET,
            observer_fov: DEFAULT_OBSERVER_FOV,
            tracks: Vec::new(),
            coverage_fit: None,
            list: point_list::PointList::default(),
            layer_list_height: None,
            selected: None,
            marker_popup: false,
            map_pin: None,
            loading: None,
            loading_from_drop: false,
            range_sources: Vec::new(),
            range_enabled: Default::default(),
            coarse_download_prompt: None,
            range_events: None,
            range_activity: Default::default(),
            online_activity: Default::default(),
            range_job: None,
            range_clear_job: None,
            range_queue: Default::default(),
            range_loading: None,
            range_displayed: Default::default(),
            range_status: String::new(),
            range_clear_status: String::new(),
            range_finished_at: None,
            range_bounds: None,
            show_range_zones: true,
            point_info: None,
            file_queue: Default::default(),
            surfaces: Vec::new(),
            elevation_preferences: surface::ElevationPreferences::default(),
            elevation: None,
            loading_surface: None,
            error: None,
            marks: Vec::new(),
            water_anchors: Default::default(),
            name_history: Default::default(),
            marker_mesh: None,
            marker_sprites: None,
            mark_view: None,
        };
        if let Some(file) = file {
            viewer.open(ctx, file);
        }
        viewer
    }

    fn restore_lod_animation_settings(&mut self, storage: Option<&dyn eframe::Storage>) {
        self.map_lod_animation = storage
            .and_then(|s| eframe::get_value(s, "map_lod_animation"))
            .unwrap_or(true);
        self.surface_lod_animation = storage
            .and_then(|s| eframe::get_value(s, "surface_lod_animation"))
            .unwrap_or(true);
    }

    fn lod_slider_max(&self) -> u32 {
        self.map_source.max_tile_zoom()
    }
    fn surface_lod_slider_max(&self) -> u32 {
        self.surfaces
            .iter()
            .filter_map(surface::Surface::max_visible_level)
            .max()
            .unwrap_or(map::MAX_ZOOM as u32)
    }

    fn track_window_geometry(&mut self, ctx: &egui::Context) {
        let (expanded, minimized, size, outer_rect, monitor_size) = ctx.input(|input| {
            let window = input.viewport();
            (
                window.maximized.unwrap_or(false) || window.fullscreen.unwrap_or(false),
                window.minimized.unwrap_or(false),
                window.inner_rect.map(|rect| rect.size()),
                window.outer_rect,
                window.monitor_size,
            )
        });
        // 最大化で起動したときは、最初の解除時に通常時の位置と大きさへ戻す。
        let restore = *self.restore_normal_size.get_or_insert(expanded);
        if restore && expanded && !minimized {
            self.startup_expanded_rect = outer_rect.or(self.startup_expanded_rect);
        }
        if expanded || minimized {
            return;
        }
        if restore {
            self.restore_normal_size = Some(false);
            let size = monitor_size.map_or(self.normal_window_size, |monitor| {
                self.normal_window_size.min(monitor)
            });
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
            if let (Some(position), Some(work_area)) = (
                self.normal_window_position,
                self.startup_expanded_rect.take(),
            ) {
                // モニター構成が変わっていた場合は、タイトルバーが見える位置だけを復元する。
                let title_bar = Rect::from_min_size(position, egui::vec2(size.x, 24.));
                if work_area.expand(16.).intersects(title_bar) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position));
                }
            }
        } else {
            if let Some(size) = size.filter(|size| size.is_finite() && size.x > 0. && size.y > 0.) {
                self.normal_window_size = size;
            }
            if let Some(rect) = outer_rect.filter(|rect| rect.min.is_finite()) {
                self.normal_window_position = Some(rect.min);
            }
        }
    }

    fn queue_files(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>, dropped: bool) {
        if paths.is_empty() {
            return;
        }
        if self.file_queue.is_empty() && self.loading.is_none() {
            self.error = None;
        }
        self.file_queue.extend(paths.into_iter().map(|path| (path, dropped)));
        ctx.request_repaint();
    }

    fn open_next_file(&mut self, ctx: &egui::Context) {
        if self.loading.is_some() || self.loading_surface.is_some() || self.coarse_download_prompt.is_some() {
            return;
        }
        while let Some((path, dropped)) = self.file_queue.pop_front() {
            if self.points.as_ref().is_some_and(|points| points.contains_path(&path)) {
                continue;
            }
            let previous = self.error.take();
            self.open(ctx, path);
            self.loading_from_drop = dropped;
            if self.error.is_none() {
                self.error = previous;
            }
            ctx.request_repaint();
            break;
        }
    }

    fn open(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.loading_from_drop = false;
        self.range_loading = None;
        if self.snapshot_frozen {
            self.resume_snapshot();
        }
        if path.file_name().is_some_and(|name| name == "tiles.json") {
            self.open_elevation(ctx, path);
            return;
        }
        let (send, receive) = mpsc::channel();
        let ctx = ctx.clone();
        self.loading = Some((path.clone(), receive));
        self.error = None;
        std::thread::spawn(move || {
            let result = read_file(path);
            let _ = send.send(result);
            ctx.request_repaint();
        });
    }

    fn open_elevation(&mut self, ctx: &egui::Context, path: PathBuf) {
        match elevation::Layer::open(path, ctx) {
            Ok(layer) => {
                if self.snapshot_frozen {
                    self.resume_snapshot();
                }
                self.elevation = Some(layer);
                self.coverage_fit = None;
                self.error = None;
            }
            Err(error) => self.error = Some(format!("標高データを開けません: {error:#}")),
        }
    }

    fn close_range_source(&mut self, key: &str) {
        self.range_sources.retain(|source| source.key != key);
        self.range_enabled.remove(key);
        self.range_displayed.remove(key);
        self.range_queue.retain(|(queued, _)| queued != key);
        if self.coarse_download_prompt.as_deref() == Some(key) {
            self.coarse_download_prompt = None;
        }
        if self.range_loading.as_ref().is_some_and(|(loading, _)| loading == key) {
            self.loading = None;
            self.range_loading = None;
        }
    }

    fn range_source_for_path(&self, path: &std::path::Path) -> Option<String> {
        self.range_displayed.iter().find(|(_, shown)| shown.as_path() == path)
            .map(|(key, _)| key.clone())
    }

    fn is_range_view_open(&self, path: &std::path::Path) -> bool {
        self.surfaces.iter().any(|surface| surface.file_path() == path)
            || self.terrain_info.as_ref().is_some_and(|info| info.file_path() == path)
    }

    fn range_source_enabled(&self, source: &range_data::Source) -> bool {
        if let Some(path) = self.range_displayed.get(&source.key) {
            if source.kind == "terrain" {
                if self.terrain_info.as_ref().is_some_and(|info| info.file_path() == path) {
                    return self.show_terrain;
                }
            } else if let Some(layer) = self.surfaces.iter().find(|layer| layer.file_path() == path) {
                return layer.enabled && (layer.has_enabled_layers() || layer.has_elevation_layer());
            }
        }
        self.range_enabled.get(&source.key).copied().unwrap_or(true)
    }

    fn show_coarse_download_prompt(&mut self, ctx: &egui::Context) {
        let Some(source) = self.coarse_download_prompt.as_ref().and_then(|key| {
            self.range_sources.iter().find(|source| &source.key == key)
        }) else {
            return;
        };
        let modal = egui::Modal::new(egui::Id::new("coarse-download-prompt")).show(ctx, |ui| {
            ui.heading("全国の粗いデータをダウンロードしますか？");
            ui.label(&source.label);
            ui.horizontal(|ui| {
                let later = ui.button("あとで").clicked();
                let download = ui.add_enabled(!self.range_busy(), egui::Button::new("ダウンロード")).clicked();
                (download, later)
            }).inner
        });
        let (download, later) = modal.inner;
        if download {
            let source = source.clone();
            self.coarse_download_prompt = None;
            self.start_range_download(ctx, vec![source], range_data::Selection::NationwideCoarse);
        } else if later || modal.should_close() {
            self.coarse_download_prompt = None;
        }
    }

    fn current_range(&self) -> [[f64; 2]; 2] {
        self.range_bounds.unwrap_or_else(|| {
            let [width, height] = self.last_canvas_size;
            self.view.area(Rect::from_min_size(Pos2::ZERO, egui::vec2(width, height)))
        })
    }

    fn range_busy(&self) -> bool {
        self.range_job.is_some() || self.range_clear_job.is_some() || !self.range_queue.is_empty()
    }

    fn clear_range_cache(&mut self, ctx: &egui::Context, cache: PathBuf) {
        if self.range_busy() || self.loading.is_some() || self.loading_surface.is_some() {
            return;
        }
        let count = self.surfaces.len();
        self.surfaces.retain(|surface| !surface.file_path().starts_with(&cache));
        if self.surfaces.is_empty() && count != 0 {
            self.show_online_map = true;
        }
        if self.terrain_info.as_ref().is_some_and(|info| info.file_path().starts_with(&cache)) {
            self.close_terrain();
        }
        self.range_displayed.clear();
        self.range_status.clear();
        self.range_clear_status.clear();
        let ctx = ctx.clone();
        let (send, receive) = mpsc::channel();
        self.range_clear_job = Some(receive);
        std::thread::spawn(move || {
            let _ = send.send(range_data::clear_cache(&cache));
            ctx.request_repaint();
        });
    }

    fn poll_range_clear(&mut self) {
        let Some(receiver) = &self.range_clear_job else { return };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err(anyhow::anyhow!("範囲キャッシュの消去が終了しました")),
        };
        self.range_clear_job = None;
        match result {
            Ok(()) => {
                self.range_activity.cache_cleared();
                self.range_clear_status = "範囲キャッシュを消去しました".into();
            }
            Err(error) => self.range_clear_status = format!("範囲キャッシュを消去できません: {error:#}"),
        }
    }

    fn start_range_download(
        &mut self,
        ctx: &egui::Context,
        sources: Vec<range_data::Source>,
        selection: range_data::Selection,
    ) {
        if self.range_busy() {
            return;
        }
        let sources: Vec<_> = sources.into_iter().filter(|source| {
            self.range_source_enabled(source) && source.needs_download(selection, &self.range_activity)
        }).collect();
        if sources.is_empty() {
            return;
        }
        let Some(root) = eframe::storage_dir(APP_ID) else {
            self.error = Some("範囲データの保存先がありません".into());
            return;
        };
        let root = root.join("range-data");
        let ctx = ctx.clone();
        let client = self.client.clone();
        let (send, receive) = mpsc::channel();
        let (events, range_events) = mpsc::channel();
        self.range_events = Some(range_events);
        self.range_job = Some(receive);
        self.range_status.clear();
        self.error = None;
        std::thread::spawn(move || {
            let result = (|| {
                let mut paths = Vec::new();
                for source in sources {
                    let result = source.acquire_reporting(&client, &root, selection, |event| {
                        let _ = events.send(event);
                        ctx.request_repaint();
                    });
                    let _ = events.send(source.inventory(&root));
                    if let Some(path) = result? {
                        paths.push((source.key, path));
                    }
                }
                Ok(paths)
            })();
            if let Err(error) = &result {
                let _ = events.send(range_progress::Event::Message(format!("範囲データを取得できません: {error:#}")));
            }
            let _ = send.send(result);
            ctx.request_repaint();
        });
    }

    fn poll_range_download(&mut self, ctx: &egui::Context) {
        if let Some(events) = &self.range_events {
            for event in events.try_iter() {
                self.range_activity.update(event);
            }
        }
        if let Some(receiver) = &self.range_job {
            let outcome = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(anyhow::anyhow!("範囲データの取得が終了しました"))),
                Err(mpsc::TryRecvError::Empty) => None,
            };
            if let Some(result) = outcome {
                self.range_job = None;
                self.range_finished_at = Some(std::time::Instant::now());
                match result {
                    Ok(paths) if paths.is_empty() => self.range_status = "取得対象の区画がありません".into(),
                    Ok(paths) => {
                        self.range_queue.extend(paths.into_iter().filter(|(key, _)| {
                            self.range_sources.iter().any(|source| &source.key == key)
                        }));
                        self.range_status = "範囲データを保存しました".into();
                    }
                    Err(error) => self.error = Some(format!("範囲データを取得できません: {error:#}")),
                }
            }
        }
        if self.loading.is_none() && self.loading_surface.is_none()
            && let Some((key, path)) = self.range_queue.pop_front()
        {
            self.open(ctx, path.clone());
            self.range_loading = Some((key, path));
        }
    }

    fn open_surface(&mut self, ctx: &egui::Context, path: PathBuf) {
        if self.snapshot_frozen {
            self.resume_snapshot();
        }
        let (send, receive) = mpsc::channel();
        let ctx = ctx.clone();
        self.loading_surface = Some(receive);
        self.error = None;
        std::thread::spawn(move || {
            let _ = send.send(surface::Source::open(path));
            ctx.request_repaint();
        });
    }

    fn poll_surface(&mut self, ctx: &egui::Context) {
        let Some(receiver) = &self.loading_surface else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("地表の読み込みが終了しました"))
            }
        };
        self.loading_surface = None;
        match result {
            Ok(source) => self.add_surface(ctx, source),
            Err(error) => self.error = Some(format!("{error:#}")),
        }
    }

    fn add_surface(&mut self, ctx: &egui::Context, source: surface::Source) {
        if self
            .surfaces
            .iter()
            .any(|surface| surface.same_file(&source))
        {
            return;
        }
        let mut surface = surface::Surface::new(ctx, source);
        surface.set_coverage_visibility(self.surface_coverage_defaults);
        surface.restore_elevation_preferences(&self.elevation_preferences);
        surface.palette = self.surface_palette;
        surface.fit = self.surfaces.is_empty() && self.terrain.is_none();
        surface.reveal = true;
        if surface.fit {
            self.show_online_map = false;
        }
        self.surfaces.push(surface);
    }

    fn poll_file(&mut self, ctx: &egui::Context, state: Option<&eframe::egui_wgpu::RenderState>) {
        let Some((path, receiver)) = &self.loading else {
            return;
        };
        let result = match receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err(anyhow::anyhow!("地点の読み込みが終了しました"))
            }
        };
        let path = path.clone();
        self.loading = None;
        let dropped = std::mem::take(&mut self.loading_from_drop);
        match result {
            Ok(OpenedFile::Range(source)) => {
                let cached_view = eframe::storage_dir(APP_ID).and_then(|root| {
                    let cache = root.join("range-data");
                    self.range_activity.update(source.inventory(&cache));
                    match source.cached_view(&cache) {
                        Ok(path) => path,
                        Err(error) => {
                            self.error = Some(format!("保存した範囲を開けません: {error:#}"));
                            None
                        }
                    }
                });
                if let Some(path) = cached_view {
                    if self.range_displayed.get(&source.key) != Some(&path) || !self.is_range_view_open(&path) {
                        self.range_queue.push_back((source.key.clone(), path));
                    }
                } else if dropped && source.has_coarse_sections() {
                    self.coarse_download_prompt = Some(source.key.clone());
                }
                if let Some(existing) = self.range_sources.iter_mut().find(|item| item.key == source.key) {
                    *existing = source;
                } else {
                    self.range_sources.push(source);
                }
            }
            Ok(OpenedFile::Snapshot(prepared)) => {
                if let Err(error) = self.restore_snapshot(ctx, state, *prepared) {
                    self.error = Some(format!("{error:#}"));
                }
            }
            Ok(OpenedFile::Terrain(path)) => {
                self.leave_observer();
                self.pin_height_job = None;
                if let Some(state) = state.cloned() {
                    let (send, receive) = mpsc::channel();
                    self.loading = Some((path.clone(), receive));
                    let ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let started = std::time::Instant::now();
                        let combined_surface = surface::Source::open(path.clone()).ok();
                        let result = yamamuki_terrain_view::TerrainView::new(&ctx, &state, path.clone())
                            .map(|view| {
                                let info = terrain_info::Info::new(&ctx, path);
                                OpenedFile::TerrainReady(Box::new(view), combined_surface, Box::new(info))
                            });
                        diagnostics::record(&format!(
                            "地形ファイルの表示準備: {:.2}ms",
                            started.elapsed().as_secs_f64() * 1000.
                        ));
                        let _ = send.send(result);
                        ctx.request_repaint();
                    });
                } else {
                    self.error = Some("地形表示にはGPU描画が必要です".into());
                }
            }
            Ok(OpenedFile::TerrainReady(view, combined_surface, terrain_info)) => {
                if let Some((key, _)) = self.range_loading.take() {
                    self.show_terrain = self.range_enabled.get(&key).copied().unwrap_or(true);
                    self.range_displayed.insert(key, path.clone());
                }
                let mut view = *view;
                self.terrain_info = Some(*terrain_info);
                if let Some(path) = self.terrain_overlay.take() {
                    self.open_surface(ctx, path);
                }
                if let Some(output) = self.terrain_capture.take() {
                    view.capture(output);
                    if std::env::var("YAMAMUKI_TERRAIN_CHECK_MAP").as_deref() == Ok("none") {
                        self.show_online_map = false;
                    }
                    self.view.center = points::project(35.3606, 138.7274);
                    self.view.zoom = std::env::var("YAMAMUKI_TERRAIN_CHECK_ZOOM")
                        .ok()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(10.5);
                    self.view.orientation = map::Orientation::default();
                    let tilt = std::env::var("YAMAMUKI_TERRAIN_CHECK_TILT")
                        .ok()
                        .and_then(|v| v.parse::<f32>().ok())
                        .unwrap_or(0.6);
                    self.view.orientation.orbit(egui::vec2(0., -tilt / 0.006));
                }
                self.terrain = Some(view);
                if let Some(source) = combined_surface {
                    self.add_surface(ctx, source);
                    self.show_online_map = false;
                }
            }
            Ok(OpenedFile::Surface(source)) => {
                if let Some((key, _)) = self.range_loading.take() {
                    let enabled = self.range_enabled.get(&key).copied().unwrap_or(true);
                    let previous = self.range_displayed.insert(key, path.clone());
                    if let Some(surface) = previous.as_ref().and_then(|previous| {
                        self.surfaces.iter_mut().find(|surface| surface.file_path() == previous)
                    }) {
                        if !surface.same_file(&source) {
                            let mut replacement = surface::Surface::new(ctx, source);
                            replacement.fit = false;
                            replacement.palette = self.surface_palette;
                            replacement.inherit_range_options(surface);
                            *surface = replacement;
                        }
                    } else {
                        let before = self.surfaces.len();
                        self.add_surface(ctx, source);
                        if self.surfaces.len() > before {
                            let surface = self.surfaces.last_mut().unwrap();
                            surface.fit = false;
                            surface.enabled = enabled;
                        }
                    }
                } else {
                    self.add_surface(ctx, source);
                }
            }
            Ok(OpenedFile::Track(mut track)) => {
                self.coverage_fit = Some(track.bounds);
                if let Some(existing) = self.tracks.iter_mut().find(|t| t.path == track.path) {
                    track.color = existing.color;
                    track.profile_open = existing.profile_open;
                    track.follow_terrain = existing.follow_terrain;
                    *existing = track;
                } else {
                    track.add(&mut self.tracks);
                }
            }
            Ok(OpenedFile::Points(points)) => {
                self.add_points(ctx, points);
            }
            Err(error) => {
                self.range_loading = None;
                let message = format!("{} を開けません。{error:#}", path.display());
                self.error = Some(match self.error.take() {
                    Some(previous) => format!("{previous}\n{message}"),
                    None => message,
                });
            }
        }
    }

    fn add_points(&mut self, ctx: &egui::Context, incoming: Points) {
        if let Some(points) = &mut self.points {
            if points.contains_path(&incoming.files[0].path) {
                return;
            }
            let mut indices = [self.selected, self.observer.as_ref().and_then(|o| o.point_index)]
                .map(|index| index.map(|i| points.source_index(i)));
            points.append(incoming);
            indices = indices.map(|source| source.and_then(|s| points.index_of_source(s)));
            self.selected = indices[0];
            if let Some(observer) = &mut self.observer {
                observer.point_index = indices[1];
            }
        } else {
            self.points = Some(incoming);
            self.show_point_markers = true;
            self.map_pin = None;
        }
        self.refresh_points(ctx);
    }

    fn close_point_file(&mut self, ctx: &egui::Context, file: usize) {
        let Some(points) = &mut self.points else { return };
        let first: usize = points.files[..file].iter().map(|f| f.count).sum();
        let end = first + points.files[file].count;
        let sources = [self.selected, self.observer.as_ref().and_then(|o| o.point_index)]
            .map(|index| index.map(|i| points.source_index(i)));
        if points.files.len() == 1 {
            self.points = None;
        } else {
            points.remove_file(file);
        }
        let [selected, origin] = sources.map(|source| {
            let source = source.filter(|s| !(first..end).contains(s))?;
            self.points.as_ref()?.index_of_source(
                if source < first { source } else { source - (end - first) },
            )
        });
        self.selected = selected;
        if let Some(observer) = &mut self.observer {
            // 元のファイルを閉じても視点の位置と標高は残す。
            observer.point_index = origin;
        }
        self.refresh_points(ctx);
    }

    fn refresh_points(&mut self, ctx: &egui::Context) {
        self.point_info = None;
        self.location_job = None;
        self.marker_popup = false;
        self.detail = point_detail::Detail::default();
        self.marks.clear();
        self.water_anchors.clear();
        self.name_history.clear();
        self.marker_mesh = None;
        self.marker_sprites = None;
        self.mark_view = None;
        let Some(points) = &self.points else {
            self.list = point_list::PointList::default();
            return;
        };
        self.list.update_files(points);
        self.locations_pending = true;
        ctx.request_repaint();
    }

    // 複数選択時は途中の地点集合ごとに行政区域を調べ直さない。
    fn lookup_locations(&mut self, ctx: &egui::Context) {
        self.locations_pending = false;
        let Some(points) = &self.points else { return };
        let coordinates: Vec<_> = (0..points.len()).map(|i| {
            let point = points.point(i);
            [point.longitude, point.latitude]
        }).collect();
        let (sender, receiver) = mpsc::channel();
        self.location_job = Some(receiver);
        let cache = Arc::clone(&self.boundaries);
        let client = self.client.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(cache.lookup(&client, &coordinates));
            ctx.request_repaint();
        });
    }

    fn active_terrain(&self) -> Option<&yamamuki_terrain_view::TerrainView> {
        if self.show_terrain && self.terrain.is_some() {
            self.terrain.as_ref()
        } else {
            self.flat_terrain.as_ref()
        }
    }
    fn active_terrain_mut(&mut self) -> Option<&mut yamamuki_terrain_view::TerrainView> {
        if self.show_terrain && self.terrain.is_some() {
            self.terrain.as_mut()
        } else {
            self.flat_terrain.as_mut()
        }
    }

    fn has_visible_elevation(&self) -> bool {
        (!self.snapshot_frozen && self.elevation.as_ref().is_some_and(elevation::Layer::visible))
            || self.surfaces.iter().any(surface::Surface::elevation_visible)
    }

    fn separates_water(&self) -> bool {
        // 水域より上に載る標高の描画があるフレームだけ、水域を最後に重ねる。
        self.has_visible_elevation()
    }
    fn select_map_pin(&mut self, ctx: &egui::Context, world: Option<[f64; 2]>) {
        self.map_pin = world;
        self.map_pin_elevation = None;
        self.pin_observer_pending_yaw = None;
        self.pin_height_job = world.and_then(|world| {
            self.terrain
                .as_ref()
                .filter(|_| self.show_terrain)
                .map(|terrain| (world, terrain.request_elevation(ctx, world)))
        });
    }
    fn enter_pin_observer(&mut self, ctx: &egui::Context, direction: Option<f64>) {
        let Some(world) = self.map_pin else {
            return;
        };
        // Exif は北から時計回り。カメラの yaw は視線と逆向きの軸を回す。
        let yaw = direction.map_or(self.view.orientation.angles().0, |degrees| {
            -degrees.to_radians()
        });
        if self.terrain.is_some() && self.show_terrain {
            if let Some((_, height)) = self.map_pin_elevation.filter(|(p, _)| *p == world) {
                self.enter_observer_at(world, height, true, Some(yaw));
            } else {
                self.pin_observer_pending_yaw = Some(yaw);
                if self.pin_height_job.is_none() {
                    self.pin_height_job = Some((
                        world,
                        self.terrain.as_ref().unwrap().request_elevation(ctx, world),
                    ));
                }
            }
        } else {
            self.enter_observer_at(world, 0., true, Some(yaw));
        }
    }
    fn receive_pin_elevation(&mut self) {
        let reply = self
            .pin_height_job
            .as_ref()
            .and_then(|(world, receiver)| receiver.try_recv().ok().map(|reply| (*world, reply)));
        if let Some((world, reply)) = reply {
            self.pin_height_job = None;
            if self.map_pin == Some(world) {
                match reply {
                    Ok(height) => {
                        self.map_pin_elevation = Some((world, height));
                        if let Some(yaw) = self.pin_observer_pending_yaw.take() {
                            self.enter_observer_at(world, height, true, Some(yaw));
                        }
                    }
                    Err(error) => {
                        self.pin_observer_pending_yaw = None;
                        self.error = Some(format!("選択座標の標高を取得できません: {error:#}"));
                    }
                }
            }
        }
    }
    fn focus_point(&mut self, ctx: &egui::Context, index: usize) {
        let Some(points) = &self.points else { return };
        self.selected = Some(index);
        if let Some(observer) = &mut self.observer {
            observer.start_turn(ctx);
        } else {
            let point = points.point(index);
            if let Some(area) = &point.area {
                self.coverage_fit = Some(area.bounds);
            } else {
                self.view.center = points::project(point.latitude, point.longitude);
            }
        }
    }

    fn enter_observer(&mut self) {
        let Some((world, elevation)) =
            self.selected
                .zip(self.points.as_ref())
                .and_then(|(index, points)| {
                    let point = points.point(index);
                    point
                        .elevation_m
                        .filter(|v| v.is_finite())
                        .map(|z| (points::project(point.latitude, point.longitude), z))
                })
        else {
            return;
        };
        if let Some(observer) = &mut self.observer {
            let previous = observer.point_index.zip(self.points.as_ref()).map(|(index, points)| {
                let point = points.point(index);
                points::project(point.latitude, point.longitude)
            });
            observer.world = observer_relocated_world(observer.world, previous, world);
            observer.from_pin = false;
            observer.point_index = self.selected;
            observer.elevation = elevation;
            observer.turn = None;
            observer.terrain_elevation = None;
            observer.camera_ground_elevation = None;
            observer.height_revision = None;
            self.observer_height_job = None;
            self.marker_popup = false;
            self.mark_view = None;
        } else {
            self.enter_observer_at(world, elevation, false, None);
        }
    }
    fn enter_observer_at(&mut self, world: [f64; 2], elevation: f64, from_pin: bool, yaw: Option<f64>) {
        let terrain = self.terrain.as_ref().filter(|_| self.show_terrain);
        self.water_anchors.clear();
        self.name_history.clear();
        self.observer = Some(Observer {
            turn: None,
            from_pin,
            point_index: if from_pin { None } else { self.selected },
            terrain_elevation: if terrain.is_none() {
                Some(0.)
            } else {
                from_pin.then_some(elevation)
            },
            camera_ground_elevation: None,
            height_revision: if from_pin {
                terrain.and_then(|t| t.elevation_revision(world))
            } else {
                None
            },
            world,
            elevation,
            eye_offset: self.observer_eye_offset,
            yaw: yaw.unwrap_or_else(|| self.view.orientation.angles().0),
            pitch: 0.,
            fov: self.observer_fov,
            panorama_aspect: 0.,
            saved_view: self.view,
            saved_height: terrain.map_or(0., |t| t.camera_height()),
        });
        self.map_pin = None;
        self.marker_popup = false;
        self.mark_view = None;
    }
    fn close_terrain(&mut self) {
        self.leave_observer();
        self.terrain = None;
        self.terrain_info = None;
        self.terrain_overlay = None;
        self.terrain_capture = None;
        self.mark_view = None;
        self.marker_mesh = None;
    }

    fn close_photo_view(&mut self) {
        if let Some(photo) = self.photo_overlay.take() {
            self.photo_blend = photo.view.blend;
        }
    }

    fn leave_observer(&mut self) {
        self.close_photo_view();
        self.observer_height_job = None;
        if let Some(observer) = self.observer.take() {
            self.water_anchors.clear();
            self.name_history.clear();
            self.view = observer.saved_view;
            if let Some(terrain) = self.terrain.as_mut() {
                terrain.restore_camera_height(observer.saved_height);
            }
            self.mark_view = None;
            self.marker_mesh = None;
        }
    }
    fn pan_overview(&mut self, rect: Rect, pointer: Pos2, delta: egui::Vec2) {
        if !self.drag_started_in_sky
            && self.drag_anchor.is_none()
            && self.drag_hit_job.is_some()
            && self.active_terrain().is_some()
        {
            // 押した画面のヒットが返る前に視点を動かすと、別の地形をつかんでしまう。
            self.drag_wait_delta += delta;
            return;
        }
        let delta = delta + std::mem::take(&mut self.drag_wait_delta);
        if let Some(anchor) = self.drag_anchor {
            // 球面では中心移動によって投影も変わるため、小さく反復して追従させる。
            for attempt in 0..3 {
                let center = self.view.center;
                let zoom = self.view.zoom;
                let (yaw, tilt) = self.view.orientation.angles();
                let after = self.active_terrain_mut().and_then(|terrain| {
                    terrain.set_map_camera(center, zoom, yaw, tilt, rect);
                    terrain.projection().world_at_height(rect, pointer, anchor.height)
                });
                let Some(after) = after else {
                    // 視線が地平線を越えたら、残りのドラッグは地図中心の縮尺で扱う。
                    self.drag_anchor = None;
                    if attempt == 0 {
                        self.view.pan(delta);
                    }
                    break;
                };
                let longitude_delta = (anchor.world[0] - after[0] + 0.5).rem_euclid(1.) - 0.5;
                self.view.center = [
                    (center[0] + longitude_delta).rem_euclid(1.),
                    (center[1] + anchor.world[1] - after[1]).clamp(0., 1.),
                ];
            }
        } else {
            // 空やヒットなしの場合は、待っていた移動量もまとめて適用する。
            self.drag_hit_job = None;
            if self.drag_started_in_sky {
                self.view.drag_sky(rect, delta);
            } else {
                self.view.pan(delta);
            }
        }
    }
    fn observer_anchor_angles(
        &mut self,
        rect: Rect,
        pointer: Pos2,
        anchor: yamamuki_terrain_view::Hit,
    ) -> Option<[f64; 2]> {
        let observer = self.observer.clone()?;
        let height = observer.height();
        let roll = self.photo_overlay.as_ref().map_or(0., |p| f64::from(p.roll).to_radians());
        let terrain = self.active_terrain_mut()?;
        terrain.set_rolled_observer_camera(
            observer.world,
            height,
            observer.yaw,
            observer.pitch,
            observer.fov,
            roll,
            observer.panorama_aspect > 0.,
            rect,
        );
        terrain.projection().observer_grab_angles(rect, anchor.world, anchor.height, pointer)
    }

    fn pan_observer(&mut self, rect: Rect, pointer: Pos2, delta: egui::Vec2) {
        // ドラッグ開始後に古い画面の読み戻しで視点が跳ねないよう、ここでつかむ位置を決める。
        self.drag_hit_job = None;
        let angles = self.drag_anchor.and_then(|hit| self.observer_anchor_angles(rect, pointer, hit));
        let Some(observer) = self.observer.as_mut() else { return };
        if let Some([yaw, pitch]) = angles {
            observer.yaw = yaw;
            observer.pitch = pitch;
        } else {
            // 地面の座標が取れないときも、空と同じ感度で見回せるようにする。
            self.drag_anchor = None;
            let radians_per_pixel = 2. * (observer.fov / 2.).tan() / f64::from(rect.height().max(1.));
            observer.yaw += f64::from(delta.x) * radians_per_pixel;
            observer.pitch = (observer.pitch - f64::from(delta.y) * radians_per_pixel).clamp(-1.5, 1.5);
        }
    }

    fn update_observer_turn(&mut self, ctx: &egui::Context, now: f64) {
        let Some(observer) = &mut self.observer else { return };
        let Some(turn) = observer.turn else { return };
        let Some((index, points)) = self.selected.zip(self.points.as_ref())
            .filter(|(i, _)| Some(*i) != observer.point_index && self.photo_overlay.is_none())
        else {
            observer.turn = None;
            return;
        };
        if observer.terrain_elevation.is_none() {
            return;
        }
        let Some([yaw, pitch]) = observer.target_angles(points.point(index), self.show_terrain && self.terrain.is_some()) else {
            observer.turn = None;
            return;
        };
        let t = ((now - turn.start) / 0.35).clamp(0., 1.);
        let fraction = t * t * (3. - 2. * t);
        let delta = yaw - turn.yaw;
        observer.yaw = turn.yaw + delta.sin().atan2(delta.cos()) * fraction;
        observer.pitch = turn.pitch + (pitch - turn.pitch) * fraction;
        if t >= 1. {
            observer.turn = None;
        } else {
            ctx.request_repaint();
        }
    }

    fn update_observer_height(&mut self, ctx: &egui::Context) {
        if !self.show_terrain || self.terrain.is_none() {
            self.observer_height_job = None;
            if let Some(observer) = self.observer.as_mut() {
                observer.terrain_elevation = Some(0.);
                observer.camera_ground_elevation = None;
                observer.height_revision = None;
            }
            return;
        }
        let reply = self
            .observer_height_job
            .as_ref()
            .and_then(|(world, revision, receiver)| {
                receiver
                    .try_recv()
                    .ok()
                    .map(|reply| (*world, *revision, reply))
            });
        if let Some((world, revision, reply)) = reply {
            self.observer_height_job = None;
            if let Some(observer) = self
                .observer
                .as_mut()
                .filter(|observer| observer.world == world)
            {
                match reply {
                    Ok(height) => {
                        observer.update_terrain_elevation(height, revision);
                    }
                    Err(error) => {
                        self.error = Some(format!("地形標高を取得できません: {error:#}"));
                        self.leave_observer();
                    }
                }
            }
        }
        if let (Some(observer), Some(terrain)) = (self.observer.as_ref(), self.terrain.as_ref()) {
            let revision = terrain.elevation_revision(observer.world);
            if self.observer_height_job.is_none()
                && (observer.terrain_elevation.is_none() || observer.height_revision != revision)
            {
                self.observer_height_job = Some((
                    observer.world,
                    revision,
                    terrain.request_elevation(ctx, observer.world),
                ));
            }
        }
    }
    fn paint_base(
        &mut self,
        ui: &egui::Ui,
        painter: &egui::Painter,
        water_painter: Option<&egui::Painter>,
        rect: Rect,
        view: map::View,
        dragging: bool,
        state: Option<&eframe::egui_wgpu::RenderState>,
        material_pass: usize,
        zoom_override: Option<f64>,
    ) -> (bool, bool) {
        let ctx = ui.ctx();
        let lod_zoom = zoom_override.unwrap_or_else(|| {
            terrain_material::lod_zoom(self.view.zoom, view.zoom, material_pass)
        });
        // 初期準備中の平面プレビューは既存の地図を先に出す。通常表示と、
        // 元タイルの受け渡しでは選択した補間を使い、不要な2Dコンパイルを行わない。
        let preparing_flat_preview = material_pass == 0 && self.flat_loading.is_some();
        let visibility = if material_pass != 0 {
            self.active_terrain().map(|t| t.projection())
        } else {
            None
        };
        let fade_backend = state.filter(|_| !preparing_flat_preview).map(|state| {
            let renderer = self
                .lod_renderer
                .get_or_insert_with(|| lod_fade::Renderer::new(state));
            (state, &*renderer)
        });
        let failed = if self.show_online_map {
            if let Some(index) = self
                .tiles
                .iter()
                .position(|tiles| tiles.source == self.map_source)
            {
                self.tiles.swap(0, index);
            } else {
                self.tiles.truncate(1);
                self.tiles.insert(
                    0,
                    map::Tiles::new(ctx, self.client.clone(), self.map_source, self.online_activity.clone()),
                );
            }
            self.tiles[0].borders = self.map_borders;
            self.tiles[0].level_colors = self.map_level_colors;
            self.tiles[0].visibility = visibility;
            self.tiles[0].animate_lod = self.map_lod_animation;
            self.tiles[0].edge_filter = self.map_edge_filter;
            self.tiles[0].select_material_pass(material_pass);
            self.tiles[0].paint(
                ui,
                painter,
                rect,
                &view,
                dragging,
                self.map_source
                    .selected_tile_zoom(lod_zoom, self.lod, &self.map_levels),
                lod_zoom,
                fade_backend,
            )
        } else {
            false
        };
        let mut has_base = self.show_online_map;
        let mut water_ready = true;
        for surface in self.surfaces.iter_mut().filter(|surface| surface.enabled) {
            surface.borders = self.surface_borders;
            surface.level_colors = self.surface_level_colors;
            surface.animate_lod = self.surface_lod_animation;
            surface.edge_filter = self.surface_edge_filter;
            surface.select_material_pass(material_pass);
            water_ready &= surface.paint_layers(
                ui,
                painter,
                water_painter,
                rect,
                &view,
                dragging,
                has_base,
                fade_backend,
                self.surface_lod,
                lod_zoom,
            );
            has_base |= surface.has_enabled_layers();
        }
        (failed, water_ready)
    }
    fn scenery_target(&self) -> Option<usize> {
        let observer = self.observer.as_ref()?;
        self.selected.filter(|&index| {
            self.photo_overlay.is_none()
                && Some(index) != observer.point_index
                && self.list.matches(index)
                && self.points.as_ref().is_some_and(|p| p.file(index).enabled)
        })
    }

    fn terrain_base(
        &mut self,
        ui: &egui::Ui,
        state: Option<&eframe::egui_wgpu::RenderState>,
        rect: Rect,
        dragging: bool,
    ) -> bool {
        let Some(state) = state else {
            return false;
        };
        let show = self.photo_overlay.as_ref().filter(|_| self.observer.is_some())
            .map_or(self.show_point_markers, |photo| photo.names);
        let target = self.scenery_target();
        let mut landmarks = Vec::new();
        let mut shapes = Vec::new();
        let mut focus = None;
        if let Some(points) = self.points.as_ref().filter(|_| show) {
            for &index in &points.landmark_indices {
                if !points.file(index).enabled || !self.list.matches(index) {
                    continue;
                }
                let point = points.point(index);
                if self.show_point_shapes
                    && let (Some(samples), Some(elevation)) = (&point.label_samples, point.elevation_m)
                {
                    shapes.push(yamamuki_terrain_view::ShapeLayer {
                        shape: Arc::clone(&samples.shape),
                        elevation: shape_elevation(elevation, self.show_terrain && self.terrain.is_some()),
                        selected: self.selected == Some(index),
                    });
                }
                if let Some(building) = point.landmark() {
                    if Some(index) == target {
                        focus = Some(landmarks.len());
                    }
                    landmarks.push(building);
                }
            }
        }
        let terrain = self.active_terrain_mut().unwrap();
        terrain.set_point_shapes(shapes);
        terrain.set_landmarks(landmarks, focus);
        let haze = if self.haze.enabled {
            self.haze.strength
        } else {
            0.
        };
        self.active_terrain_mut().unwrap().set_haze_strength(haze);
        if self.active_terrain().unwrap().level_colors() {
            self.active_terrain_mut()
                .unwrap()
                .set_materials([None, None, None]);
            return false;
        }
        let enabled = self.show_online_map
            || self
                .surfaces
                .iter()
                .any(|s| s.enabled && s.has_enabled_layers())
            || self.has_visible_elevation();
        if !enabled {
            self.active_terrain_mut()
                .unwrap()
                .set_materials([None, None, None]);
            return false;
        }
        // これはタイル取得の座標系だけで、画像へのラスタライズは行わない。
        let size = rect.width().max(rect.height()).max(1.);
        let material_rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(size, size));
        let density = self
            .surfaces
            .iter()
            .filter(|s| s.enabled)
            .filter_map(|s| s.material_max_zoom(self.surface_lod))
            .chain(self.show_online_map.then(|| {
                self.map_source
                    .selected_tile_zoom(f64::MAX, self.lod, &self.map_levels) as f64
            }))
            .max_by(f64::total_cmp)
            .unwrap_or(18.);
        let minimum_span = terrain_material::minimum_span(size as f64, density);
        // 俯瞰でも広域の中景一枚からLODを決めず、投影密度に応じた距離帯を使う。
        let areas: Vec<([f64; 4], Option<f64>)> = self
            .active_terrain()
            .unwrap()
            .projected_material_regions(rect, minimum_span)
            .into_iter()
            .map(|(area, zoom)| (area, Some(zoom)))
            .collect();
        let mut batches = vec![Vec::new(); areas.len()];
        let mut water_batches = vec![Vec::new(); areas.len()];
        let separate_water = self.separates_water()
            || self.surfaces.iter().any(surface::Surface::has_elevation_layer);
        let mut failed = false;
        let mut water_ready = true;
        let mut elevation_extent: Option<[f64; 4]> = None;
        // 近景を先に取得し、粗い背景から詳細へ重ねる。
        for i in (1..areas.len()).chain(std::iter::once(0)) {
            let (area, zoom) = areas[i];
            let parts = self.active_terrain().unwrap().material_parts(area);
            for (part, area) in parts.into_iter().enumerate() {
                if self.has_visible_elevation() {
                    elevation_extent = Some(elevation_extent.map_or(area, |old| [
                        old[0].min(area[0]), old[1].min(area[1]), old[2].max(area[2]), old[3].max(area[3]),
                    ]));
                }
                let view = terrain_material::map_view(area, size as f64);
                let layer = egui::LayerId::new(
                    egui::Order::Background,
                    egui::Id::new(("terrain-material", i, part)),
                );
                let painter = egui::Painter::new(ui.ctx().clone(), layer, material_rect);
                let water_painter = separate_water.then(|| egui::Painter::new(
                    ui.ctx().clone(),
                    egui::LayerId::new(egui::Order::Background, egui::Id::new(("terrain-water", i, part))),
                    material_rect,
                ));
                let (base_failed, base_water_ready) = self.paint_base(
                    ui,
                    &painter,
                    water_painter.as_ref(),
                    material_rect,
                    view,
                    dragging,
                    Some(state),
                    (i + 1) * 3 + part,
                    zoom,
                );
                failed |= base_failed;
                water_ready &= base_water_ready;
                let shapes = ui.ctx().graphics_mut(|graphics| {
                    let list = graphics.entry(layer);
                    let shapes = list.all_entries().cloned().collect::<Vec<_>>();
                    *list = Default::default();
                    shapes
                });
                let [a, b] = view.area(material_rect);
                // 背景は最遠景だけに置く。近・中景の矩形で元タイルを隠さない。
                if i == 0 {
                    batches[i].push(yamamuki_terrain_view::direct_material::Quad {
                        bounds: [a[0], a[1], b[0], b[1]],
                        uv: [lod_fade::FULL_UV; 2],
                        textures: [None, None],
                        amount: 1.,
                        tint: appearance::CANVAS.to_array().map(|v| f32::from(v) / 255.),
                        shade: false,
                        gamma_shade: false,
                        opaque: false,
                        surface: None,
                        edge_filter: Interpolation::Bilinear,
                        border: false,
                        elevation: None,
                    });
                }
                batches[i].extend(terrain_material::collect(
                    ui.ctx(),
                    state,
                    self.lod_renderer.as_ref().unwrap(),
                    shapes,
                    &view,
                    material_rect,
                ));
                if let Some(painter) = water_painter {
                    let shapes = ui.ctx().graphics_mut(|graphics| {
                        let list = graphics.entry(painter.layer_id());
                        let shapes = list.all_entries().cloned().collect::<Vec<_>>();
                        *list = Default::default();
                        shapes
                    });
                    water_batches[i].extend(terrain_material::collect(
                        ui.ctx(), state, self.lod_renderer.as_ref().unwrap(), shapes, &view, material_rect,
                    ));
                }
            }
        }
        // 全範囲で使うタイルを同じフレームとして保護し、最後に一度だけ整理する。
        if self.show_online_map {
            if let Some(tiles) = self.tiles.first_mut() {
                tiles.finish_material_frame();
            }
        }
        for surface in self.surfaces.iter_mut().filter(|surface| surface.enabled) {
            surface.finish_material_frame();
        }
        let mut commands: Vec<_> = std::iter::once(0)
            .chain((1..batches.len()).rev())
            .flat_map(|i| std::mem::take(&mut batches[i]))
            .collect();
        // 別描画の水域が届くまでは、従来の合成済みの水域を標高色で覆わない。
        if let Some(area) = elevation_extent.filter(|_| water_ready) {
            let view = terrain_material::map_view(area, size as f64);
            let mut has_base = self.show_online_map;
            for surface in self.surfaces.iter_mut().filter(|surface| surface.enabled) {
                has_base |= surface.has_enabled_layers();
                commands.extend(surface.elevation_materials(
                    material_rect, &view, state, self.surface_lod, self.view.zoom, has_base,
                ));
            }
            if !self.snapshot_frozen && let Some(layer) = self.elevation.as_mut() {
                commands.extend(layer.materials(
                    material_rect, &view, state, self.surface_lod, self.view.zoom, has_base,
                ));
            }
        }
        let mut water: Vec<_> = std::iter::once(0)
            .chain((1..water_batches.len()).rev())
            .flat_map(|i| std::mem::take(&mut water_batches[i]))
            .collect();
        // ファイルごとに水域をまとめ、粗い水域を描く前の背景を全距離帯で共有する。
        water.sort_by_key(|quad| (quad.surface.is_none(), quad.surface.as_ref().map(|s| s.group)));
        commands.extend(water);
        self.active_terrain_mut()
            .unwrap()
            .set_direct_materials(commands);
        failed
    }

    fn paint_markers(
        &mut self,
        ui: &egui::Ui,
        painter: &egui::Painter,
        rect: Rect,
        pointer: Option<Pos2>,
        clicked: bool,
    ) -> bool {
        let photo = self.photo_overlay.as_ref().filter(|_| self.observer.is_some());
        if !photo.map_or(self.show_point_markers, |p| p.names) {
            self.water_anchors.clear();
            self.name_history.clear();
            return false;
        }
        let Some(points) = &self.points else {
            return false;
        };
        let view = self.view;
        let projection = self.active_terrain().map(|t| t.projection());
        let height = |index| {
            let point = points.point(index);
            if let Some(b) = point.landmark() {
                Some(b.summit())
            } else if point.label_samples.is_some() {
                // 起伏のある地形のときは下の GPU 照会で投影する。
                Some(0.)
            } else if photo.is_some() {
                point.elevation_m.filter(|v| v.is_finite())
            } else {
                Some(2.)
            }
        };
        let screen = |mark: points::Mark| {
            projection.as_ref().map_or_else(
                || view.screen(rect, mark.world),
                |p| height(mark.index).and_then(|h| p.screen(rect, mark.world, h))
                    .unwrap_or(egui::pos2(f32::INFINITY, f32::INFINITY)),
            )
        };
        let terrain_pending = self.show_terrain && self.terrain.is_some();
        let current = (self.view, rect, self.selected);
        let view_changed = self.mark_view != Some(current);
        if view_changed {
            self.marker_mesh = None;
            // 地上視点では俯瞰地図の範囲外にある遠方の山も画面に入る。
            let area = if projection.is_some() {
                points.bounds
            } else {
                self.view.area(rect)
            };
            let marks = points.filtered_marks(area, self.view.scale(), self.list.prefix());
            let project = projection.is_some()
                || self.view.orientation != map::Orientation::default()
                || photo.is_some();
            self.marks = markers::prepare(
                marks, points.len(), self.selected, &points.landmark_indices,
                terrain_pending, |mark| !project || rect.contains(screen(mark)),
            );
            self.mark_view = Some(current);
        }
        let target = self.scenery_target();
        let mut hidden_target = None;
        let mut visible_marks = if terrain_pending {
            Vec::new()
        } else {
            self.marks.clone()
        };
        let mut projected = std::collections::HashMap::new();
        if self.show_terrain {
            if let Some(terrain) = self.terrain.as_ref() {
                let mut queries = self
                    .marks
                    .iter()
                    .map(|mark| {
                        let [x, y] = mark.world;
                        let point = points.point(mark.index);
                        if point.label_samples.as_ref().is_some_and(|s| s.is_lake())
                            && let Some(z) = point.elevation_m
                        {
                            return [x, y, z, if Some(mark.index) == target { 4. } else { 3. }];
                        }
                        if Some(mark.index) == target {
                            return point_list::list_elevation(point)
                                .map_or([x, y, 0., -1.], |z| [x, y, z, 2.]);
                        }
                        if point.label_samples.is_some() && let Some(z) = point.elevation_m {
                            return [x, y, z, 1.];
                        }
                        match point.landmark() {
                            Some(b) => [x, y, b.summit(), 1.],
                            None => [x, y, 0., 0.],
                        }
                    })
                    .collect::<Vec<_>>();
                // 代表点と表示候補を一度に照会し、表示位置だけを置き換える。
                let mut ranges = Vec::new();
                if photo.is_none() {
                    for (i, mark) in self.marks.iter().enumerate().filter(|(_, m)| m.matched) {
                        let point = points.point(mark.index);
                        if let (Some(samples), Some(z)) = (&point.label_samples, point.elevation_m) {
                            // 全国の格子点を展開する前に、視野に入らない輪郭を除く。
                            // 代表点は上で照会済みなので地点と結果の対応は変わらない。
                            if projection.as_ref().is_some_and(|p| !p.shape_in_view(&samples.shape)) {
                                continue;
                            }
                            // 俯瞰で小さく映る施設は、表示位置の照会だけ粗くする。
                            let scale = if self.observer.is_none() && self.selected != Some(mark.index) {
                                projection.as_ref().and_then(|p| {
                                    p.screen_with_scale(rect, mark.world, z).map(|(_, scale)| scale)
                                })
                            } else {
                                None
                            };
                            let start = queries.len();
                            let kind = if samples.is_lake() { 3. } else { 1. };
                            let samples = samples.candidates(scale);
                            queries.extend(samples.positions.iter().map(|&[x, y]| [x, y, z, kind]));
                            ranges.push((i, samples, start..queries.len()));
                        }
                    }
                }
                let mut anchors = std::collections::HashMap::new();
                if let Some(mut result) = terrain.marker_projection_with_candidates(
                    painter.ctx(), &queries, self.marks.len(),
                ) {
                    for (i, samples, range) in ranges {
                        let index = self.marks[i].index;
                        let previous = self.water_anchors.get(&index).copied();
                        let anchor = samples.anchor(
                            result.get(range),
                            [rect.width(), rect.height()],
                            previous,
                            |world| {
                                let z = queries[i][2];
                                let pos = projection.as_ref()?.screen(rect, world, z)?;
                                rect.contains(pos).then(|| {
                                    let uv = (pos - rect.min) / rect.size();
                                    [uv.x, uv.y, z as f32, 1.]
                                })
                            },
                        );
                        if let Some((world, hit)) = anchor {
                            anchors.insert(index, world);
                            result[i] = hit;
                        }
                    }
                    self.water_anchors = anchors;
                    visible_marks = self
                        .marks
                        .iter()
                        .zip(result)
                        .filter_map(|(mark, value)| {
                            let position = egui::pos2(
                                rect.left() + value[0] * rect.width(),
                                rect.top() + value[1] * rect.height(),
                            );
                            if !position.is_finite() || !rect.contains(position) {
                                return None;
                            }
                            if value[3] < 0.5 {
                                if value[3] < 0. && Some(mark.index) == target {
                                    hidden_target = Some((position, mark.index));
                                }
                                return None;
                            }
                            let world = self.water_anchors.get(&mark.index).copied().unwrap_or(mark.world);
                            projected.insert(mark.index, (position, world, f64::from(value[2])));
                            Some(*mark)
                        })
                        .collect();
                    visible_marks = markers::displayed(visible_marks, points.len(), self.selected, &points.landmark_indices);
                }
                self.marker_mesh = None;
            }
        }
        let screen = |mark: points::Mark| {
            projected
                .get(&mark.index)
                .map(|v| v.0)
                .unwrap_or_else(|| screen(mark))
        };
        if let Some(photo) = photo {
            visible_marks.retain(|mark| photo.contains(rect.intersect(painter.clip_rect()), screen(*mark)));
        }
        let marks = visible_marks.as_slice();
        let count = self.list.visible_count();
        if !marks.is_empty() {
            let sprites = markers::Sprites::update(
                &mut self.marker_sprites,
                painter.ctx(),
                self.view.zoom,
                count,
            );
            if self
                .marker_mesh
                .as_ref()
                .is_none_or(|mesh| mesh.texture_id != sprites.texture_id())
            {
                let positions = markers::in_paint_order(marks, self.selected).filter_map(|mark| {
                    let position = screen(*mark);
                    (position.is_finite() && rect.expand(32.).contains(position)).then_some((
                        position,
                        mark.matched,
                        self.selected == Some(mark.index),
                        points.point(mark.index).kind(),
                    ))
                });
                self.marker_mesh = Some(Arc::new(sprites.mesh(positions, marks.len())));
            }
            if let Some(mesh) = &self.marker_mesh {
                painter.add(egui::Shape::mesh(Arc::clone(mesh)));
            }
        }

        let hidden = hidden_target.map(|(position, index)| {
            Self::paint_hidden_target(
                painter, rect, position, &points.point(index).name, points.point(index).kind(), self.view.zoom, count,
            )
        });
        if photo.is_some() || self.show_point_names {
            let clip = rect.intersect(painter.clip_rect());
            let overview = self.observer.is_none() && photo.is_none();
            let layout = |anchor: name_history::Anchor, position: Pos2| {
                if !clip.contains(position) {
                    return None;
                }
                let point = points.point(anchor.index);
                let movable = overview && point.area.is_some();
                let galley = painter.layout_no_wrap(
                    point.name.clone(),
                    egui::FontId::proportional(13.),
                    if movable { area_labels::INK } else { appearance::INK },
                );
                let label = name_history::Label::new(anchor, position, galley, photo.is_some());
                // 山域名は移動先の矩形で画面内に収まるか調べる。
                (movable || (rect.intersects(label.rect)
                    && (photo.is_none() || rect.contains_rect(label.rect))))
                    .then_some(label)
            };
            let mut current = Vec::new();
            let mut areas = Vec::new();
            let mut occupied: Vec<_> = hidden.into_iter().collect();
            for mark in markers::in_paint_order(marks, self.selected).rev() {
                if occupied.len() >= name_history::LIMIT {
                    break;
                }
                let position = screen(*mark);
                if !clip.contains(position) {
                    continue;
                }
                let index = mark.index;
                let (world, height) = projected.get(&index)
                    .map(|v| (v.1, v.2))
                    .unwrap_or_else(|| (mark.world, height(index).unwrap_or(0.)));
                let anchor = name_history::Anchor { index, world, height };
                let Some(label) = layout(anchor, position) else { continue };
                if overview && let Some(area) = &points.point(index).area {
                    let priority = (self.selected == Some(index), mark.matched, area.priority);
                    areas.push((priority, area.as_ref(), label));
                } else if !occupied.iter().any(|other| other.intersects(label.rect)) {
                    occupied.push(label.rect);
                    current.push(label);
                }
            }
            // 保存する写真には、直前の画面から一時的に残した名前を含めない。
            let mut export = name_history::History::default();
            let history = if self.photo_export.requested() {
                &mut export
            } else {
                &mut self.name_history
            };
            let now = painter.ctx().input(|i| i.time);
            let delay = history.update(now, current, self.selected, hidden, |mut anchor| {
                let position = if let Some(&(pos, world, height)) = projected.get(&anchor.index) {
                    anchor.world = world;
                    anchor.height = height;
                    pos
                } else if let Some(p) = &projection {
                    p.screen(rect, anchor.world, anchor.height)?
                } else {
                    view.screen(rect, anchor.world)
                };
                layout(anchor, position)
            });
            if let Some(delay) = delay {
                painter.ctx().request_repaint_after(std::time::Duration::from_secs_f64(delay));
            }
            // 猶予中の山名も確定してから、残った空きに山域名を置く。
            let available = name_history::LIMIT
                .saturating_sub(history.labels.len() + usize::from(hidden.is_some()));
            if !areas.is_empty() && available > 0 {
                areas.sort_by_key(|(priority, _, _)| std::cmp::Reverse(*priority));
                let markers = marks.iter().map(|mark| {
                    let (radius, _, stroke) = markers::style(
                        view.zoom,
                        mark.matched,
                        count,
                        self.selected == Some(mark.index),
                        points.point(mark.index).kind(),
                    );
                    Rect::from_center_size(screen(*mark), egui::Vec2::splat(2. * radius + stroke.width))
                });
                let obstacles = history.labels.iter().map(|l| l.rect).chain(hidden).chain(markers);
                history.areas = area_labels::place(
                    clip,
                    obstacles,
                    &history.areas,
                    areas.into_iter().map(|(_, area, label)| (area, label)),
                    available,
                    |anchor, pos| match &projection {
                        Some(p) => p.world_at_height(rect, pos, anchor.height),
                        None => Some(view.world_at(rect, pos)),
                    },
                );
            } else {
                history.areas.clear();
            }
            for label in history.labels.iter().chain(&history.areas) {
                if photo.is_some() {
                    painter.line_segment([label.position, label.rect.center_bottom()], (1.5, Color32::WHITE));
                    self.photo_export.label(label.position, label.galley.text());
                }
                painter.rect_filled(label.rect, 2., Color32::from_white_alpha(210));
                painter.galley(label.rect.shrink(2.).min, Arc::clone(&label.galley), appearance::INK);
            }
        } else {
            self.name_history.clear();
        }
        let hovered = pointer.and_then(|pointer| {
            markers::in_paint_order(marks, self.selected)
                .rev()
                .find(|mark| {
                    let position = screen(**mark);
                    let (radius, _, stroke) = markers::style(
                        self.view.zoom,
                        mark.matched,
                        count,
                        self.selected == Some(mark.index),
                        points.point(mark.index).kind(),
                    );
                    pointer.distance_sq(position) <= (radius + stroke.width / 2.).powi(2)
                })
                .copied()
        });
        if clicked {
            self.marker_popup = hovered.is_some();
            if let Some(mark) = hovered {
                self.selected = Some(mark.index);
                if self.observer.is_none() && let Some(area) = &points.point(mark.index).area {
                    self.coverage_fit = Some(area.bounds);
                }
                if let Some(observer) = &mut self.observer {
                    observer.start_turn(painter.ctx());
                }
                if self.list.clear_filter_to_reveal(points, mark.index) {
                    self.mark_view = None;
                }
                self.list.reveal(points, mark.index);
            }
            painter.ctx().request_repaint();
        }
        if self.marker_popup
            && (self.observer.is_none() || hovered.is_some_and(|m| Some(m.index) == self.selected))
            && let Some(index) = self
                .selected
                .filter(|index| marks.iter().any(|mark| mark.index == *index))
        {
            let point = points.point(index);
            let world = points::project(point.latitude, point.longitude);
            let position = projected
                .get(&index)
                .map(|v| v.0)
                .unwrap_or_else(|| view.screen(rect, world));
            if rect.contains(position) {
                let mut elevation = point.elevation_label();
                if let Some(label) = point.lake_label.as_deref() {
                    elevation.push('\n');
                    elevation.push_str(label);
                }
                if Self::paint_marker_label(
                    painter,
                    rect,
                    position,
                    format!(
                        "{}\n{}\n{}　ID {}",
                        self.observer.as_ref().map_or_else(
                            || point.name.clone(),
                            |observer| {
                                observer_point_hover(
                                    &point.name,
                                    observer.world,
                                    [point.latitude, point.longitude],
                                    self.list.location_label(index),
                                )
                            }
                        ),
                        coordinate_label([point.latitude, point.longitude]),
                        elevation,
                        point.id
                    ),
                    Some((ui, MarkerPopup::Point([point.latitude, point.longitude]))),
                ) {
                    self.marker_popup = false;
                    return true;
                }
            }
        }
        if let Some(mark) = hovered.filter(|m| !self.marker_popup || Some(m.index) != self.selected)
        {
            Self::paint_marker_label(
                painter,
                rect,
                screen(mark),
                {
                    let point = points.point(mark.index);
                    self.observer.as_ref().map_or_else(
                        || point.name.clone(),
                        |observer| {
                            observer_point_hover(
                                &point.name,
                                observer.world,
                                [point.latitude, point.longitude],
                                self.list.location_label(mark.index),
                            )
                        },
                    )
                },
                None,
            );
        }
        clicked && hovered.is_some()
    }

    fn paint_hidden_target(
        painter: &egui::Painter, rect: Rect, position: Pos2, name: &str, kind: points::PointKind, zoom: f64, count: usize,
    ) -> Rect {
        let (radius, fill, mut stroke) = markers::style(zoom, true, count, true, kind);
        stroke.color = stroke.color.gamma_multiply(0.42);
        painter.circle(position, radius, fill.gamma_multiply(0.22), stroke);
        let ink = appearance::INK.gamma_multiply(0.55);
        let galley = painter.layout_no_wrap(name.to_owned(), egui::FontId::proportional(13.), ink);
        let gap = radius + 5.;
        let x = if position.x + gap + galley.size().x <= rect.right() {
            position.x + gap
        } else {
            position.x - gap - galley.size().x
        };
        let origin = egui::pos2(x, position.y - galley.size().y / 2.);
        let label = Rect::from_min_size(origin, galley.size()).expand(2.);
        painter.rect_filled(label, 2., Color32::from_white_alpha(110));
        painter.galley(origin, galley, ink);
        label
    }

    fn paint_marker_label(
        painter: &egui::Painter,
        rect: Rect,
        position: Pos2,
        text: String,
        controls: Option<(&egui::Ui, MarkerPopup)>,
    ) -> bool {
        const CLOSE_WIDTH: f32 = 24.;
        const COPY_WIDTH: f32 = 46.;
        let popup = controls.is_some();
        let controls_width = if popup {
            CLOSE_WIDTH + COPY_WIDTH
        } else {
            0.
        };
        let label = painter.layout(
            text,
            egui::FontId::proportional(14.),
            appearance::INK,
            (rect.width() - 16. - controls_width).max(1.),
        );
        let size = label.size() + egui::vec2(controls_width, 0.);
        let x = if popup {
            position.x - size.x / 2.
        } else {
            position.x + 7.
        };
        let y = position.y - label.size().y - if popup { 17. } else { 6. };
        let box_pos = egui::pos2(
            x.min(rect.right() - size.x - 5.).max(rect.left() + 5.),
            y.max(rect.top() + 5.),
        );
        let card = Rect::from_min_size(box_pos, size).expand(4.);
        let controls = if let Some((ui, target)) = controls {
            let button = |left, right, id, hint| {
                let rect = Rect::from_min_max(
                    egui::pos2(left, card.top()),
                    egui::pos2(right, card.bottom()),
                );
                let response = ui
                    .interact(rect, egui::Id::new(id), egui::Sense::click())
                    .on_hover_text(hint);
                response.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, true, hint)
                });
                response
            };
            let split = card.right() - CLOSE_WIDTH;
            let ([latitude, longitude], copy_id, close_id, hint) = match target {
                MarkerPopup::Pin(coords) => (coords, "map-pin-copy", "map-pin-close", "座標を閉じる"),
                MarkerPopup::Point(coords) => {
                    (coords, "map-point-copy", "map-point-close", "吹き出しを閉じる")
                }
            };
            let close = button(split, card.right(), close_id, hint);
            if close.clicked() {
                return true;
            }
            let copy = button(split - COPY_WIDTH, split, copy_id, "緯度・経度をコピー");
            if copy.clicked() {
                ui.ctx().copy_text(format!("{latitude:.6}, {longitude:.6}"));
            }
            Some([(copy, "コピー", 12.), (close, "×", 16.)])
        } else {
            None
        };
        painter.rect_filled(card, 6, appearance::PAPER);
        painter.rect_stroke(
            card,
            6,
            egui::Stroke::new(1_f32, appearance::LINE),
            egui::StrokeKind::Inside,
        );
        painter.galley(box_pos, label, appearance::INK);
        if let Some(controls) = controls {
            for (response, text, font_size) in controls {
                let color = if response.hovered() || response.has_focus() {
                    appearance::ACCENT
                } else {
                    appearance::MUTED
                };
                painter.text(
                    response.rect.center(),
                    egui::Align2::CENTER_CENTER,
                    text,
                    egui::FontId::proportional(font_size),
                    color,
                );
            }
        }
        false
    }
}

impl eframe::App for Viewer {
    fn on_exit(&mut self) {
        self.flush_operation_recording(&snapshot::quick_directory());
    }
    fn raw_input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        self.operation_input(ctx, input);
    }
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        for surface in &self.surfaces {
            surface.save_elevation_preferences(&mut self.elevation_preferences);
        }
        eframe::set_value(
            storage,
            ELEVATION_PREFERENCES_KEY,
            &self.elevation_preferences,
        );
        let blend = self.photo_overlay.as_ref().map_or(self.photo_blend, |photo| photo.view.blend);
        eframe::set_value(storage, photo_view::BLEND_KEY, &blend);
        eframe::set_value(storage, photo_view::KEY, &self.photo_history);
        eframe::set_value(storage, photo_view::REVIEW_KEY, &self.photo_history.reviews);
        eframe::set_value(storage, MAP_SOURCE_KEY, &self.map_source);
        eframe::set_value(storage, "map_fixed_levels", &self.map_levels);
        eframe::set_value(storage, LOD_KEY, &self.lod);
        eframe::set_value(storage, "map_borders", &self.map_borders);
        eframe::set_value(storage, "map_level_colors", &self.map_level_colors);
        eframe::set_value(storage, "map_lod_animation", &self.map_lod_animation);
        eframe::set_value(
            storage,
            "surface_lod_animation",
            &self.surface_lod_animation,
        );
        eframe::set_value(storage, "map_edge_filter", &self.map_edge_filter);
        eframe::set_value(storage, "surface_borders", &self.surface_borders);
        eframe::set_value(storage, "surface_level_colors", &self.surface_level_colors);
        eframe::set_value(storage, "surface_edge_filter", &self.surface_edge_filter);
        eframe::set_value(storage, SURFACE_LOD_KEY, &self.surface_lod);
        eframe::set_value(storage, SURFACE_PALETTE_KEY, &self.surface_palette);
        eframe::set_value(storage, POINT_SHAPES_KEY, &self.show_point_shapes);
        eframe::set_value(storage, POINT_NAMES_KEY, &self.show_point_names);
        eframe::set_value(storage, NORMAL_WINDOW_SIZE_KEY, &self.normal_window_size);
        if let Some(position) = self.normal_window_position {
            eframe::set_value(storage, NORMAL_WINDOW_POSITION_KEY, &position);
        }
    }

    fn persist_egui_memory(&self) -> bool {
        false
    }

    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let update_started = std::time::Instant::now();
        self.frame_timings = performance::Timings {
            previous_frame_cpu_ms: frame.info().cpu_usage.map(|v| v * 1000.),
            ..Default::default()
        };
        FIRST_FRAME_MS.get_or_init(|| {
            let elapsed = STARTUP_STARTED
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_secs_f64()
                * 1000.;
            diagnostics::record(&format!("最初のUIフレーム: {elapsed:.2}ms"));
            elapsed
        });
        // 手元の起動・読み込み時間検査。GPU準備後のファイル追加も分けて測る。
        if let Some(output) = std::env::var_os("YAMAMUKI_STARTUP_CHECK_OUTPUT") {
            static FILE_STARTED: std::sync::OnceLock<std::time::Instant> =
                std::sync::OnceLock::new();
            let file = std::env::var_os("YAMAMUKI_STARTUP_CHECK_TERRAIN");
            if self.flat_terrain.is_some()
                && self.flat_loading.is_none()
                && self.loading.is_none()
                && self.terrain.is_none()
                && FILE_STARTED.get().is_none()
            {
                if let Some(file) = &file {
                    let _ = FILE_STARTED.set(std::time::Instant::now());
                    self.show_terrain = true;
                    self.open(ctx, PathBuf::from(file));
                }
            }
            let mesh_ready = self.terrain.as_ref().is_some_and(|t| t.has_drawn_terrain());
            if (self.flat_terrain.is_some() || self.terrain.is_some())
                && self.flat_loading.is_none()
                && self.loading.is_none()
                && (file.is_none() || mesh_ready)
                && (std::env::var_os("YAMAMUKI_STARTUP_CHECK_WAIT_INTERPOLATION").is_none()
                    || self
                        .active_terrain()
                        .is_none_or(|t| !t.interpolation_pending()))
            {
                let result = serde_json::json!({"first_frame_ms": FIRST_FRAME_MS.get(),
                    "backend": frame.wgpu_render_state().map(|s| format!("{:?}", s.adapter.get_info().backend)),
                    "gpu_ready_ms": STARTUP_STARTED.get().map(|s| s.elapsed().as_secs_f64()*1000.),
                    "first_terrain_ms": FILE_STARTED.get().map(|s| s.elapsed().as_secs_f64()*1000.),
                    "interpolation_ready": self.active_terrain().is_none_or(|t| !t.interpolation_pending()),
                    "interpolation_error": self.active_terrain().and_then(|t|t.interpolation_error())});
                let _ = std::fs::write(output, serde_json::to_vec_pretty(&result).unwrap());
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        self.snapshot_shortcut(ctx);
        self.track_window_geometry(ctx);
        self.poll_file(ctx, frame.wgpu_render_state());
        self.poll_range_download(ctx);
        self.poll_range_clear();
        self.poll_surface(ctx);
        if let Some(receiver) = &self.flat_loading {
            match receiver.try_recv() {
                Ok(Ok(flat)) => {
                    self.flat_terrain = Some(flat);
                    self.flat_loading = None;
                }
                Ok(Err(error)) => {
                    self.error = Some(format!("平面の準備に失敗: {error:#}"));
                    self.flat_loading = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.flat_loading = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(receiver) = &self.location_job {
            match receiver.try_recv() {
                Ok(Ok(locations)) => {
                    if let Some(points) = &self.points {
                        self.list.set_locations(points, locations);
                    }
                    self.location_job = None;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                _ => self.location_job = None,
            }
        }
        let (photo_paths, data_paths): (Vec<_>, Vec<_>) = ctx.input(|i| {
            i.raw.dropped_files.iter().filter_map(|file| file.path.clone())
                .partition(|path| photos::recognizes(path) || path.is_dir())
        });
        self.photos.add(ctx, photo_paths);
        self.photos.receive(ctx);
        self.photos.poll_batch(&mut self.photo_history);
        self.photo_export.poll(ctx);
        if !data_paths.is_empty() {
            self.queue_files(ctx, data_paths, true);
        }
        self.open_next_file(ctx);
        if self.locations_pending && self.loading.is_none() && self.file_queue.is_empty() {
            self.lookup_locations(ctx);
        }
        self.receive_pin_elevation();
        if let Some(reply) = self.map_hit_job.as_ref().and_then(|r| r.try_recv().ok()) {
            self.map_hit_job = None;
            match reply {
                Ok(Some(hit)) => {
                    self.map_pin = Some(hit.world);
                    self.map_pin_elevation = Some((hit.world, hit.height));
                }
                Ok(None) => {}
                Err(error) => self.error = Some(format!("クリック位置を取得できません: {error:#}")),
            }
        }
        egui::TopBottomPanel::top("tools")
            .frame(appearance::panel(appearance::PAPER, 16, 10))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(
                        egui::RichText::new("山むき")
                            .color(appearance::ACCENT)
                            .strong()
                            .size(22.),
                    );
                    ui.label(egui::RichText::new("データビューワ").color(appearance::MUTED));
                    ui.separator();
                    if ui.button("写真を開く").clicked()
                        && let Some(paths) = rfd::FileDialog::new()
                            .add_filter("写真", photos::EXTENSIONS)
                            .pick_files()
                    {
                        self.photos.add(ctx, paths);
                    }
                    if ui
                        .add_enabled(
                            self.loading_surface.is_none(),
                            egui::Button::new(
                                egui::RichText::new("地表を開く")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(appearance::ACCENT),
                        )
                        .clicked()
                        && let Some(path) = rfd::FileDialog::new()
                            .add_filter("SQLite・範囲配布", &["sqlite3", "sqlite", "db", "bin", "json"])
                            .pick_file()
                    {
                        if range_data::recognizes(&path) {
                            self.open(ctx, path);
                        } else {
                            self.open_surface(ctx, path);
                        }
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                egui::RichText::new("地形を開く")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(appearance::ACCENT),
                        )
                        .clicked()
                        && let Some(path) = rfd::FileDialog::new()
                            .add_filter("SQLite・範囲配布", &["sqlite3", "sqlite", "db", "bin", "json"])
                            .pick_file()
                    {
                        self.open(ctx, path);
                    }
                    if self.loading_surface.is_some() {
                        ui.spinner();
                        ui.label("地表を読み込み中");
                    }
                    if ui
                        .add_enabled(
                            self.loading.is_none(),
                            egui::Button::new(
                                egui::RichText::new("地点ファイルを開く")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(appearance::ACCENT),
                        )
                        .clicked()
                    {
                        if let Some(paths) = rfd::FileDialog::new()
                            .add_filter("地点データ", &["json", "gz", "sqlite3", "sqlite", "db"])
                            .pick_files()
                        {
                            self.queue_files(ctx, paths, false);
                        }
                    }
                    if self.loading.is_some() {
                        ui.spinner();
                        ui.label("データを読み込み中");
                    }
                    if ui.button("GPS 軌跡を開く").clicked()
                        && let Some(paths) = rfd::FileDialog::new()
                            .add_filter("GPS 軌跡", gps::EXTENSIONS)
                            .pick_files()
                    {
                        self.queue_files(ctx, paths, false);
                    }
                    if ui.button("設定").clicked() {
                        self.settings_open = !self.settings_open;
                    }
                    ui.menu_button("スナップショット", |ui| {
                        if let Some(summary) = self.operation_menu_summary() {
                            ui.label(summary);
                            if ui
                                .add_enabled(
                                    self.operation_recording.is_none()
                                        && self.operation_playback.is_none(),
                                    egui::Button::new("記録した操作を再生"),
                                )
                                .clicked()
                            {
                                self.replay_operations(ctx);
                                ui.close_menu();
                            }
                        }
                        if ui.button("即時保存").clicked() {
                            self.quick_snapshot(ctx);
                            ui.close_menu();
                        }
                        if ui.button("現在の表示を保存…").clicked() {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("表示スナップショット", &["gz"])
                                .set_file_name("viewer.snapshot.json.gz")
                                .save_file()
                            {
                                match self.save_snapshot(&path) {
                                    Ok(()) => {
                                        self.snapshot_status =
                                            format!("保存しました: {}", path.display())
                                    }
                                    Err(e) => self.error = Some(format!("{e:#}")),
                                }
                            }
                            ui.close_menu();
                        }
                        if ui.button("読み込んで固定表示…").clicked() {
                            if let Some(path) = rfd::FileDialog::new()
                                .add_filter("表示スナップショット", &["json", "gz"])
                                .pick_file()
                            {
                                let sender = self.snapshot_load(ctx, path);
                                self.loading = Some(sender);
                            }
                            ui.close_menu();
                        }
                        if self.snapshot_frozen && ui.button("同じタイルを修正版で再分割").clicked()
                        {
                            if let Some(terrain) = &mut self.terrain {
                                terrain.replan_frozen();
                            }
                            ctx.request_repaint();
                            ui.close_menu();
                        }
                        if self.snapshot_frozen && ui.button("固定を解除").clicked() {
                            self.resume_snapshot_with_framing();
                            ui.close_menu();
                        }
                        if !self.snapshot_status.is_empty() {
                            ui.label(&self.snapshot_status);
                        }
                    });
                    if self.snapshot_frozen {
                        ui.colored_label(appearance::ACCENT, "表示固定中");
                    }
                });
                if let Some(error) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
        self.settings_window(ctx);
        self.show_coarse_download_prompt(ctx);
        egui::TopBottomPanel::bottom("credits")
            .frame(appearance::panel(appearance::CANVAS, 14, 5))
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if self.show_online_map {
                        self.map_source.attribution(ui, self.map_source.selected_tile_zoom(self.view.zoom, self.lod, &self.map_levels));
                    }
                    let mut shown = std::collections::HashSet::new();
                    for surface in self.surfaces.iter().filter(|surface| surface.enabled) {
                        surface.credits(ui, &mut shown);
                    }
                    if !self.snapshot_frozen && self.elevation.as_ref().is_some_and(elevation::Layer::visible)
                    {
                        ui.hyperlink_to("地理院タイル（標高タイル）を加工して作成", elevation::SOURCE);
                    }
                    if self.points.is_some() || self.photos.is_visible() {
                        ui.hyperlink_to(
                            "行政区域：国土数値情報（共同通信社加工）",
                            boundaries::SOURCE,
                        );
                    }
                    ui.separator();
                    ui.label(
                        egui::RichText::new(
                            if let Some(photo) = &self.photo_overlay {
                                if photo.view.editing {
                                    "右ドラッグで方角・上下　／　Shift＋右ドラッグで地形の回転　／　ホイールで画角　／　Shift＋ホイールで高さ"
                                } else {
                                    "写真ビュー　／　山名の位置を調整するには「位置合わせ」を押してください。"
                                }
                            } else if self.observer.is_some() {"地点視点：左ドラッグで位置を固定して見回す　／　右ドラッグで回転・傾き　／　ホイールで視野角　／　Shift＋ホイールで高さ"} else {"左ドラッグで移動　／　右ドラッグで回転・傾き　／　ホイールで拡大縮小　／　クリックで座標"},
                        )
                        .color(appearance::MUTED)
                        .small(),
                    );
                });
            });
        let terrain_ready = self.show_terrain && self.terrain.is_some();
        if let Some(overlay) = &self.photo_overlay {
            let observing = self.observer.as_ref().is_some_and(|o| o.from_pin && o.world == overlay.camera_world());
            let waiting = self.pin_observer_pending_yaw.is_some() && self.map_pin == Some(overlay.world);
            if self.snapshot_frozen || !(observing || waiting) {
                self.close_photo_view();
            }
        }
        if self.photos.is_visible() {
            let browsing = self.photo_overlay.is_some();
            let panel = if browsing {
                egui::SidePanel::right("photo-browser")
                    .default_width(300.)
                    .min_width(200.)
                    .max_width((ctx.available_rect().width() * 0.35).max(200.))
            } else {
                egui::SidePanel::right("photos-panel").default_width(516.).min_width(240.)
            };
            let selected = panel
                .resizable(true)
                .frame(appearance::panel(appearance::PAPER, 12, 10))
                .show(ctx, |ui| {
                    ui.expand_to_include_rect(ui.available_rect_before_wrap());
                    if let Some(photo) = &self.photo_overlay {
                        (None, self.photos.show_browser(ui, &self.photo_history, &photo.source))
                    } else {
                        self.photos.show(ui, &self.photo_history, self.terrain.as_ref().filter(|_| terrain_ready))
                    }
                })
                .inner;
            self.photos.update_places(ctx, &self.boundaries, &self.client);
            let (selected, overlay) = selected;
            if let Some(mut overlay) = overlay {
                if self.snapshot_frozen {
                    self.resume_snapshot();
                }
                self.leave_observer();
                overlay.view.blend = self.photo_blend;
                self.map_hit_job = None;
                self.select_map_pin(ctx, Some(overlay.world));
                // 写真を開くときは保存値を restore で適用するため、ここでは補正前の位置と方角を使う。
                self.enter_pin_observer(ctx, overlay.recorded_heading.map(f64::to_degrees));
                if !terrain_ready {
                    overlay.view.show_photo_only();
                    if let (Some(observer), Some(height)) = (&mut self.observer, overlay.altitude()) {
                        observer.eye_offset = height;
                    }
                }
                self.photo_overlay = Some(overlay);
                ctx.request_repaint();
            } else if let Some(world) = selected {
                self.leave_observer();
                self.view.center = world;
                ctx.request_repaint();
            }
        }
        let has_points = self.points.is_some();
        let (panel_id, default_width) = if has_points {
            ("points-list", 510.)
        } else {
            ("layers-list", 370.)
        };
        let mut close_points = None;
        let mut point_visibility_changed = false;
        let mut close_terrain = false;
        let mut close_range = None;
        // 左ペインを縮めたときも、操作列の隣にレイヤー名の幅を残す。
        let min_width = surface::LAYER_CONTROLS_WIDTH + 124.;
        let sidebar = egui::SidePanel::left(panel_id).resizable(true).default_width(default_width).min_width(min_width);
        let sidebar = if self.photo_overlay.is_some() {
            sidebar.max_width((ctx.available_rect().width() * 0.5).max(min_width))
        } else {
            sidebar
        };
        sidebar
            .frame(appearance::panel(appearance::PAPER, 12, 10))
            .show(ctx, |panel| {
                // 文字や表がはみ出しても、ドラッグで選んだ幅を地図との境界に使う。
                let bounds = panel.available_rect_before_wrap();
                panel.expand_to_include_rect(bounds);
                let mut content = panel.new_child(
                    egui::UiBuilder::new().id_salt("sidebar-content").max_rect(bounds),
                );
                content.set_clip_rect(panel.clip_rect().intersect(bounds));
                let ui = &mut content;
                const MIN_LAYER_HEIGHT: f32 = 52.;
                const POINT_LIST_RESERVE: f32 = 180.;
                let available_height = ui.available_height();
                let max_layer_height =
                    (available_height - POINT_LIST_RESERVE).max(MIN_LAYER_HEIGHT);
                let layer_height = self
                    .layer_list_height
                    .unwrap_or_else(|| (available_height * 0.4).min(200.))
                    .clamp(MIN_LAYER_HEIGHT, max_layer_height);
                let layers = egui::CollapsingHeader::new("レイヤー一覧")
                    .default_open(true)
                    .show(ui, |ui| {
                        let point_layer = self.points.as_mut().map(|points| surface::PointLayer {
                            files: &mut points.files,
                            enabled: &mut self.show_point_markers,
                            close: &mut close_points,
                            show_info: &mut self.point_info,
                            changed: &mut point_visibility_changed,
                        });
                        let close_surface = surface::layer_list(
                            ui,
                            &mut self.surfaces,
                            &mut self.elevation,
                            &self.range_sources,
                            &self.range_displayed,
                            &mut self.range_enabled,
                            &mut close_range,
                            point_layer,
                            &mut self.tracks,
                            &mut self.coverage_fit,
                            &mut self.map_source,
                            &mut self.show_online_map,
                            &mut self.map_levels,
                            self.view.zoom,
                            if has_points {
                                layer_height
                            } else {
                                f32::INFINITY
                            },
                            self.lod,
                            self.surface_lod,
                        );
                        let active_path = self.terrain_info.as_ref().map(|info| info.file_path().to_owned());
                        let terrain_sources = self.range_sources.iter().filter(|source| source.kind == "terrain");
                        let is_active = |source: &range_data::Source| {
                            active_path.is_some()
                                && self.range_displayed.get(&source.key).map(PathBuf::as_path) == active_path.as_deref()
                        };
                        let ordinary = !terrain_sources.clone().any(is_active);
                        for source in ordinary.then_some(None).into_iter().chain(terrain_sources.map(Some)) {
                            let displayed = source.is_none_or(is_active);
                            let terrain = if displayed { self.terrain.as_mut() } else { None };
                            let mut terrain = terrain;
                            if source.is_none() && terrain.is_none() {
                                continue;
                            }
                            ui.separator();
                            // 地表と同じ幅の操作列に LOD を置く。
                            let name_column = surface::layer_name_column(ui);
                            egui_extras::TableBuilder::new(ui)
                                .id_salt(("terrain-layer-row", source.map(|source| &source.key)))
                                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                                .column(egui_extras::Column::exact(surface::LAYER_TOGGLE_WIDTH))
                                .column(name_column)
                                .column(egui_extras::Column::exact(surface::LAYER_CONTROLS_WIDTH).clip(true))
                                .body(|mut body| {
                                    body.row(24., |mut row| {
                                        row.col(|ui| {
                                            if displayed {
                                                if ui.checkbox(&mut self.show_terrain, "").changed() {
                                                    self.water_anchors.clear();
                                                    self.name_history.clear();
                                                    if let Some(source) = source {
                                                        self.range_enabled.insert(source.key.clone(), self.show_terrain);
                                                    }
                                                    self.mark_view = None;
                                                    self.marker_mesh = None;
                                                }
                                            } else if let Some(source) = source {
                                                let mut enabled = self.range_enabled.get(&source.key).copied().unwrap_or(true);
                                                if ui.checkbox(&mut enabled, "").on_hover_text("範囲配布を有効にする").changed() {
                                                    self.range_enabled.insert(source.key.clone(), enabled);
                                                }
                                            }
                                        });
                                        row.col(|ui| {
                                            if let Some(terrain) = terrain.as_ref() {
                                                ui.add(egui::Label::new(terrain.label()).truncate().selectable(false))
                                                    .on_hover_text(terrain.label());
                                            } else if let Some(source) = source {
                                                ui.add(egui::Label::new(source.title()).truncate().selectable(false))
                                                    .on_hover_text(&source.label);
                                            }
                                        });
                                        row.col(|ui| {
                                            if displayed {
                                                if ui.button("i").on_hover_text("地形ファイルの情報").clicked()
                                                    && let Some(info) = &mut self.terrain_info
                                                {
                                                    info.open = true;
                                                }
                                                close_terrain |= ui.button("閉じる")
                                                    .on_hover_text("地形データを閉じる").clicked();
                                            } else if let Some(source) = source {
                                                source.info_button(ui, None);
                                                if ui.button("閉じる").clicked() {
                                                    close_range = Some(source.key.clone());
                                                }
                                            }
                                        });
                                    });
                                    body.row(24., |mut row| {
                                        row.col(|_| {});
                                        row.col(|_| {});
                                        row.col(|ui| {
                                            if let Some(terrain) = &mut terrain {
                                                ui.add_enabled_ui(self.show_terrain, |ui| terrain.layer_lod(ui));
                                            } else if let Some(source) = source {
                                                ui.add_enabled_ui(false, |ui| {
                                                    surface::layer_lod_combo(ui, &source.key, &mut None, None, []);
                                                }).response.on_disabled_hover_text("区画を取得すると LOD を変更できます");
                                            }
                                        });
                                    });
                                });
                        }

                        if has_points {
                            let remaining = layer_height - ui.min_rect().height();
                            if remaining > 0. {
                                ui.add_space(remaining);
                            }
                        }
                        close_surface
                    });
                if let Some(index) = layers.body_returned.flatten() {
                    let surface = self.surfaces.remove(index);
                    surface.save_elevation_preferences(&mut self.elevation_preferences);
                    if let Some(key) = self.range_source_for_path(surface.file_path()) {
                        self.close_range_source(&key);
                    }
                    if self.surfaces.is_empty() {
                        self.show_online_map = true;
                    }
                    ctx.request_repaint();
                }
                if let Some(file) = close_points {
                    self.close_point_file(ctx, file);
                } else if point_visibility_changed {
                    self.water_anchors.clear();
                    self.name_history.clear();
                    self.mark_view = None;
                    self.marker_mesh = None;
                }
                if let Some(key) = close_range.take() {
                    self.close_range_source(&key);
                    ctx.request_repaint();
                }
                if close_terrain {
                    if let Some(key) = self.terrain_info.as_ref()
                        .and_then(|info| self.range_source_for_path(info.file_path()))
                    {
                        self.close_range_source(&key);
                    }
                    self.close_terrain();
                    ctx.request_repaint();
                }
                if let Some(points) = &self.points {
                    if layers.fully_open() {
                        let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), 8.));
                        let splitter = ui
                            .interact(
                                rect,
                                egui::Id::new("layer-point-splitter"),
                                egui::Sense::drag(),
                            )
                            .on_hover_cursor(egui::CursorIcon::ResizeVertical);
                        let delta = splitter.drag_delta().y;
                        if delta != 0. {
                            self.layer_list_height = Some(
                                (layer_height + delta).clamp(MIN_LAYER_HEIGHT, max_layer_height),
                            );
                            ctx.request_repaint();
                        }
                        let color = if splitter.hovered() || splitter.dragged() {
                            appearance::ACCENT
                        } else {
                            appearance::LINE
                        };
                        ui.painter()
                            .hline(rect.x_range(), rect.center().y, (1., color));
                    } else {
                        ui.separator();
                    }
                    if let Some(observer) = self.observer.as_ref().filter(|_| self.photo_overlay.is_none()) {
                        let coords = points::unproject(observer.world);
                        let origin = observer.point_index.map_or_else(
                            || format!("{:.5}, {:.5}", coords[0], coords[1]),
                            |index| points.point(index).name.clone(),
                        );
                        ui.strong(format!("視点　{origin}"));
                        if let Some(index) = self.selected.filter(|i| Some(*i) != observer.point_index) {
                            let point = points.point(index);
                            ui.label(format!("注目　{}", point.name));
                            if let Some([yaw, _]) = observer.target_angles(point, self.show_terrain && self.terrain.is_some()) {
                                let bearing = (-yaw).to_degrees().round().rem_euclid(360.);
                                let km = point_detail::coordinate_distance_km(
                                    coords, [point.latitude, point.longitude],
                                );
                                ui.label(format!("方位　{bearing:.0}°　距離　{km:.1} km"));
                            }
                        }
                        ui.separator();
                    }
                    let (selected, changed) = self.list.show(ui, points, self.selected);
                    if changed {
                        self.mark_view = None;
                        self.water_anchors.clear();
                        self.name_history.clear();
                    }
                    if let Some(index) = selected {
                        self.focus_point(ctx, index);
                    }
                }
            });
        if let Some(overlay) = &mut self.photo_overlay {
            let available = ctx.available_rect();
            let terrain_ready = self.show_terrain && self.terrain.is_some();
            let bar = egui::TopBottomPanel::bottom("photo-overlay").show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .min_scrolled_height(available.height() * 0.45)
                    .max_height(available.height() * 0.45)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if let Some(observer) = &mut self.observer {
                            let exif_height = overlay.altitude().filter(|_| terrain_ready);
                            overlay.controls(ui, observer, exif_height, &mut self.photo_history, terrain_ready);
                            if overlay.view.editing {
                                let terrain = self.terrain.as_ref().filter(|_| terrain_ready);
                                let mut alignment = std::mem::take(&mut overlay.alignment);
                                alignment.controls(ui, terrain, observer, overlay, &mut self.photo_history);
                                overlay.alignment = alignment;
                                overlay.preview.controls(ui, &overlay.source, observer, terrain);
                            } else {
                                overlay.alignment.cancel_pending();
                            }
                            self.photo_export.controls(ui, overlay);
                            if self.points.is_none() {
                                ui.label("山名を表示するには「地点ファイルを開く」で山頂データを選んでください。");
                            }
                            if !terrain_ready {
                                ui.label("地形なし。標高のある地点を表示し、手前の山に隠れる地点も表示します。");
                            }
                        } else {
                            ui.label("撮影地点の標高を取得中…");
                        }
                    });
            });
            // 下端のパネルは前フレームの高さで配置される。折り返しが変わったら再配置する。
            if (bar.response.rect.bottom() - available.bottom()).abs() > 1. {
                ctx.request_repaint();
            }
        }
        if let Some(info) = &mut self.terrain_info {
            info.show(ctx);
        }
        for surface in &mut self.surfaces {
            surface.show_file_info(ctx);
        }
        if let Some(file) = self.point_info.and_then(|i| self.points.as_ref()?.files.get(i)) {
            let info = &file.info;
            let path = &file.path;
            let mut open = true;
            egui::Window::new("地点ファイルの情報")
                .open(&mut open)
                .default_size([550., 400.])
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        if let Some(dataset) = &info.dataset {
                            ui.strong(&dataset.title);
                            ui.label(format!("データセットID {}", dataset.id));
                            ui.label(format!("データ版 {}", dataset.data_version));
                            ui.label(format!("地点の格納形式 版{}", dataset.format_version));
                        }
                        ui.label(path.display().to_string());
                        ui.label(format!("形式 {}", info.format));
                        ui.label(format!("収録地点数 {}", file.count));
                        if let Some(bytes) = info.size_bytes {
                            ui.label(format!("ファイルサイズ {bytes} B"));
                        }
                        ui.separator();
                        ui.strong("Metadata JSON");
                        if let Some(json) = &info.metadata_json {
                            appearance::json_view(ui, json);
                        } else {
                            ui.label("メタデータの収録なし");
                        }
                    });
                });
            if !open {
                self.point_info = None;
            }
        }
        if let (Some(index), Some(points)) = (self.selected, &self.points) {
            match self.detail.show(ctx, points, &self.list, index) {
                Some(point_detail::Action::Close) => {
                    self.selected = None;
                    self.marker_popup = false;
                    self.detail = point_detail::Detail::default();
                }
                Some(point_detail::Action::Select(target)) => {
                    if self.list.clear_filter_to_reveal(points, target) {
                        self.mark_view = None;
                    }
                    self.list.reveal(points, target);
                    self.focus_point(ctx, target);
                    ctx.request_repaint();
                }
                None => {}
            }
        }
        if !self.snapshot_frozen {
            let haze = if self.haze.enabled {
                self.haze.strength
            } else {
                0.
            };
            if let Some(terrain) = self.terrain.as_mut() {
                terrain.set_haze_strength(haze);
                terrain.apply_display_settings(&self.terrain_display);
            }
        }
        if !self.snapshot_frozen {
            self.update_observer_height(ctx);
            self.update_observer_turn(ctx, ctx.input(|i| i.time));
        }
        let profile_cursor = if self.observer.is_none() && !self.snapshot_frozen {
            self.tracks.iter_mut().find(|t| t.enabled && t.profile_open)
                .and_then(|track| track.show_profile(ctx))
        } else {
            None
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(appearance::CANVAS).inner_margin(8))
            .show(ctx, |ui| {
                let (response, painter) =
                    ui.allocate_painter(ui.available_size(), egui::Sense::click_and_drag());
                let mut rect = response.rect;
                if !self.snapshot_frozen
                    && self.snapshot_canvas.is_some()
                    && (response.drag_started()
                        || (response.hovered()
                            && ctx.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO)))
                {
                    self.snapshot_canvas = None;
                }
                if let Some(size) = self.snapshot_canvas {
                    if self.operation_playback.is_some() {
                        rect.set_width(size[0]);
                        rect.set_height(size[1]);
                    } else {
                        rect = snapshot::fit_snapshot_canvas(rect, size);
                    }
                }
                // 地形の細かさは拡大後の写真全体で決め、描画は画面内に限る。
                let canvas = rect;
                let mut image_rect = rect;
                let mut browsing = false;
                let mut moving_divider = false;
                let mut terrain_frame = rect;
                if let Some(photo) = self.photo_overlay.as_mut().filter(|_| self.observer.is_some()) {
                    rect = photo.frame(canvas);
                    browsing = !photo.view.editing;
                    let visible_photo = canvas.intersect(photo.view.image(rect));
                    moving_divider = !self.snapshot_frozen && photo.view.move_divider(&response, visible_photo);
                    if browsing && !moving_divider {
                        let drag = if response.dragged_by(egui::PointerButton::Primary) {
                            response.drag_delta()
                        } else {
                            egui::Vec2::ZERO
                        };
                        let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
                        photo.view.navigate(canvas, rect, response.hover_pos(), scroll, drag);
                    }
                    let exporting = self.photo_export.requested();
                    image_rect = if exporting { rect } else { photo.view.image(rect) };
                    terrain_frame = if exporting { rect } else {
                        Rect::from_min_size(Pos2::ZERO, photo.view.image_size(rect))
                    };
                }
                let visible = canvas.intersect(image_rect);
                let painter = painter.with_clip_rect(visible);
                if !self.snapshot_frozen || self.operation_playback.is_none() {
                    self.last_canvas_size = [rect.width(), rect.height()];
                }
                for surface in &mut self.surfaces {
                    surface.fit_view(&mut self.view, rect);
                }
                if let Some(bounds) = self.coverage_fit.take() {
                    self.leave_observer();
                    self.view.fit(rect, bounds);
                }
                if let Some(layer) = &mut self.elevation
                {
                    layer.fit_view(rect, &mut self.view);
                }
                if (!self.show_terrain || self.terrain.is_none())
                    && self.flat_terrain.is_none()
                    && self.flat_loading.is_none()
                {
                    if let Some(state) = frame.wgpu_render_state().cloned() {
                        let (send, receive) = mpsc::channel();
                        self.flat_loading = Some(receive);
                        let ctx = ctx.clone();
                        std::thread::spawn(move || {
                            let started = std::time::Instant::now();
                            let result = yamamuki_terrain_view::TerrainView::flat(&ctx, &state);
                            diagnostics::record(&format!(
                                "平面のGPU表示準備: {:.2}ms",
                                started.elapsed().as_secs_f64() * 1000.
                            ));
                            let _ = send.send(result);
                            ctx.request_repaint();
                        });
                    }
                }
                let active_ranges: std::collections::HashSet<_> = self.range_sources.iter()
                    .filter(|source| self.range_source_enabled(source))
                    .map(|source| source.key.clone())
                    .collect();
                let download_actions = (!self.range_sources.is_empty()).then(|| {
                    let viewport_selection = range_data::Selection::Viewport(self.current_range());
                    let nationwide_selection = range_data::Selection::NationwideCoarse;
                    let can_download = |selection| {
                        !self.range_busy() && self.range_sources.iter()
                            .any(|source| active_ranges.contains(&source.key) && source.needs_download(selection, &self.range_activity))
                    };
                    let viewport_enabled = can_download(viewport_selection);
                    let nationwide_enabled = can_download(nationwide_selection);
                    let map_layer = ui.layer_id();
                    let actions_layer = egui::LayerId::new(map_layer.order, ui.id().with("map-download-actions"));
                    ctx.set_sublayer(map_layer, actions_layer);
                    egui::Area::new(actions_layer.id)
                        .order(actions_layer.order)
                        .movable(false)
                        .default_size(egui::Vec2::ZERO)
                        .fixed_pos(response.rect.left_top() + egui::vec2(8., 8.))
                        .show(ctx, |ui| {
                            egui::Frame::popup(ui.style()).show(ui, |ui| {
                                let (viewport, nationwide) = ui.horizontal(|ui| {
                                    let viewport = ui
                                        .add_enabled(viewport_enabled, egui::Button::new("表示範囲をダウンロード"))
                                        .on_disabled_hover_text("有効な範囲配布に未取得の区画があるときに使用できます")
                                        .clicked();
                                    let nationwide = ui
                                        .add_enabled(nationwide_enabled, egui::Button::new("全国の粗いデータをダウンロード"))
                                        .on_disabled_hover_text("有効な範囲配布に未取得の粗い区画があるときに使用できます")
                                        .on_hover_text("有効な地表・地形の z5 区画を全国分取得します")
                                        .clicked();
                                    (viewport, nationwide)
                                }).inner;
                                if viewport {
                                    self.start_range_download(ctx, self.range_sources.clone(), viewport_selection);
                                } else if nationwide {
                                    self.start_range_download(ctx, self.range_sources.clone(), nationwide_selection);
                                }
                            });
                        })
                        .response.rect
                });
                let compass_rect = Rect::from_center_size(
                    visible.right_top() + egui::vec2(-32., 32.),
                    egui::vec2(48., 48.),
                );
                let point_available =
                    self.selected
                        .zip(self.points.as_ref())
                        .is_some_and(|(index, points)| {
                            points.point(index).elevation_m.is_some_and(f64::is_finite)
                        });
                let coordinate_available = self.map_pin.is_some() && self.pin_height_job.is_none();
                let photo_pin = self.photos.selected_pin(&self.photo_history);
                let view_actions = (self.observer.is_some()
                    || point_available
                    || coordinate_available
                    || photo_pin.is_some())
                    .then(|| {
                        egui::Area::new(ui.id().with("map-view-actions"))
                            .order(egui::Order::Foreground)
                            .movable(false)
                            .default_size(egui::Vec2::ZERO)
                            .pivot(egui::Align2::RIGHT_TOP)
                            .fixed_pos(egui::pos2(
                                compass_rect.left() - 12.,
                                compass_rect.top() + 8.,
                            ))
                            .show(ctx, |ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if let Some(observer) = &self.observer {
                                            let back = ui.button("俯瞰視点に戻る").clicked();
                                            let point = point_available
                                                && self.photo_overlay.is_none()
                                                && observer.point_index != self.selected
                                                && ui.button("選択地点から見る").clicked();
                                            (point, false, false, back)
                                        } else {
                                            let point = point_available
                                                && ui.button("選択地点から見る").clicked();
                                            let coordinate = self.map_pin.is_some()
                                                && self.pin_height_job.is_none()
                                                && ui.button("選択座標から見る").clicked();
                                            let photo = photo_pin.is_some()
                                                && ui.add_enabled(
                                                    self.pin_observer_pending_yaw.is_none(),
                                                    egui::Button::new("撮影地点から見る"),
                                                ).clicked();
                                            (point, coordinate, photo, false)
                                        }
                                    },
                                )
                                .inner
                            })
                    });
                let compass = ui
                    .interact(
                        compass_rect,
                        ui.id().with("map-compass"),
                        egui::Sense::click(),
                    )
                    .on_hover_text(if self.observer.is_some() {
                        "北向き・水平に戻す"
                    } else {
                        "北を上にして真上からの表示に戻す"
                    });
                if compass.clicked() && !browsing {
                    if let Some(observer) = self.observer.as_mut() {
                        observer.turn = None;
                        observer.yaw = 0.;
                        observer.pitch = 0.;
                    } else {
                        self.view.orientation = map::Orientation::default();
                    }
                }
                // ボタンを押した時点の描画済み地形を選び、ドラッグ開始閾値を超える前に取得する。
                let primary_down = ctx.input(|i| i.pointer.primary_down());
                if browsing || moving_divider || !primary_down || self.snapshot_frozen {
                    self.drag_started_in_sky = false;
                    self.drag_wait_delta = egui::Vec2::ZERO;
                    self.drag_anchor = None;
                    self.drag_hit_job = None;
                } else if (response.is_pointer_button_down_on() || response.hovered())
                    && ctx.input(|i| i.pointer.primary_pressed())
                {
                    let position = ctx.input(|i| i.pointer.press_origin())
                        .filter(|&position| rect.contains(position));
                    self.drag_wait_delta = egui::Vec2::ZERO;
                    self.drag_started_in_sky = position.is_some_and(|position| {
                        self.active_terrain().is_some_and(|terrain| {
                            terrain.projection().points_at_sky(rect, position)
                        })
                    });
                    self.drag_anchor = None;
                    self.drag_hit_job = position.and_then(|position| {
                        self.active_terrain()
                            .map(|t| t.hit_test(ctx, rect, position))
                    });
                }
                if let Some(reply) = self.drag_hit_job.as_ref().map(mpsc::Receiver::try_recv) {
                    match reply {
                        Ok(Ok(hit)) => {
                            self.drag_hit_job = None;
                            self.drag_anchor = hit;
                        }
                        Ok(Err(e)) => {
                            self.drag_hit_job = None;
                            self.error = Some(format!("ドラッグ位置を取得できません: {e:#}"));
                        }
                        Err(mpsc::TryRecvError::Disconnected) => self.drag_hit_job = None,
                        Err(mpsc::TryRecvError::Empty) => {}
                    }
                }
                let dragging = !moving_divider && response.dragged();
                let rotating = response.dragged_by(egui::PointerButton::Secondary);
                if !browsing && !self.snapshot_frozen && dragging {
                    let d = ctx.input(|input| {
                        if response.drag_started() {
                            input
                                .pointer
                                .interact_pos()
                                .zip(input.pointer.press_origin())
                                .map_or(input.pointer.delta(), |(position, origin)| {
                                    position - origin
                                })
                        } else {
                            input.pointer.delta()
                        }
                    });
                    if rotating && ctx.input(|i| i.modifiers.shift)
                        && let Some(photo) = self.photo_overlay.as_mut().filter(|p| p.view.editing)
                    {
                        // 地形の傾きに関係なく、画面上の右方向を時計回りにする。
                        if d.x != 0. {
                            photo.roll = (photo.roll + d.x * 0.02 + 180.).rem_euclid(360.) - 180.;
                        }
                    } else if self.observer.is_some() {
                        self.observer.as_mut().unwrap().turn = None;
                        let d = self.photo_overlay.as_ref().map_or(d, |p| {
                            egui::emath::Rot2::from_angle(-p.roll.to_radians()) * d
                        });
                        if rotating {
                            let observer = self.observer.as_mut().unwrap();
                            let sensitivity = observer_drag_sensitivity(observer.fov);
                            observer.yaw -= f64::from(d.x) * sensitivity;
                            observer.pitch =
                                (observer.pitch + f64::from(d.y) * sensitivity).clamp(-1.5, 1.5);
                        } else if response.dragged_by(egui::PointerButton::Primary) {
                            let pointer = response.interact_pointer_pos().unwrap_or(rect.center());
                            self.pan_observer(rect, pointer, d);
                        }
                    } else if rotating {
                        self.view.orientation.orbit(d);
                    } else if response.dragged_by(egui::PointerButton::Primary) {
                        let pointer = response.interact_pointer_pos().unwrap_or(rect.center());
                        self.pan_overview(rect, pointer, d);
                    }
                }
                let pointer = response.hover_pos();
                if !browsing && let Some(pointer) = pointer {
                    let shift_height = self.observer.is_some() && ctx.input(|i| i.modifiers.shift);
                    let scroll = ctx.input(|i| observer_scroll_delta(i.smooth_scroll_delta, shift_height));
                    if !self.snapshot_frozen && scroll != 0. {
                        if let Some(observer) = self.observer.as_mut() {
                            if shift_height {
                                observer.eye_offset += f64::from(scroll) / 10.;
                            } else {
                                observer.fov = (observer.fov * (-f64::from(scroll) * 0.002).exp())
                                    .clamp(OBSERVER_MIN_FOV_DEGREES.to_radians(), photo_align::max_fov(observer.panorama_aspect));
                            }
                        } else if self.active_terrain().is_some() {
                            let center = self.view.center;
                            let zoom = self.view.zoom;
                            let (yaw, tilt) = self.view.orientation.angles();
                            self.active_terrain_mut()
                                .unwrap()
                                .set_map_camera(center, zoom, yaw, tilt, rect);
                            let anchor = self
                                .active_terrain()
                                .unwrap()
                                .projection()
                                .world_at(rect, pointer);
                            // 2Dの逆投影を混ぜず、3Dの同じ注視平面上で拡縮する。
                            self.view.zoom_at_terrain(
                                rect,
                                rect.center(),
                                f64::from(scroll) / 180.,
                            );
                            let zoom = self.view.zoom;
                            self.active_terrain_mut()
                                .unwrap()
                                .set_map_camera(center, zoom, yaw, tilt, rect);
                            if let (Some(anchor), Some(after)) = (
                                anchor,
                                self.active_terrain()
                                    .unwrap()
                                    .projection()
                                    .world_at(rect, pointer),
                            ) {
                                for axis in 0..2 {
                                    self.view.center[axis] =
                                        (self.view.center[axis] + anchor[axis] - after[axis])
                                            .clamp(0., 1.);
                                }
                            }
                        } else {
                            self.view.zoom_at(rect, pointer, f64::from(scroll) / 180.);
                        }
                    }
                }
                let zoom = self.view.zoom;
                let tile_zoom = self.map_source.selected_tile_zoom(zoom, self.lod, &self.map_levels);
                let zoom_text = if self.show_online_map && tile_zoom != zoom as u32 {
                    format!("ズーム {zoom:.1} / タイル {tile_zoom}")
                } else {
                    format!("ズーム {zoom:.1}")
                };
                let zoom_panel = if self.observer.is_none() && self.photo_overlay.is_none() && !self.snapshot_frozen {
                    map_zoom::show(ui, rect, &mut self.view, &zoom_text)
                } else {
                    None
                };
                painter.rect_filled(rect, 0., appearance::CANVAS);
                let flat_water = (self.active_terrain().is_none() && self.separates_water()).then(|| {
                    egui::Painter::new(
                        ui.ctx().clone(),
                        egui::LayerId::new(egui::Order::Background, egui::Id::new("flat-water")),
                        rect,
                    )
                });
                let mut flat_water_ready = true;
                let failed = if self.active_terrain().is_some() {
                    if !self.snapshot_frozen {
                        if let Some(observer) = self
                            .observer
                            .as_ref()
                            .filter(|observer| observer.terrain_elevation.is_some())
                            .cloned()
                        {
                            self.view.center = observer.world;
                            let roll = self.photo_overlay.as_ref().map_or(0., |p| f64::from(p.roll).to_radians());
                            self.view.zoom =
                                self.active_terrain_mut().unwrap().set_rolled_observer_camera(
                                    observer.world,
                                    observer.height(),
                                    observer.yaw,
                                    observer.pitch,
                                    observer.fov,
                                    roll,
                                    observer.panorama_aspect > 0.,
                                    terrain_frame,
                                );
                        } else {
                            let (yaw, tilt) = self.view.orientation.angles();
                            let center = self.view.center;
                            let zoom = self.view.zoom;
                            self.active_terrain_mut()
                                .unwrap()
                                .set_map_camera(center, zoom, yaw, tilt, rect);
                        }
                    }
                    let grid = self.grid;
                    self.active_terrain_mut().unwrap().set_surface_grid(
                        grid.enabled, grid.spacing_m, grid.reference_y,
                    );
                    let material_started = std::time::Instant::now();
                    let failed = self.terrain_base(ui, frame.wgpu_render_state(), rect, dragging);
                    self.frame_timings.materials_ms = material_started.elapsed().as_secs_f64()*1000.;
                    if self.show_terrain && let Some(terrain) = &mut self.terrain {
                        let tracks = if self.observer.is_none() && !self.snapshot_frozen {
                            self.tracks.iter().filter(|track| track.enabled)
                                .flat_map(gps::Track::terrain_layers)
                                .chain(profile_cursor.map(|cursor| cursor.terrain_layer()))
                                .collect()
                        } else {
                            Vec::new()
                        };
                        terrain.set_tracks(tracks);
                    }
                    let terrain_started = std::time::Instant::now();
                    let terrain = self.active_terrain_mut().unwrap();
                    if browsing && image_rect != rect {
                        terrain.show_on_photo(ui, frame, image_rect, painter.clip_rect());
                    } else {
                        terrain.show(ui, frame, rect);
                    }
                    self.frame_timings.terrain_ms = terrain_started.elapsed().as_secs_f64()*1000.;
                    self.mark_view = None;
                    failed
                } else {
                    let (failed, water_ready) = self.paint_base(
                        ui, &painter, flat_water.as_ref(), rect, self.view, dragging,
                        frame.wgpu_render_state(), 0, None,
                    );
                    flat_water_ready = water_ready;
                    failed
                };
                if self.active_terrain().is_none() && self.has_visible_elevation() && flat_water_ready
                    && let Some(state) = frame.wgpu_render_state()
                {
                    let mut has_base = self.show_online_map;
                    for surface in self.surfaces.iter_mut().filter(|surface| surface.enabled) {
                        has_base |= surface.has_enabled_layers();
                        surface.paint_elevation(&painter, rect, &self.view, state, self.surface_lod, has_base);
                    }
                    if !self.snapshot_frozen
                        && let Some(layer) = self.elevation.as_mut().filter(|layer| layer.visible())
                    {
                        layer.paint(&painter, rect, &self.view, state, self.surface_lod, has_base);
                    }
                }
                if let Some(water) = flat_water {
                    let shapes = ui.ctx().graphics_mut(|graphics| {
                        let list = graphics.entry(water.layer_id());
                        std::mem::take(list).all_entries().cloned().collect::<Vec<_>>()
                    });
                    for shape in shapes {
                        painter.with_clip_rect(shape.clip_rect).add(shape.shape);
                    }
                }
                let coverage_projection = self.active_terrain().map(|terrain| terrain.projection());
                if !self.snapshot_frozen && self.observer.is_none()
                    && (!self.show_terrain || self.terrain.is_none())
                    && let (Some(layer), Some(projection)) = (&mut self.elevation, &coverage_projection)
                {
                    layer.paint_vectors(&painter, rect, &self.view, self.surface_lod, Some(projection));
                }
                if let Some(terrain) = &self.terrain_info {
                    terrain.paint_coverage(&painter, rect, &self.view, coverage_projection.as_ref(), &self.terrain_coverage_visibility);
                }
                if self.observer.is_none() && !self.snapshot_frozen
                    && (!self.show_terrain || self.terrain.is_none())
                {
                    for track in self.tracks.iter().filter(|t| t.enabled) {
                        track.paint(&painter, rect, &self.view, coverage_projection.as_ref());
                    }
                    if let Some(cursor) = profile_cursor {
                        cursor.paint(&painter, rect, &self.view, coverage_projection.as_ref());
                    }
                }
                // 範囲はデータの描画と独立して切り替えられる。
                for surface in &self.surfaces {
                    surface.paint_coverage(&painter, rect, &self.view, coverage_projection.as_ref());
                }
                for file in self.points.iter().flat_map(|p| &p.files).filter(|file| file.enabled) {
                    file.info.coverage.paint_on_map(
                        &painter,
                        rect,
                        &self.view,
                        &self.point_coverage_visibility,
                        coverage_projection.as_ref(),
                    );
                }
                let bounds = coverage_projection.as_ref().map_or_else(|| self.view.area(rect), |projection| {
                    let [west, north, east, south] = projection.material_bounds(rect);
                    [[west, north], [east, south]]
                });
                self.range_bounds = Some(bounds);
                if self.show_range_zones {
                    self.range_activity.paint(&painter, rect, &self.view, coverage_projection.as_ref(), bounds, &active_ranges);
                }
                let click_position = response.interact_pointer_pos().filter(|pos| {
                    visible.contains(*pos) && !self.snapshot_frozen && !moving_divider
                        && response.clicked()
                        && !zoom_panel.is_some_and(|r| r.contains(*pos))
                        && !compass_rect.contains(*pos)
                        && !download_actions.is_some_and(|rect| rect.contains(*pos))
                        && !view_actions
                            .as_ref()
                            .is_some_and(|actions| actions.response.rect.contains(*pos))
                });
                let mut boundary_hit = None;
                if self.show_point_markers && self.show_point_shapes && self.observer.is_none()
                    && let Some(points) = &self.points
                {
                    // 表示位置が画面外でも、画面を横切る境界は描く。選択中の線を一番上に重ねる。
                    for index in points.area_indices.iter().copied().filter(|&i| Some(i) != self.selected)
                        .chain(self.selected.filter(|&i| points.point(i).area.is_some()))
                    {
                        let area = points.point(index).area.as_ref().unwrap();
                        if !points.file(index).enabled || (0..2).any(|axis|
                            area.bounds[1][axis] < bounds[0][axis] || area.bounds[0][axis] > bounds[1][axis])
                        {
                            continue;
                        }
                        let stroke = if self.selected == Some(index) {
                            egui::Stroke::new(3_f32, Color32::from_rgb(192, 37, 117))
                        } else if !self.list.matches(index) {
                            egui::Stroke::new(1_f32, Color32::from_gray(140))
                        } else {
                            egui::Stroke::new(1.5_f32, mountain_areas::COLOR)
                        };
                        if area.paint(&painter, rect, &self.view, coverage_projection.as_ref(), stroke, click_position) {
                            boundary_hit = Some(index);
                        }
                    }
                }
                let marker_pointer = click_position.or_else(|| {
                    pointer.filter(|pos| {
                        !dragging
                            && !zoom_panel.is_some_and(|r| r.contains(*pos))
                            && !compass_rect.contains(*pos)
                            && !download_actions.is_some_and(|rect| rect.contains(*pos))
                            && !view_actions
                                .as_ref()
                                .is_some_and(|actions| actions.response.rect.contains(*pos))
                    })
                });
                let markers_started = std::time::Instant::now();
                let terrain_visible = self.show_terrain && self.terrain.is_some();
                let photo_picked = if let Some(photo) = self.photo_overlay.as_mut().filter(|_| self.observer.is_some()) {
                    let comparison = photo.view.comparison_callback(
                        frame.wgpu_render_state(), image_rect, painter.clip_rect(), photo.texture.id(),
                        self.terrain.as_ref().map(|terrain| terrain.rendered_texture()),
                    );
                    if let Some(callback) = comparison {
                        painter.add(callback);
                    } else {
                        photo.paint(&painter, image_rect);
                    }
                    if photo.view.editing && let Some(observer) = &self.observer {
                        photo.preview.paint(&painter, rect, observer, photo.roll);
                    }
                    false
                } else {
                    self.photos.paint_pins(&painter, rect, click_position, terrain_visible, &self.photo_history, |world, height| {
                        match &coverage_projection {
                            Some(projection) => projection.screen_with_scale(rect, world, height),
                            None => Some((self.view.screen(rect, world), self.view.scale())),
                        }
                    })
                };
                // 保存時は拡大範囲の外も含めて元写真全体の山名を配置する。
                let marker_picked = self.paint_markers(
                    ui, &painter, image_rect, marker_pointer.filter(|_| !photo_picked),
                    click_position.is_some() && !photo_picked,
                );
                self.photo_export.finish_frame(ctx, rect);
                self.frame_timings.markers_ms = markers_started.elapsed().as_secs_f64()*1000.;
                if let Some(position) = click_position {
                    self.map_hit_job = None;
                    if photo_picked || marker_picked {
                        if photo_picked {
                            self.marker_popup = false;
                        }
                        self.select_map_pin(ctx, None);
                    } else if let Some(index) = boundary_hit {
                        self.select_map_pin(ctx, None);
                        if let Some(points) = &self.points {
                            if self.list.clear_filter_to_reveal(points, index) {
                                self.mark_view = None;
                            }
                            self.list.reveal(points, index);
                        }
                        self.focus_point(ctx, index);
                        ctx.request_repaint();
                    } else if self.active_terrain().is_some() {
                        self.select_map_pin(ctx, None);
                        self.map_hit_job =
                            Some(self.active_terrain().unwrap().hit_test(ctx, visible, position));
                    } else {
                        let world = self.view.world_at(image_rect, position);
                        self.select_map_pin(
                            ctx,
                            world
                                .iter()
                                .all(|v| (0. ..=1.).contains(v))
                                .then_some(world),
                        );
                    }
                }
                let rect = visible;
                if let Some(world) = self.map_pin {
                    let height = self
                        .map_pin_elevation
                        .filter(|(p, _)| *p == world)
                        .map(|(_, h)| h);
                    let position = self
                        .active_terrain()
                        .and_then(|t| t.projection().screen(image_rect, world, height.unwrap_or(0.)))
                        .unwrap_or_else(|| self.view.screen(image_rect, world));
                    if rect.contains(position) {
                        let coordinates = points::unproject(world);
                        if Self::paint_marker_label(
                            &painter,
                            rect,
                            position,
                            height.map_or_else(
                                || coordinate_label(coordinates),
                                |h| format!("{}　標高 {h:.1} m", coordinate_label(coordinates)),
                            ),
                            Some((ui, MarkerPopup::Pin(coordinates))),
                        ) {
                            self.select_map_pin(ctx, None);
                        } else {
                            painter.circle_filled(position, 5., appearance::ACCENT);
                            painter.circle_stroke(
                                position,
                                5.,
                                egui::Stroke::new(1_f32, Color32::WHITE),
                            );
                        }
                    }
                }
                if failed {
                    painter.text(
                        download_actions.map_or(rect.left_top() + egui::vec2(8., 8.), |actions| {
                            egui::pos2(rect.left() + 8., actions.bottom() + 8.)
                        }),
                        egui::Align2::LEFT_TOP,
                        "一部の地図タイルを取得できません。再試行します。",
                        egui::FontId::proportional(13.),
                        Color32::from_rgb(122, 54, 40),
                    );
                }
                painter.rect_stroke(
                    rect,
                    0,
                    egui::Stroke::new(1_f32, appearance::LINE),
                    egui::StrokeKind::Inside,
                );
                let zoom_label = painter.layout_no_wrap(
                    zoom_text, egui::FontId::proportional(12.), appearance::INK,
                );
                let mut badge_offset = if let Some(panel) = zoom_panel {
                    rect.bottom() - panel.top()
                } else {
                    let position = rect.right_bottom() - zoom_label.size() - egui::vec2(17., 14.);
                    let badge = Rect::from_min_size(position, zoom_label.size()).expand2(egui::vec2(7., 4.));
                    painter.rect_filled(badge, 7, appearance::PAPER);
                    painter.rect_stroke(badge, 7, egui::Stroke::new(1_f32, appearance::LINE), egui::StrokeKind::Inside);
                    painter.galley(position, zoom_label.clone(), appearance::INK);
                    zoom_label.size().y + 16.
                };
                let zoom_height = zoom_label.size().y;
                if !browsing && let Some(observer) = self.observer.as_mut() {
                    let height = observer.height();
                    let mut edited = height;
                    egui::Area::new(egui::Id::new("observer-height-controls"))
                        .order(egui::Order::Foreground)
                        .fixed_pos(rect.right_bottom() - egui::vec2(260., zoom_height + 53.))
                        .show(ctx, |ui| {
                            egui::Frame::new().fill(appearance::PAPER).corner_radius(7).inner_margin(4.).show(ui, |ui| {
                                ui.add_enabled_ui(!self.snapshot_frozen, |ui| ui.horizontal(|ui| {
                                    ui.label("視点標高");
                                    if ui.small_button("−").on_hover_text("1m下げる").clicked() { edited -= 1.; }
                                    ui.add(egui::DragValue::new(&mut edited).speed(0.1).fixed_decimals(1).suffix(" m"))
                                        .on_hover_text("標高を直接入力。Shift＋ホイールでも上下移動できます。");
                                    if ui.small_button("＋").on_hover_text("1m上げる").clicked() { edited += 1.; }
                                }));
                            });
                        });
                    if edited.is_finite() { observer.eye_offset += edited - height; }
                    badge_offset += 36.;
                }
                if let (Some(photo), Some(eye)) = (&mut self.photo_overlay, &self.observer) {
                    photo.remember(eye, &mut self.photo_history);
                }
                let mut stats = performance::CacheStats::default();
                for tiles in &self.tiles {
                    let (images, pending) = tiles.cache_stats();
                    stats.maps += images;
                    stats.map_pending += pending;
                }
                for surface in &self.surfaces {
                    let (images, bytes, pending) = surface.cache_stats();
                    stats.surfaces += images;
                    stats.surface_bytes += bytes;
                    stats.surface_pending += pending;
                }
                if self.show_terrain && let Some(terrain) = &self.terrain {
                    stats.terrain_progress = Some(terrain.loading_progress());
                }
                self.performance.paint(
                    ui,
                    rect,
                    badge_offset,
                    frame.wgpu_render_state(),
                    frame.info().cpu_usage,
                    stats,
                );
                if self.flat_loading.is_some() {
                    egui::Area::new(ui.id().with("gpu-preparing"))
                        .order(egui::Order::Foreground)
                        .movable(false)
                        .pivot(egui::Align2::CENTER_CENTER)
                        .fixed_pos(rect.center())
                        .show(ctx, |ui| {
                            egui::Frame::new()
                                .fill(appearance::PAPER)
                                .corner_radius(8)
                                .inner_margin(10)
                                .stroke(egui::Stroke::new(1_f32, appearance::LINE))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label("GPUの描画準備中…");
                                    });
                                });
                        });
                }
                let latest_download = {
                    let online = self.online_activity.lock().unwrap();
                    let now = std::time::Instant::now();
                    let visible_for = std::time::Duration::from_secs(5);
                    let range = self.range_activity.latest_log().map(|(at, line)| {
                        let finished = self.range_finished_at.map_or(at, |finished| finished.max(at));
                        let hide_at = self.range_job.is_none().then_some(finished + visible_for);
                        (at, "範囲配布", line, hide_at)
                    });
                    let online = online.latest_log().map(|(at, line)| {
                        (at, "オンライン地図", line, Some(at + visible_for))
                    });
                    [range, online]
                        .into_iter()
                        .flatten()
                        .filter(|(_, _, _, hide_at)| hide_at.is_none_or(|deadline| deadline > now))
                        .max_by_key(|(at, _, _, _)| *at)
                        .map(|(_, source, line, hide_at)| {
                            if let Some(deadline) = hide_at {
                                ctx.request_repaint_after(deadline.saturating_duration_since(now));
                            }
                            format!("{source} · {line}")
                        })
                };
                let latest_download_rect = latest_download.map(|line| {
                    egui::Area::new(ui.id().with("map-latest-download"))
                        .order(egui::Order::Foreground)
                        .interactable(false)
                        .pivot(egui::Align2::LEFT_BOTTOM)
                        .fixed_pos(rect.left_bottom() + egui::vec2(10., -10.))
                        .show(ctx, |ui| {
                            egui::Frame::new()
                                .fill(appearance::PAPER)
                                .corner_radius(5)
                                .inner_margin(6)
                                .show(ui, |ui| {
                                    let width = zoom_panel.map_or(rect.width() * 0.75, |p| p.left() - rect.left() - 8.);
                                    ui.set_max_width((width - 22.).max(1.));
                                    ui.add(egui::Label::new(line).truncate());
                                });
                        })
                        .response.rect
                });
                if let Some(terrain) = self.active_terrain() {
                    let pending = terrain.interpolation_pending();
                    let error = terrain.interpolation_error();
                    if self.flat_loading.is_none() && (pending || error.is_some()) {
                        egui::Area::new(ui.id().with("interpolation-preparing"))
                            .order(egui::Order::Foreground)
                            .interactable(false)
                            .pivot(egui::Align2::LEFT_BOTTOM)
                            .fixed_pos(egui::pos2(
                                rect.left() + 10.,
                                latest_download_rect.map_or(rect.bottom() - 10., |badge| badge.top() - 6.),
                            ))
                            .show(ctx, |ui| {
                                egui::Frame::new()
                                    .fill(appearance::PAPER)
                                    .corner_radius(5)
                                    .inner_margin(6)
                                    .show(ui, |ui| {
                                        if let Some(error) = error {
                                            ui.label("高品質補間の準備に失敗しました")
                                                .on_hover_text(error);
                                        } else {
                                            ui.label("高品質補間を準備中…（地図は操作できます）");
                                        }
                                    });
                            });
                    }
                }
                let (from_point, from_coordinate, from_photo, return_to_overview) =
                    view_actions.map_or((false, false, false, false), |actions| actions.inner);
                if from_point {
                    self.enter_observer();
                } else if from_coordinate {
                    self.enter_pin_observer(ctx, None);
                } else if let (true, Some(pin)) = (from_photo, photo_pin) {
                    self.select_map_pin(ctx, Some(pin.world));
                    self.enter_pin_observer(ctx, pin.direction);
                } else if return_to_overview {
                    self.leave_observer();
                }
                paint_compass(
                    &painter,
                    compass_rect.center(),
                    self.observer.as_ref().map_or_else(
                        || self.view.orientation.north(),
                        |observer| {
                            egui::vec2(observer.yaw.sin() as f32, -observer.yaw.cos() as f32)
                        },
                    ),
                );
            });
        self.frame_timings.update_ms = update_started.elapsed().as_secs_f64() * 1000.;
        self.operation_frame_finished(ctx);
    }
}

fn coordinate_label([latitude, longitude]: [f64; 2]) -> String {
    format!("緯度 {latitude:.6}°　経度 {longitude:.6}°")
}

fn paint_compass(painter: &egui::Painter, center: Pos2, north: egui::Vec2) {
    painter.circle(
        center,
        24.,
        appearance::PAPER,
        egui::Stroke::new(1_f32, appearance::LINE),
    );
    let side = egui::vec2(-north.y, north.x);
    for (direction, color) in [
        (north, Color32::from_rgb(177, 57, 47)),
        (-north, appearance::MUTED),
    ] {
        painter.add(egui::Shape::convex_polygon(
            vec![
                center + direction * 11.,
                center + side * 4.,
                center - side * 4.,
            ],
            color,
            egui::Stroke::NONE,
        ));
    }
    painter.text(
        center + north * 17.,
        egui::Align2::CENTER_CENTER,
        "N",
        egui::FontId::proportional(11.),
        appearance::INK,
    );
}

fn install_japanese_font(ctx: &egui::Context) {
    ctx.set_fonts(viewer_fonts());
}

fn viewer_fonts() -> egui::FontDefinitions {
    let mut fonts = egui::FontDefinitions::default();
    for path in [
        "C:/Windows/Fonts/meiryo.ttc",
        "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
        "/System/Library/Fonts/ヒラギノ角ゴシック W4.ttc",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("日本語".into(), FontData::from_owned(bytes).into());
            for family in [FontFamily::Proportional, FontFamily::Monospace] {
                fonts
                    .families
                    .entry(family)
                    .or_default()
                    .push("日本語".into());
            }
            break;
        }
    }
    fonts
}

#[cfg(windows)]
fn windows_graphics(vsync: bool) -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::egui_wgpu::{WgpuConfiguration, WgpuSetup, WgpuSetupCreateNew};

    let setup = WgpuSetupCreateNew::default();
    let descriptor = setup.device_descriptor.clone();
    WgpuConfiguration {
        present_mode: graphics_settings::present_mode(vsync),
        wgpu_setup: WgpuSetup::CreateNew(WgpuSetupCreateNew {
            // 描画先とデバイスの要件を満たす候補から選ぶ。
            native_adapter_selector: Some(Arc::new(move |adapters, surface| {
                adapters
                    .iter()
                    .filter(|adapter| {
                        surface.is_none_or(|surface| adapter.is_surface_supported(surface))
                            && descriptor(adapter)
                                .required_limits
                                .check_limits(&adapter.limits())
                    })
                    .min_by_key(|adapter| {
                        let info = adapter.get_info();
                        windows_gpu_priority(info.device_type, info.backend)
                    })
                    .cloned()
                    .ok_or_else(|| "利用できる描画デバイスがありません".to_owned())
            })),
            ..setup
        }),
        ..Default::default()
    }
}

// 独立 GPU を優先し、同じ種類なら起動時のコンパイル時間を短くするため Vulkan を選ぶ。
#[cfg(any(windows, test))]
fn windows_gpu_priority(
    device: eframe::wgpu::DeviceType,
    backend: eframe::wgpu::Backend,
) -> (bool, bool, bool, bool) {
    use eframe::wgpu::{Backend, DeviceType};
    (
        device == DeviceType::Cpu,
        !matches!(backend, Backend::Vulkan | Backend::Dx12),
        device != DeviceType::DiscreteGpu,
        backend != Backend::Vulkan,
    )
}

fn run() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let mut initial_surface = None;
    let mut terrain_capture = None;
    let file = match args.next() {
        Some(arg) if arg == "--terrain" => {
            let path = PathBuf::from(
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("地形SQLiteを指定してください"))?,
            );
            let surface = args.next().map(PathBuf::from);
            ensure!(
                args.next().is_none(),
                "地形SQLiteと任意の地表SQLiteを指定してください"
            );
            initial_surface = surface;
            Some(path)
        }
        Some(arg) if arg == "--check-terrain-render" => {
            let path = PathBuf::from(
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("地形SQLiteを指定してください"))?,
            );
            let output = PathBuf::from(
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("出力PNGを指定してください"))?,
            );
            initial_surface = args.next().map(PathBuf::from);
            ensure!(
                args.next().is_none(),
                "地形SQLite・出力PNG・任意の地表SQLiteを指定してください"
            );
            terrain_capture = Some(output);
            Some(path)
        }
        Some(arg) if arg == "--check-terrain" => {
            let path = PathBuf::from(
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("地形SQLiteを指定してください"))?,
            );
            ensure!(args.next().is_none(), "地形SQLiteは1つ指定してください");
            return yamamuki_terrain_view::check(&path);
        }
        Some(arg) if arg == "--check-map" => {
            ensure!(args.next().is_none(), "--check-map は引数を取りません");
            return map::check();
        }
        Some(arg) if arg == "--check-surface" => {
            let path = PathBuf::from(
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("地表SQLiteを指定してください"))?,
            );
            ensure!(args.next().is_none(), "地表SQLiteは1つ指定してください");
            return surface::check(&path);
        }
        Some(arg) if arg == "--evaluate-alignments" => {
            return photo_align::evaluate::run(args.map(PathBuf::from).collect());
        }
        Some(arg) if arg == "--check-points" => {
            let path = PathBuf::from(
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("地点ファイルを指定してください"))?,
            );
            let mut points = Points::open(&path)?;
            for path in args.map(PathBuf::from) {
                if !points.contains_path(&path) {
                    points.append(Points::open(&path)?);
                }
            }
            println!("{} 地点を読み込みました", points.len());
            return Ok(());
        }
        Some(path) => Some(PathBuf::from(path)),
        None => None,
    };
    let more_files = args.map(PathBuf::from).collect::<Vec<_>>();
    let client = map::client()?;
    let vsync = graphics_settings::load();
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        #[cfg(windows)]
        wgpu_options: windows_graphics(vsync),
        #[cfg(not(windows))]
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            present_mode: graphics_settings::present_mode(vsync),
            ..Default::default()
        },
        vsync,
        viewport: egui::ViewportBuilder::default()
            .with_app_id(APP_ID)
            .with_inner_size(DEFAULT_WINDOW_SIZE),
        ..Default::default()
    };
    eframe::run_native(
        "山むき・データビューワ",
        options,
        Box::new(move |cc| {
            #[cfg(windows)]
            window_move::install(cc);
            let mut viewer = Viewer::new(&cc.egui_ctx, client, file);
            viewer.queue_files(&cc.egui_ctx, more_files, false);
            viewer.photo_blend = photo_view::BlendSettings::load(cc.storage);
            viewer.photo_history = cc.storage.and_then(|s| eframe::get_value(s, photo_view::KEY)).unwrap_or_default();
            viewer.photo_history.reviews = cc.storage.and_then(|s| eframe::get_value(s, photo_view::REVIEW_KEY)).unwrap_or_default();
            viewer.elevation_preferences = cc
                .storage
                .and_then(|storage| eframe::get_value(storage, ELEVATION_PREFERENCES_KEY))
                .unwrap_or_default();
            if initial_surface.is_some() {
                viewer.show_online_map = false;
            }
            viewer.terrain_overlay = initial_surface;
            viewer.terrain_capture = terrain_capture;
            viewer.show_point_shapes = cc
                .storage
                .and_then(|storage| eframe::get_value(storage, POINT_SHAPES_KEY))
                .unwrap_or(true);
            viewer.show_point_names = cc
                .storage
                .and_then(|storage| eframe::get_value(storage, POINT_NAMES_KEY))
                .unwrap_or(false);
            viewer.map_source = cc
                .storage
                .and_then(|storage| eframe::get_value(storage, MAP_SOURCE_KEY))
                .unwrap_or_default();
            viewer.map_levels = cc
                .storage
                .and_then(|s| eframe::get_value(s, "map_fixed_levels"))
                .unwrap_or_default();
            viewer.lod = cc
                .storage
                .and_then(|storage| eframe::get_value(storage, LOD_KEY))
                .unwrap_or_default();
            viewer.map_borders = cc
                .storage
                .and_then(|s| eframe::get_value(s, "map_borders"))
                .unwrap_or(false);
            viewer.map_level_colors = cc
                .storage
                .and_then(|s| eframe::get_value(s, "map_level_colors"))
                .unwrap_or(false);
            viewer.map_edge_filter = cc
                .storage
                .and_then(|s| eframe::get_value(s, "map_edge_filter"))
                .unwrap_or_default();
            viewer.restore_lod_animation_settings(cc.storage);
            viewer.surface_borders = cc
                .storage
                .and_then(|s| eframe::get_value(s, "surface_borders"))
                .unwrap_or(false);
            viewer.surface_level_colors = cc
                .storage
                .and_then(|s| eframe::get_value(s, "surface_level_colors"))
                .unwrap_or(false);
            viewer.surface_edge_filter = cc
                .storage
                .and_then(|s| eframe::get_value(s, "surface_edge_filter"))
                .unwrap_or_default();
            viewer.surface_lod = cc
                .storage
                .and_then(|storage| eframe::get_value(storage, SURFACE_LOD_KEY))
                .unwrap_or(viewer.lod);
            viewer.surface_palette = cc
                .storage
                .and_then(|storage| eframe::get_value(storage, SURFACE_PALETTE_KEY))
                .unwrap_or_default();
            if let Some(size) = cc
                .storage
                .and_then(|storage| {
                    eframe::get_value::<egui::Vec2>(storage, NORMAL_WINDOW_SIZE_KEY)
                })
                .filter(|size| size.is_finite() && size.x > 0. && size.y > 0.)
            {
                viewer.normal_window_size = size;
            }
            viewer.normal_window_position = cc
                .storage
                .and_then(|storage| eframe::get_value::<Pos2>(storage, NORMAL_WINDOW_POSITION_KEY))
                .filter(|position| position.is_finite());
            Ok(Box::new(viewer))
        }),
    )
    .map_err(|error| anyhow::anyhow!("{error}"))
}

static STARTUP_STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static FIRST_FRAME_MS: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
fn main() -> Result<()> {
    let _ = STARTUP_STARTED.set(std::time::Instant::now());
    diagnostics::install();
    let result = run();
    if let Err(error) = &result {
        diagnostics::record(&format!("終了エラー: {error:#}"));
        #[cfg(target_os = "windows")]
        if !std::env::args_os().nth(1).is_some_and(|a| {
            a == "--check-map"
                || a == "--evaluate-alignments"
                || a == "--check-points"
                || a == "--check-surface"
                || a == "--check-terrain"
                || a == "--check-terrain-render"
        }) {
            rfd::MessageDialog::new()
                .set_title("データビューワ")
                .set_description(format!("{error:#}"))
                .show();
        }
        #[cfg(not(target_os = "windows"))]
        let _ = error;
    }
    result
}

#[derive(Clone, Copy)]
struct ObserverTurn {
    start: f64,
    yaw: f64,
    pitch: f64,
}

impl Observer {
    fn start_turn(&mut self, ctx: &egui::Context) {
        self.turn = Some(ObserverTurn {
            start: ctx.input(|i| i.time),
            yaw: self.yaw,
            pitch: self.pitch,
        });
        ctx.request_repaint();
    }

    fn target_angles(&self, point: &points::Point, terrain: bool) -> Option<[f64; 2]> {
        yamamuki_terrain_view::observer_target_angles(
            self.world,
            self.height(),
            points::project(point.latitude, point.longitude),
            if point.label_samples.is_some() {
                shape_elevation(point.elevation_m.unwrap_or(0.), terrain)
            } else {
                point_list::list_elevation(point).unwrap_or(0.)
            },
        )
    }

    fn height(&self) -> f64 {
        observer_height(
            self.elevation,
            self.camera_ground_elevation.or(self.terrain_elevation),
            self.from_pin,
            self.eye_offset,
        )
    }

    fn update_terrain_elevation(
        &mut self,
        height: f64,
        revision: Option<(u32, i32, i32, u32)>,
    ) {
        // 同じ場所でLODが変わっても、取得済みの視点標高を跳ねさせない。
        if self.height_revision.is_some() && self.camera_ground_elevation.is_none() {
            self.camera_ground_elevation = self.terrain_elevation;
        }
        self.terrain_elevation = Some(height);
        self.height_revision = revision;
    }
}

fn observer_relocated_world(
    world: [f64; 2],
    previous: Option<[f64; 2]>,
    next: [f64; 2],
) -> [f64; 2] {
    previous.map_or(next, |old| {
        let dx = (world[0] - old[0] + 0.5).rem_euclid(1.) - 0.5;
        [
            (next[0] + dx).rem_euclid(1.),
            (next[1] + world[1] - old[1]).clamp(0., 1.),
        ]
    })
}
// eguiはShift＋ホイールの縦入力を横スクロールへ変換する。
fn observer_scroll_delta(delta: egui::Vec2, height: bool) -> f32 {
    if height { delta.x + delta.y } else { delta.y }
}
fn observer_point_hover(
    name: &str,
    world: [f64; 2],
    coordinates: [f64; 2],
    location: &str,
) -> String {
    let km = point_detail::coordinate_distance_km(points::unproject(world), coordinates);
    let distance = if km < 1. {
        format!("{:.0} m", km * 1000.)
    } else {
        format!("{km:.2} km")
    };
    format!("{name}\n現在位置から {distance}\n所在地 {location}")
}
// 同じドラッグ量で画面上の移動量が大きく変わらないよう、投影倍率に合わせる。
fn observer_drag_sensitivity(fov: f64) -> f64 {
    0.006 * (fov * 0.5).tan() / (45f64.to_radians() * 0.5).tan()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_prefers_vulkan_without_switching_to_a_weaker_device() {
        use eframe::wgpu::{Backend::*, DeviceType::*};
        let rank = windows_gpu_priority;
        assert!(rank(DiscreteGpu, Vulkan) < rank(DiscreteGpu, Dx12));
        assert!(rank(IntegratedGpu, Vulkan) < rank(IntegratedGpu, Dx12));
        assert!(rank(DiscreteGpu, Dx12) < rank(IntegratedGpu, Vulkan));
        assert!(rank(IntegratedGpu, Dx12) < rank(Cpu, Vulkan));
        assert!(rank(IntegratedGpu, Dx12) < rank(DiscreteGpu, Gl));
    }

    #[test]
    #[ignore = "実スナップショットで地図の全距離帯のCPU準備を計測する"]
    fn benchmark_external_viewer_material_preparation() -> Result<()> {
        let ctx = egui::Context::default();
        let instance = eframe::wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default(), None))?;
        let format = eframe::wgpu::TextureFormat::Rgba8Unorm;
        let state = eframe::egui_wgpu::RenderState {
            adapter,
            available_adapters: Vec::new(),
            device: device.clone(),
            queue,
            target_format: format,
            renderer: Arc::new(eframe::epaint::mutex::RwLock::new(
                eframe::egui_wgpu::Renderer::new(&device, format, None, 1, false),
            )),
        };
        let client = reqwest::blocking::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:9")?)
            .build()?;
        let mut viewer = Viewer::new(&ctx, client, None);
        let prepared = snapshot::prepare(std::path::Path::new(&std::env::var(
            "YAMAMUKI_VIEWER_TEST_SNAPSHOT",
        )?))?;
        viewer.restore_snapshot(&ctx, Some(&state), prepared)?;
        let rect = Rect::from_min_size(
            Pos2::ZERO,
            egui::vec2(viewer.last_canvas_size[0], viewer.last_canvas_size[1]),
        );
        for i in 0..12 {
            let mut material = 0.;
            let mut markers = 0.;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let start = std::time::Instant::now();
                        viewer.terrain_base(ui, Some(&state), rect, true);
                        material = start.elapsed().as_secs_f64() * 1000.;
                        let start = std::time::Instant::now();
                        viewer.paint_markers(ui, ui.painter(), rect, None, false);
                        markers = start.elapsed().as_secs_f64() * 1000.;
                    });
                },
            );
            std::hint::black_box(output);
            eprintln!("全距離帯CPU frame={i} materials={material:.2}ms markers={markers:.2}ms");
        }
        Ok(())
    }
    #[test]
    fn shift_wheel_height_reads_egui_horizontal_scroll_conversion() {
        let ctx = egui::Context::default();
        let modifiers = egui::Modifiers {
            shift: true,
            ..Default::default()
        };
        let mut observed = 0.;
        let _ = ctx.run(
            egui::RawInput {
                modifiers,
                events: vec![egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: egui::vec2(0., 1.),
                    modifiers,
                }],
                ..Default::default()
            },
            |ctx| {
                ctx.input(|i| {
                    assert_eq!(i.smooth_scroll_delta.y, 0.);
                    observed = observer_scroll_delta(i.smooth_scroll_delta, true);
                })
            },
        );
        assert!(observed > 0., "Shift＋ホイールが高さ変更へ届かない");
        assert_eq!(observer_scroll_delta(egui::vec2(3., 7.), false), 7.);
        assert_eq!(observer_scroll_delta(egui::vec2(-4., 0.), true), -4.);
    }
    #[test]
    fn observer_selection_preserves_manual_horizontal_adjustment() {
        let old = [0.8, 0.4];
        let moved = [0.8001, 0.4002];
        let next = [0.9, 0.3];
        let actual = observer_relocated_world(moved, Some(old), next);
        assert!((actual[0] - 0.9001).abs() < 1e-12);
        assert!((actual[1] - 0.3002).abs() < 1e-12);
        assert_eq!(observer_relocated_world(moved, Some(old), old), moved);
    }
    #[test]
    fn observer_hover_uses_current_eye_and_location() {
        let origin = points::project(0., 0.);
        let label = observer_point_hover("山", origin, [0., 1.], "東京都");
        assert!(label.contains("111.20 km") && label.contains("所在地 東京都"));
        let moved = points::project(0., 1.);
        let label = observer_point_hover("山", moved, [0., 1.], "未判定");
        assert!(label.contains("0 m") && label.contains("所在地 未判定"));
    }
    #[test]
    fn photo_toolbar_stays_below_canvas_and_beside_sidebar() -> Result<()> {
        use eframe::App as _;
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client()?, None);
        viewer.show_online_map = false;
        let world = points::project(35., 138.);
        viewer.enter_observer_at(world, 0., true, None);
        viewer.photo_overlay = Some(photos::test_overlay(&ctx, world));
        let mut frame = eframe::Frame::_new_kittest();
        for (editing, size) in [(false, [1280., 900.]), (true, [900., 600.]), (false, [1280., 900.])] {
            viewer.photo_overlay.as_mut().unwrap().view.editing = editing;
            for _ in 0..3 {
                let _ = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
                        ..Default::default()
                    },
                    |ctx| viewer.update(ctx, &mut frame),
                );
            }
            let panel = |id: &str| egui::containers::panel::PanelState::load(&ctx, egui::Id::new(id)).unwrap().rect;
            let bar = panel("photo-overlay");
            let sidebar = panel("layers-list");
            assert!((bar.left() - sidebar.right()).abs() <= 1.);
            assert!((bar.bottom() - panel("credits").top()).abs() <= 1.);
            assert!(bar.height() > 0. && bar.height() < sidebar.height() / 2.);
        }
        Ok(())
    }

    #[test]
    fn shift_right_drag_rotates_terrain_only_while_aligning() -> Result<()> {
        use eframe::App as _;
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client()?, None);
        viewer.show_online_map = false;
        let world = points::project(35., 138.);
        viewer.enter_observer_at(world, 0., true, None);
        viewer.photo_overlay = Some(photos::test_overlay(&ctx, world));
        let mut frame = eframe::Frame::_new_kittest();
        let mut draw = |viewer: &mut Viewer, modifiers, events| {
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280., 900.))),
                    modifiers,
                    events,
                    ..Default::default()
                },
                |ctx| viewer.update(ctx, &mut frame),
            );
        };
        let start = egui::pos2(700., 550.);
        let shift = egui::Modifiers::SHIFT;
        let button = |pressed| egui::Event::PointerButton {
            pos: start, button: egui::PointerButton::Secondary, pressed, modifiers: shift,
        };
        for editing in [false, true] {
            viewer.photo_overlay.as_mut().unwrap().view.editing = editing;
            draw(&mut viewer, shift, vec![egui::Event::PointerMoved(start)]);
            draw(&mut viewer, shift, vec![button(true)]);
            let angles = |v: &Viewer| {
                let eye = v.observer.as_ref().unwrap();
                (eye.yaw, eye.pitch, eye.fov)
            };
            let before = angles(&viewer);
            draw(&mut viewer, shift, vec![egui::Event::PointerMoved(start + egui::vec2(100., 50.))]);
            let roll = viewer.photo_overlay.as_ref().unwrap().roll;
            assert_eq!(roll, if editing { 2. } else { 0. });
            assert_eq!(angles(&viewer), before);
            if editing {
                assert_eq!(viewer.photo_history.reviews[&PathBuf::from("photo.jpg")].reference.as_ref().unwrap().manual.roll, roll);
                draw(&mut viewer, egui::Modifiers::NONE, vec![egui::Event::PointerMoved(start)]);
                assert_ne!(angles(&viewer), before);
                assert_eq!(viewer.photo_overlay.as_ref().unwrap().roll, roll);
            }
            draw(&mut viewer, shift, vec![button(false)]);
        }
        Ok(())
    }

    #[test]
    fn observer_drag_slows_down_with_zoom_without_changing_direction() {
        let normal = observer_drag_sensitivity(45f64.to_radians());
        let zoomed = observer_drag_sensitivity(15f64.to_radians());
        assert!((normal - 0.006).abs() < 1e-12);
        assert!(zoomed > 0. && zoomed < normal / 3.);
        for degrees in [15f64, 30., 45., 75., 100.] {
            let fov = degrees.to_radians();
            // 投影後の見かけの速度を視野角によらず一定にする。
            assert!(
                (observer_drag_sensitivity(fov) / (fov / 2.).tan()
                    - normal / (45f64.to_radians() / 2.).tan())
                .abs()
                    < 1e-12
            );
        }
    }

    #[test]
    fn elevation_tiles_remain_enabled_in_observer_mode() {
        let ctx = egui::Context::default();
        let dir = tempfile::tempdir().unwrap();
        let manifest = dir.path().join("tiles.json");
        std::fs::write(
            &manifest,
            br#"{"zoom":10,"pixels":512,"step":25,"offset":-50,"nodata":255,"tiles":[[906,401]]}"#,
        )
        .unwrap();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), Some(manifest));
        assert!(viewer.has_visible_elevation());
        assert!(viewer.separates_water());
        viewer.enter_observer_at([0.8, 0.4], 3776., false, None);
        assert!(viewer.has_visible_elevation());
        viewer.leave_observer();
        assert!(viewer.has_visible_elevation());
        viewer.elevation.as_mut().unwrap().enabled = false;
        assert!(!viewer.has_visible_elevation());
        assert!(!viewer.separates_water());
        viewer.settings_open = true;
        viewer.settings_section = SettingsSection::Surface;
        let draw_settings = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(900., 900.))),
            ..Default::default()
        };
        let _ = ctx.run(draw_settings(), |ctx| viewer.settings_window(ctx));
        let output = ctx.run(draw_settings(), |ctx| viewer.settings_window(ctx));
        for label in ["陰影（標高から計算）", "色別標高", "等高線"] {
            assert!(!output.shapes.iter().any(|shape|
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label)),
                "{label} が地表タブに残っている");
        }
    }

    #[test]
    fn water_shapes_follow_the_flat_map_without_terrain() {
        for elevation in [1435., 1454.] {
            assert_eq!(shape_elevation(elevation, false), 0.);
            assert_eq!(shape_elevation(elevation, true), elevation);
        }
    }

    #[test]
    fn observer_can_start_without_terrain_or_with_terrain_hidden() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        for shown in [false, true] {
            viewer.show_terrain = shown;
            viewer.enter_observer_at([0.8, 0.4], 3776., false, None);
            let observer = viewer
                .observer
                .as_ref()
                .expect("地形なしでも景色モードに入る");
            assert_eq!(observer.terrain_elevation, Some(0.));
            assert_eq!(
                observer_height(
                    observer.elevation,
                    observer.terrain_elevation,
                    false,
                    observer.eye_offset
                ),
                3778.
            );
            viewer.update_observer_height(&ctx);
            viewer.leave_observer();
            assert!(viewer.observer.is_none());
        }
        viewer.observer_eye_offset = 30.;
        viewer.observer_fov = 60f64.to_radians();
        viewer.enter_observer_at([0.8, 0.4], 3776., false, None);
        let observer = viewer.observer.as_ref().unwrap();
        assert_eq!(observer.eye_offset, 30.);
        assert_eq!(observer.fov, 60f64.to_radians());
    }
    #[test]
    fn observer_keeps_its_height_when_the_same_location_gets_a_new_lod() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        viewer.enter_observer_at([0.8, 0.4], 0., true, None);
        let observer = viewer.observer.as_mut().unwrap();
        observer.update_terrain_elevation(306.9, Some((11, 1, 1, 0)));
        assert!((observer.height() - 308.9).abs() < 1e-8);

        observer.update_terrain_elevation(333.8, Some((12, 2, 2, 0)));
        assert!((observer.height() - 308.9).abs() < 1e-8);
        assert_eq!(observer.terrain_elevation, Some(333.8));
        assert_eq!(observer.height_revision, Some((12, 2, 2, 0)));
    }

    #[test]
    fn observer_stands_above_both_point_and_current_terrain() {
        assert_eq!(observer_height(100., Some(120.), false, 2.), 122.);
        assert_eq!(observer_height(140., None, true, 2.), 2.);
        assert_eq!(observer_height(140., None, false, 2.), 142.);
        assert_eq!(observer_height(-10., None, false, 2.), 2.);
        assert_eq!(observer_height(140., Some(120.), false, 2.), 142.);
        assert_eq!(observer_height(140., Some(90.), true, 3.), 93.);
        assert_eq!(observer_height(140., Some(200.), true, 3.), 203.);
    }
    #[test]
    fn photo_observer_uses_the_recorded_direction_with_or_without_an_elevation_reply() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        let world = [0.8, 0.4];
        viewer.map_pin = Some(world);
        viewer.enter_pin_observer(&ctx, Some(90.));
        let east = -std::f64::consts::FRAC_PI_2;
        assert_eq!(viewer.observer.as_ref().unwrap().yaw, east);

        viewer.leave_observer();
        viewer.map_pin = Some(world);
        viewer.pin_observer_pending_yaw = Some(east);
        let (send, receive) = mpsc::channel();
        viewer.pin_height_job = Some((world, receive));
        send.send(Ok(500.)).unwrap();
        viewer.receive_pin_elevation();
        let observer = viewer.observer.as_ref().unwrap();
        assert_eq!(observer.yaw, east);
        assert_eq!(observer.elevation, 500.);
    }
    #[test]
    fn coordinate_observer_can_start_with_no_terrain() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        let world = [0.8, 0.4];
        viewer.map_pin = Some(world);
        viewer.enter_pin_observer(&ctx, None);
        let observer = viewer.observer.as_ref().unwrap();
        assert!(observer.from_pin);
        assert_eq!(observer.world, world);
        assert_eq!(observer.terrain_elevation, Some(0.));
        assert_eq!(
            observer_height(
                observer.elevation,
                observer.terrain_elevation,
                true,
                observer.eye_offset
            ),
            2.
        );
    }
    #[test]
    fn clicking_a_coordinate_fetches_height_without_entering_observer() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        let world = [0.8, 0.4];
        viewer.select_map_pin(&ctx, Some(world));
        let (send, receive) = mpsc::channel();
        viewer.pin_height_job = Some((world, receive));
        send.send(Ok(3776.)).unwrap();
        viewer.receive_pin_elevation();
        assert_eq!(viewer.map_pin_elevation, Some((world, 3776.)));
        assert!(viewer.observer.is_none());
        assert!(viewer.pin_height_job.is_none());
        let (send, receive) = mpsc::channel();
        viewer.pin_height_job = Some((world, receive));
        viewer.map_pin = Some([0.7, 0.3]);
        viewer.map_pin_elevation = None;
        send.send(Ok(100.)).unwrap();
        viewer.receive_pin_elevation();
        assert!(viewer.map_pin_elevation.is_none());
        assert!(viewer.observer.is_none());
    }
    #[test]
    fn lod_slider_follows_visible_map_and_surface_levels() {
        use yamamuki_data_sqlite as db;

        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        assert_eq!(viewer.lod_slider_max(), 18);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("surface.sqlite3");
        let conn = db::rusqlite::Connection::open(&path).unwrap();
        db::initialize(&conn).unwrap();
        conn.execute_batch(
            r#"
            INSERT INTO datasets VALUES (1,'test','surface','地表','1',1,'{}');
            INSERT INTO surface_layers VALUES (1,1,'photo','rgb',0,'[]','{}');
            INSERT INTO surface_levels VALUES (1,1,12,'z12',256);
            INSERT INTO surface_tiles VALUES (1,1,12,0,0,1,X'00');
        "#,
        )
        .unwrap();
        let source = surface::Source::open(path).unwrap();
        viewer.surfaces.push(surface::Surface::new(&ctx, source));
        assert_eq!(viewer.lod_slider_max(), 18);

        viewer.map_source = map::Source::Blank;
        assert_eq!(viewer.lod_slider_max(), 14);
        assert_eq!(viewer.surface_lod_slider_max(), 12);
        viewer.show_online_map = false;
        assert_eq!(viewer.lod_slider_max(), 14);
        assert_eq!(viewer.surface_lod_slider_max(), 12);
        viewer.surfaces[0].enabled = false;
        assert_eq!(viewer.lod_slider_max(), 14);
        assert_eq!(viewer.surface_lod_slider_max(), 18);
    }

    #[test]
    fn restores_normal_window_geometry_after_starting_maximized() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        let normal = egui::vec2(920., 650.);
        let expanded = egui::vec2(1600., 1000.);
        let position = egui::pos2(150., 120.);
        viewer.normal_window_size = normal;
        viewer.normal_window_position = Some(position);

        let mut frame = |maximized, size| {
            let mut input = egui::RawInput::default();
            let window = input.viewports.entry(egui::ViewportId::ROOT).or_default();
            window.maximized = Some(maximized);
            window.inner_rect = Some(Rect::from_min_size(Pos2::ZERO, size));
            window.outer_rect = window.inner_rect;
            let mut output = ctx.run(input, |ctx| viewer.track_window_geometry(ctx));
            let commands = output
                .viewport_output
                .remove(&egui::ViewportId::ROOT)
                .unwrap()
                .commands;
            (viewer.normal_window_size, commands)
        };

        let (saved, commands) = frame(true, expanded);
        assert_eq!(saved, normal);
        assert!(commands.is_empty());
        let (saved, commands) = frame(false, expanded);
        assert_eq!(saved, normal);
        assert!(
            matches!(commands.as_slice(), [egui::ViewportCommand::InnerSize(size), egui::ViewportCommand::OuterPosition(pos)] if *size == normal && *pos == position)
        );
        assert!(frame(false, normal).1.is_empty());
    }

    #[test]
    fn layer_list_controls_the_online_map_in_the_left_pane() {
        use eframe::App as _;

        let ctx = egui::Context::default();
        let client = reqwest::blocking::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap())
            .build()
            .unwrap();
        let mut viewer = Viewer::new(&ctx, client, None);
        let mut app_frame = eframe::Frame::_new_kittest();
        let mut frame = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800., 600.))),
                    events,
                    ..Default::default()
                },
                |ctx| viewer.update(ctx, &mut app_frame),
            )
        };
        for _ in 0..3 {
            frame(Vec::new());
        }
        for (label, online_expected) in [
            ("オンライン地図", false),
            ("淡色地図", false),
            ("オンライン地図", true),
            ("オンライン地図", false),
        ] {
            let output = frame(Vec::new());
            let pos = output
                .shapes
                .iter()
                .find_map(|clipped| {
                    let egui::Shape::Text(text) = &clipped.shape else {
                        return None;
                    };
                    let center = text.visual_bounding_rect().center();
                    (text.galley.text() == label
                        && clipped.clip_rect.right() <= 390.
                        && clipped.clip_rect.contains(center))
                    .then_some(center)
                })
                .unwrap_or_else(|| panic!("{label} が左ペインにない"));
            frame(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            let output = frame(Vec::new());
            assert_eq!(
                output.shapes.iter().any(|clipped| {
                    matches!(&clipped.shape, egui::Shape::Text(text)
                    if text.galley.text().starts_with("出典：国土地理院"))
                }),
                online_expected
            );
        }
        let output = frame(Vec::new());
        let text_positions = |label| {
            output.shapes.iter().filter_map(move |clipped| {
                let egui::Shape::Text(text) = &clipped.shape else {
                    return None;
                };
                let center = text.visual_bounding_rect().center();
                (text.galley.text() == label && clipped.clip_rect.contains(center))
                    .then_some(center)
            })
        };
        let pale = text_positions("淡色地図").next().expect("淡色地図の行");
        let info = text_positions("i")
            .find(|pos| (pos.y - pale.y).abs() < 5. && pos.x > pale.x)
            .expect("淡色地図の情報ボタン");
        frame(vec![egui::Event::PointerMoved(info)]);
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerButton {
                pos: info,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        let popup = frame(Vec::new());
        assert!(popup.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Text(text) if text.galley.text() == "画像形式 PNG")
        }));
        assert!(!viewer.show_online_map);
        assert_eq!(viewer.map_source, map::Source::Gsi);
    }

    #[test]
    fn japanese_text_uses_the_same_fallback_in_json() {
        let ctx = egui::Context::default();
        install_japanese_font(&ctx);
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let text = "配布データの編集・加工";
            ctx.fonts(|fonts| {
                if fonts.has_glyphs(&egui::FontId::proportional(13.), text) {
                    assert!(fonts.has_glyphs(&egui::FontId::monospace(13.), text));
                }
            });
        });
    }

    #[test]
    fn focus_turns_from_tsukuba_to_skytree_until_explicit_viewpoint_change() -> Result<()> {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client()?, None);
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../points/landmarks/landmarks.json");
        let peaks = br#"[{"id":"p","name":"Tsukuba","latitude":36.2254,"longitude":140.1068,"elevationM":877}]"#;
        viewer.add_points(&ctx, Points::read(&peaks[..])?);
        viewer.focus_point(&ctx, 0);
        let overview = viewer.view;
        assert_eq!(overview.center, points::project(36.2254, 140.1068));
        viewer.enter_observer();
        viewer.add_points(&ctx, Points::open(&path)?);
        let points = viewer.points.as_ref().unwrap();
        let origin = points.index_of_source(0);
        let target = points.index_of_source(1).unwrap();
        let camera = viewer.observer.as_mut().unwrap();
        camera.yaw = -3.;
        camera.eye_offset = 2.;
        camera.fov = 0.12;
        assert_eq!(viewer.scenery_target(), None);
        viewer.focus_point(&ctx, target);
        assert_eq!(viewer.scenery_target(), Some(target));
        viewer.points.as_mut().unwrap().files[1].enabled = false;
        assert_eq!(viewer.scenery_target(), None);
        viewer.points.as_mut().unwrap().files[1].enabled = true;
        let start = viewer.observer.as_ref().unwrap().turn.unwrap().start;
        viewer.update_observer_turn(&ctx, start + 0.175);
        let halfway = viewer.observer.as_ref().unwrap().yaw;
        assert!((-3.4..-3.).contains(&halfway));
        viewer.update_observer_turn(&ctx, start + 0.4);
        let camera = viewer.observer.as_ref().unwrap();
        assert_eq!(camera.point_index, origin);
        assert_eq!(camera.world, overview.center);
        assert_eq!(camera.height(), 879.);
        assert_eq!(camera.fov, 0.12);
        assert!((0.008..0.010).contains(&camera.pitch));
        assert!((camera.yaw - (2. * halfway + 3.)).abs() < 1e-9);
        assert!(camera.turn.is_none());
        viewer.close_point_file(&ctx, 1);
        assert_eq!(viewer.selected, None);
        assert_eq!(viewer.observer.as_ref().unwrap().point_index, Some(0));
        viewer.add_points(&ctx, Points::open(&path)?);
        viewer.focus_point(&ctx, viewer.points.as_ref().unwrap().index_of_source(1).unwrap());
        viewer.enter_observer();
        let camera = viewer.observer.as_ref().unwrap();
        assert_eq!(camera.point_index, viewer.selected);
        assert_eq!(camera.elevation, 1.9);
        assert_eq!(camera.fov, 0.12);
        viewer.leave_observer();
        assert!(viewer.view == overview);
        Ok(())
    }

    #[test]
    fn closing_point_files_preserves_observer_until_explicit_exit() -> Result<()> {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client()?, None);
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../points/landmarks/landmarks.json");
        let peaks = br#"[{"id":"p","name":"Peak","latitude":36,"longitude":139,"elevationM":2500}]"#;
        viewer.add_points(&ctx, Points::read(&peaks[..])?);
        viewer.add_points(&ctx, Points::open(&path)?);
        let overview = viewer.view;
        viewer.selected = viewer.points.as_ref().unwrap().index_of_source(0);
        viewer.enter_observer();
        let camera = viewer.observer.as_mut().unwrap();
        camera.world = points::project(36.001, 139.002);
        camera.yaw = 1.2;
        camera.pitch = -0.1;
        camera.fov = 0.4;
        camera.eye_offset = 15.;
        let before = camera.clone();
        for _ in 0..2 {
            viewer.close_point_file(&ctx, 0);
            viewer.update_observer_turn(&ctx, 1.);
            viewer.update_observer_height(&ctx);
            let current = viewer.observer.as_ref().expect("景色モードを維持");
            assert_eq!(current.point_index, None);
            assert_eq!(current.world, before.world);
            assert_eq!(current.height(), before.height());
            assert_eq!((current.yaw, current.pitch, current.fov), (before.yaw, before.pitch, before.fov));
        }
        viewer.add_points(&ctx, Points::open(&path)?);
        viewer.update_observer_turn(&ctx, 1.);
        assert_eq!(viewer.observer.as_ref().unwrap().world, before.world);
        viewer.focus_point(&ctx, 0);
        viewer.update_observer_turn(&ctx, 1.);
        assert_eq!(viewer.observer.as_ref().unwrap().world, before.world);
        viewer.enter_observer();
        assert_eq!(viewer.observer.as_ref().unwrap().point_index, Some(0));
        viewer.leave_observer();
        assert!(viewer.view == overview);
        viewer.view.zoom = 14.;
        viewer.view.orientation.orbit(egui::vec2(30., -40.));
        let map = viewer.view;
        viewer.close_point_file(&ctx, 0);
        assert!(viewer.view == map);
        Ok(())
    }

    #[test]
    fn multiple_point_files_keep_selection_and_survive_a_bad_file() -> Result<()> {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client()?, None);
        let dir = tempfile::tempdir()?;
        let first = dir.path().join("first.json");
        let second = dir.path().join("second.json");
        let broken = dir.path().join("broken.json");
        let towers = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../points/landmarks/landmarks.json");
        for (path, name) in [(&first, "山A"), (&second, "山B")] {
            let entry = serde_json::json!([{"id":"same","name":name,"latitude":36.,"longitude":139.,"elevationM":123.}]);
            std::fs::write(path, entry.to_string())?;
        }
        std::fs::write(&broken, "not json")?;
        viewer.add_points(&ctx, Points::open(&first)?);
        viewer.selected = Some(0);
        viewer.queue_files(&ctx, vec![first, broken, second, towers], true);
        let start = std::time::Instant::now();
        while !viewer.file_queue.is_empty() || viewer.loading.is_some() {
            viewer.open_next_file(&ctx);
            viewer.poll_file(&ctx, None);
            assert!(start.elapsed().as_secs() < 10);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(viewer.error.as_ref().unwrap().contains("broken.json"));
        let all = viewer.points.as_mut().unwrap();
        assert_eq!((all.files.len(), all.len(), viewer.list.visible_count()), (3, 5, 5));
        assert_eq!(all.point(viewer.selected.unwrap()).name, "山A");
        all.files[1].enabled = false;
        assert_eq!(all.marks(all.bounds, 1.).len(), 4);
        viewer.selected = all.index_of_source(1);
        viewer.close_point_file(&ctx, 0);
        let left = viewer.points.as_ref().unwrap();
        assert_eq!(left.point(viewer.selected.unwrap()).name, "山B");
        assert_eq!(left.landmark_indices.len(), 3);
        assert_eq!(left.marks(left.bounds, 1.).len(), 3);
        viewer.close_point_file(&ctx, 0);
        assert!(viewer.selected.is_none());
        assert_eq!(viewer.list.visible_count(), 3);
        viewer.close_point_file(&ctx, 0);
        assert!(viewer.points.is_none());
        Ok(())
    }

    #[test]
    fn point_layer_can_toggle_markers_show_info_and_close() {
        use eframe::App as _;
        use yamamuki_data_sqlite as sqlite;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("peaks.sqlite3");
        let db = sqlite::rusqlite::Connection::open(&path).unwrap();
        sqlite::initialize(&db).unwrap();
        db.execute_batch(
            r#"INSERT INTO datasets VALUES(1,'sample-peaks','points','山頂テスト','0.1.0',6,'{"pointCount":2}');
               INSERT INTO point_records VALUES
               (1,1,'east','{"id":"east","name":"東","latitude":36.1,"longitude":138.3}'),
               (1,0,'west','{"id":"west","name":"西","latitude":36.1,"longitude":138.2}');"#,
        )
        .unwrap();
        drop(db);
        let points = Points::open(&path).unwrap();
        assert_eq!(points.len(), 2);
        let first = (0..points.len())
            .find(|&i| points.source_index(i) == 0)
            .unwrap();
        assert_eq!(points.point(first).id, "west");

        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        viewer.show_online_map = false;
        viewer.list.reset(&points);
        viewer.points = Some(points);
        let mut app_frame = eframe::Frame::_new_kittest();
        let mut frame = |viewer: &mut Viewer, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1100., 720.))),
                    events,
                    ..Default::default()
                },
                |ctx| viewer.update(ctx, &mut app_frame),
            )
        };
        let output = frame(&mut viewer, Vec::new());
        let texts = |label| {
            output.shapes.iter().filter_map(move |clipped| {
                let egui::Shape::Text(text) = &clipped.shape else {
                    return None;
                };
                let center = text.visual_bounding_rect().center();
                (text.galley.text() == label && clipped.clip_rect.contains(center))
                    .then_some(center)
            })
        };
        let file_row = texts("peaks.sqlite3").next().expect("地点ファイル行");
        let category = texts("地点データ").next().expect("地点データの分類");
        assert!(category.y < file_row.y);
        assert!(texts("2 地点").any(|pos| (pos.y - category.y).abs() < 5.));
        assert_eq!(texts("地点全体").count(), 0);
        let button_pos = texts("i")
            .find(|pos| (pos.y - file_row.y).abs() < 5.)
            .expect("地点ファイルの情報ボタン");
        let close_pos = texts("閉じる")
            .find(|pos| (pos.y - file_row.y).abs() < 5.)
            .expect("地点ファイルを閉じるボタン");
        let shows_markers = |output: &egui::FullOutput, viewer: &Viewer| {
            output.shapes.iter().any(|clipped| {
                matches!(&clipped.shape, egui::Shape::Mesh(mesh)
                    if viewer.marker_mesh.as_ref().is_some_and(|markers| Arc::ptr_eq(mesh, markers)))
            })
        };
        assert!(shows_markers(&output, &viewer));
        let mut click = |viewer: &mut Viewer, pos| {
            frame(viewer, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(
                    viewer,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
            }
            frame(viewer, Vec::new())
        };
        for expected in [false, true, false] {
            let output = click(&mut viewer, category);
            assert_eq!(shows_markers(&output, &viewer), expected);
            assert!(viewer.points.is_some());
        }
        let output = click(&mut viewer, button_pos);
        for expected in [
            "データセットID sample-peaks",
            "データ版 0.1.0",
            "収録地点数 2",
            "pointCount",
        ] {
            assert!(output.shapes.iter().any(|clipped| {
                matches!(&clipped.shape, egui::Shape::Text(text) if text.galley.text().contains(expected))
            }), "{expected}");
        }
        viewer.point_info = None;
        click(&mut viewer, close_pos);
        assert!(viewer.points.is_none() && viewer.point_info.is_none());
        assert!(viewer.marker_mesh.is_none());
    }

    #[test]
    fn dragging_the_splitter_resizes_the_layer_list() {
        use eframe::App as _;

        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        viewer.show_online_map = false;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test-peaks.json");
        std::fs::write(
            &path,
            br#"[{"id":"gsi:1","name":"Peak","latitude":36.2,"longitude":138.3}]"#,
        )
        .unwrap();
        let points = Points::open(&path).unwrap();
        viewer.list.reset(&points);
        viewer.points = Some(points);
        let mut app_frame = eframe::Frame::_new_kittest();
        let mut frame = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1100., 720.))),
                    events,
                    ..Default::default()
                },
                |ctx| viewer.update(ctx, &mut app_frame),
            )
        };
        let splitter = || {
            ctx.read_response(egui::Id::new("layer-point-splitter"))
                .expect("一覧の境界")
                .rect
                .center()
        };
        let output = frame(Vec::new());
        assert!(output.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Text(text)
                if text.galley.text() == "test-peaks.json"
                    && text.pos.y > 60.
                    && clipped.clip_rect.right() < 550.)
        }));
        for delta in [70., -110.] {
            let start = splitter();
            let end = start + egui::vec2(0., delta);
            let button = |pos, pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(vec![egui::Event::PointerMoved(start)]);
            frame(vec![button(start, true)]);
            frame(vec![egui::Event::PointerMoved(end)]);
            frame(vec![button(end, false)]);
            frame(Vec::new());
            assert!(
                (splitter().y - end.y).abs() <= 1.,
                "start={start:?}, end={end:?}, actual={:?}",
                splitter()
            );
        }
    }

    #[test]
    fn overview_drag_pans_immediately_without_a_terrain_hit() -> Result<()> {
        use eframe::App as _;

        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client()?, None);
        viewer.show_online_map = false;
        viewer.view.orientation.orbit(egui::vec2(25., -130.));
        let mut app_frame = eframe::Frame::_new_kittest();
        let mut frame = |viewer: &mut Viewer, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000., 700.))),
                    events,
                    ..Default::default()
                },
                |ctx| viewer.update(ctx, &mut app_frame),
            )
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        let origin = egui::pos2(550., 280.);
        let middle = origin + egui::vec2(24., 18.);
        let end = middle + egui::vec2(12., -8.);
        for reply_before_drag in [false, true] {
            let _ = frame(&mut viewer, vec![egui::Event::PointerMoved(origin)]);
            let _ = frame(&mut viewer, vec![button(origin, true)]);
            let (send, receive) = mpsc::channel();
            viewer.drag_hit_job = Some(receive);
            if reply_before_drag {
                send.send(Ok(None))?;
            }
            let mut expected = viewer.view;
            let _ = frame(&mut viewer, vec![egui::Event::PointerMoved(middle)]);
            expected.pan(middle - origin);
            assert_eq!(viewer.view.center, expected.center);
            assert!(viewer.drag_hit_job.is_none());
            let _ = frame(&mut viewer, vec![egui::Event::PointerMoved(end)]);
            expected.pan(end - middle);
            assert_eq!(viewer.view.center, expected.center);
            let _ = frame(&mut viewer, vec![button(end, false)]);
            assert_eq!(viewer.view.center, expected.center);
            assert!(viewer.drag_anchor.is_none());
            assert!(viewer.drag_hit_job.is_none());
        }

        let _ = frame(&mut viewer, vec![egui::Event::PointerMoved(origin)]);
        let _ = frame(&mut viewer, vec![button(origin, true)]);
        viewer.drag_started_in_sky = true;
        let (_send, receive) = mpsc::channel();
        viewer.drag_hit_job = Some(receive);
        let before = viewer.view;
        let end = origin + egui::vec2(40., -70.);
        let _ = frame(&mut viewer, vec![egui::Event::PointerMoved(end)]);
        let (yaw, tilt) = viewer.view.orientation.angles();
        let (previous_yaw, previous_tilt) = before.orientation.angles();
        assert!(yaw > previous_yaw && tilt < previous_tilt);
        assert_eq!(viewer.view.center, before.center);
        let _ = frame(&mut viewer, vec![button(end, false)]);

        viewer.enter_observer_at(before.center, 0., true, None);
        let observer = viewer.observer.clone().unwrap();
        let _ = frame(&mut viewer, vec![egui::Event::PointerMoved(origin)]);
        let _ = frame(&mut viewer, vec![button(origin, true)]);
        viewer.drag_started_in_sky = true;
        let (_send, receive) = mpsc::channel();
        viewer.drag_hit_job = Some(receive);
        let _ = frame(&mut viewer, vec![egui::Event::PointerMoved(end)]);
        let turned = viewer.observer.as_ref().unwrap();
        assert!(turned.yaw > observer.yaw && turned.pitch > observer.pitch);
        assert_eq!(turned.world, observer.world);
        assert_eq!(turned.eye_offset, observer.eye_offset);
        assert!(viewer.drag_hit_job.is_none());
        let _ = frame(&mut viewer, vec![button(end, false)]);

        // 地面を押して座標の読み戻しが間に合わない場合も、最初の移動を捨てない。
        for pending in [false, true] {
            let before = viewer.observer.clone().unwrap();
            let _ = frame(&mut viewer, vec![egui::Event::PointerMoved(origin)]);
            let _ = frame(&mut viewer, vec![button(origin, true)]);
            let (send, receive) = mpsc::channel();
            viewer.drag_hit_job = Some(receive);
            if !pending {
                send.send(Ok(None))?;
            }
            assert!(!viewer.drag_started_in_sky);
            let _ = frame(&mut viewer, vec![egui::Event::PointerMoved(middle)]);
            let after = viewer.observer.as_ref().unwrap();
            assert!(after.yaw > before.yaw && after.pitch < before.pitch);
            assert_eq!(after.world, before.world);
            assert_eq!(after.height(), before.height());
            assert!(viewer.drag_hit_job.is_none());
            let _ = frame(&mut viewer, vec![button(middle, false)]);
        }
        Ok(())
    }

    #[test]
    #[ignore = "GPU を使って傾けたマップ上でのドラッグを確認する"]
    fn overview_drag_keeps_the_pressed_terrain_point_when_readback_is_late() -> Result<()> {
        let ctx = egui::Context::default();
        let instance = eframe::wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
            .ok_or_else(|| anyhow::anyhow!("GPU が必要です"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default(), None))?;
        let format = eframe::wgpu::TextureFormat::Rgba8Unorm;
        let state = eframe::egui_wgpu::RenderState {
            adapter,
            available_adapters: Vec::new(),
            device: device.clone(),
            queue,
            target_format: format,
            renderer: Arc::new(eframe::epaint::mutex::RwLock::new(
                eframe::egui_wgpu::Renderer::new(&device, format, None, 1, false),
            )),
        };
        let mut viewer = Viewer::new(&ctx, map::client()?, None);
        let mut terrain = yamamuki_terrain_view::TerrainView::flat(&ctx, &state)?;
        viewer.view.center = [0.885619412286, 0.391843375654];
        viewer.view.zoom = 22.;
        viewer.view.orientation.orbit(egui::vec2(54., -150.));
        let (yaw, tilt) = viewer.view.orientation.angles();
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1000., 700.));
        terrain.restore_camera_height(500.);
        terrain.set_map_camera(viewer.view.center, viewer.view.zoom, yaw, tilt, rect);
        let start = rect.center() + egui::vec2(60., 38.);
        let height = 310.;
        let world = terrain.projection().world_at_height(rect, start, height).unwrap();
        viewer.flat_terrain = Some(terrain);
        let (send, receive) = mpsc::channel();
        viewer.drag_hit_job = Some(receive);
        let center = viewer.view.center;
        let dragged = start + egui::vec2(70., -51.);
        viewer.pan_overview(rect, dragged, dragged - start);
        assert_eq!(viewer.view.center, center);
        assert!(viewer.drag_hit_job.is_some());

        send.send(Ok(Some(yamamuki_terrain_view::Hit { world, height })))?;
        viewer.drag_anchor = viewer.drag_hit_job.take().unwrap().try_recv()??;
        viewer.pan_overview(rect, dragged, egui::Vec2::ZERO);
        let center = viewer.view.center;
        let zoom = viewer.view.zoom;
        let terrain = viewer.active_terrain_mut().unwrap();
        terrain.set_map_camera(center, zoom, yaw, tilt, rect);
        let projected = terrain.projection().screen(rect, world, height).unwrap();
        assert!(projected.distance(dragged) < 1., "{projected:?}, {dragged:?}");
        Ok(())
    }

    #[test]
    fn map_preset_keeps_center_and_does_not_place_a_pin() {
        use eframe::App as _;
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        viewer.show_online_map = false;
        let mut app_frame = eframe::Frame::_new_kittest();
        let mut time = 0.;
        let mut frame = |viewer: &mut Viewer, events| {
            time += 0.05;
            ctx.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000., 700.))),
                time: Some(time), events, ..Default::default()
            }, |ctx| viewer.update(ctx, &mut app_frame))
        };
        for _ in 0..3 { frame(&mut viewer, vec![]); }
        let output = frame(&mut viewer, vec![]);
        let pos = output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(t) if t.galley.text() == "10 km" => Some(t.visual_bounding_rect().center()),
            _ => None,
        }).expect("ズームプリセット");
        let original = viewer.view;
        frame(&mut viewer, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(&mut viewer, vec![egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            }]);
        }
        let latitude = points::unproject(original.center)[0].to_radians();
        let span = 40_075_016.685_578_49 * latitude.cos() * f64::from(viewer.last_canvas_size[0]) / viewer.view.scale();
        assert!((span - 10_000.).abs() < 1.);
        assert_eq!(viewer.view.center, original.center);
        assert!(viewer.view.orientation == original.orientation);
        assert!(viewer.map_pin.is_none() && viewer.map_hit_job.is_none());
    }

    #[test]
    fn lake_popup_copies_coordinates_and_closes_without_moving_or_deselecting() {
        use eframe::App as _;

        let ctx = egui::Context::default();
        let client = reqwest::blocking::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap())
            .build()
            .unwrap();
        let mut viewer = Viewer::new(&ctx, client, None);
        viewer.show_online_map = false;
        let mut app_frame = eframe::Frame::_new_kittest();
        let points = Points::read(r#"[
            {"id":"lake","type":"lake","name":"菅平湖","latitude":36.2,"longitude":138.3,
             "areaM2":123453,"boundingBoxWidthM":774.4,"boundingBoxDepthM":326.3}
        ]"#.as_bytes()).unwrap();
        viewer.list.reset(&points);
        viewer.points = Some(points);
        viewer.view.center = points::project(36.2, 138.3);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut time = 0.;
        let mut frame = |viewer: &mut Viewer, events| {
            time += 0.05;
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000., 700.))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| viewer.update(ctx, &mut app_frame),
            )
        };
        for _ in 0..3 {
            frame(&mut viewer, vec![]);
        }
        let center = viewer.view.center;
        let pos = viewer.mark_view.unwrap().1.center();
        let mut click = |viewer: &mut Viewer, pos| {
            frame(viewer, vec![egui::Event::PointerMoved(pos)]);
            frame(viewer, vec![button(pos, true)]);
            let released = frame(viewer, vec![button(pos, false)]);
            // 選択後に地点詳細の表示で変わる地図の大きさを反映する。
            frame(viewer, vec![]);
            (released.platform_output.commands, frame(viewer, vec![]))
        };
        let (_, output) = click(&mut viewer, pos);
        assert!(viewer.marker_popup);
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(t)
                if t.galley.text().contains("湖面積 123,453 m²　幅 774.4 m　奥行き 326.3 m"))
        }));
        let copy = ctx.read_response(egui::Id::new("map-point-copy")).unwrap();
        let (commands, _) = click(&mut viewer, copy.interact_rect.center());
        assert!(commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if text == "36.200000, 138.300000")
        }));
        assert!(viewer.marker_popup);
        assert_eq!(viewer.selected, Some(0));
        assert_eq!(viewer.view.center, center);
        assert!(viewer.map_pin.is_none());
        let close = ctx.read_response(egui::Id::new("map-point-close")).unwrap();
        click(&mut viewer, close.interact_rect.center());
        assert!(!viewer.marker_popup);
        assert_eq!(viewer.selected, Some(0));
        assert_eq!(viewer.view.center, center);
        assert!(viewer.map_pin.is_none());
        let pos = viewer.mark_view.unwrap().1.center();
        click(&mut viewer, pos);
        assert!(viewer.marker_popup);
    }

    #[test]
    fn map_coordinates_can_be_copied_and_cleared_without_a_points_file() {
        use eframe::App as _;

        let ctx = egui::Context::default();
        let client = reqwest::blocking::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap())
            .build()
            .unwrap();
        let mut viewer = Viewer::new(&ctx, client, None);
        viewer.show_online_map = false;
        let mut app_frame = eframe::Frame::_new_kittest();
        let pos = egui::pos2(500., 350.);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut time = 0.;
        let mut frame = |viewer: &mut Viewer, events| {
            time += 0.05;
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000., 700.))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| viewer.update(ctx, &mut app_frame),
            )
        };
        // フォントやサイドパネルの幅が決まってから地図をクリックする。
        for _ in 0..3 {
            frame(&mut viewer, vec![]);
        }
        frame(&mut viewer, vec![egui::Event::PointerMoved(pos)]);
        frame(&mut viewer, vec![button(pos, true)]);
        let output = frame(&mut viewer, vec![button(pos, false)]);

        let pin = viewer.map_pin.expect("地図にピンを表示");
        let [latitude, longitude] = points::unproject(pin);
        let label = coordinate_label([latitude, longitude]);
        assert!(output.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Text(text) if text.galley.text() == label)
        }));
        // ピンを置いた次のフレームから「選択座標から見る」も表示される。
        // レイアウト更新後のボタンの位置を使い、押下と解放は1回ずつ送る。
        frame(&mut viewer, vec![]);
        frame(&mut viewer, vec![]);
        let button_center = |id| {
            ctx.read_response(egui::Id::new(id))
                .expect("座標ピンの操作ボタン")
                .interact_rect
                .center()
        };
        let copy_button = button_center("map-pin-copy");
        frame(&mut viewer, vec![egui::Event::PointerMoved(copy_button)]);
        frame(&mut viewer, vec![button(copy_button, true)]);
        let copied = frame(&mut viewer, vec![button(copy_button, false)]);
        assert!(copied.platform_output.commands.iter().any(|command| {
            matches!(command, egui::OutputCommand::CopyText(text) if text == &format!("{latitude:.6}, {longitude:.6}"))
        }), "コピー位置 {copy_button:?}、現在の位置 {:?}、出力 {:?}",
            button_center("map-pin-copy"), copied.platform_output.commands);
        assert_eq!(viewer.map_pin, Some(pin));
        let clear_button = button_center("map-pin-close");
        frame(&mut viewer, vec![egui::Event::PointerMoved(clear_button)]);
        frame(&mut viewer, vec![button(clear_button, true)]);
        let output = frame(&mut viewer, vec![button(clear_button, false)]);
        assert!(viewer.map_pin.is_none());
        assert!(!output.shapes.iter().any(|clipped| {
            matches!(&clipped.shape, egui::Shape::Text(text) if text.galley.text() == label)
        }));
    }

    #[test]
    fn hidden_target_draws_translucent_marker_and_name() {
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            let painter = ctx.layer_painter(egui::LayerId::background());
            let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800., 600.));
            let label = Viewer::paint_hidden_target(
                &painter, rect, rect.center(), "東京スカイツリー", points::PointKind::Landmark, 12., 3,
            );
            assert!(label.left() > rect.center().x);
        });
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Circle(c) if (1..128).contains(&c.fill.a()) && c.stroke.color.a() < 128)));
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(t) if t.galley.text() == "東京スカイツリー" && (1..180).contains(&t.fallback_color.a()))));
    }

    #[test]
    fn point_names_follow_the_view_during_grace_and_expire() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        let points = Points::read(
            br#"[{"id":"a","name":"Peak","latitude":36.2,"longitude":138.3},
                 {"id":"b","name":"Other","latitude":36.2,"longitude":138.3}]"#.as_slice(),
        ).unwrap();
        viewer.list.reset(&points);
        viewer.points = Some(points);
        viewer.show_point_names = true;
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800., 600.));
        let world = points::project(36.2, 138.3);
        let frame = |viewer: &mut Viewer, time: f64, offset: f64, indices: &[usize]| {
            viewer.view.center = [world[0] - offset / viewer.view.scale(), world[1]];
            // 指定時刻の可視判定を再現する。画面の位置は実際のカメラから求める。
            viewer.mark_view = Some((viewer.view, rect, viewer.selected));
            viewer.marks = indices.iter().map(|&index| Mark { index, world, matched: true }).collect();
            viewer.marker_mesh = None;
            let output = ctx.run(
                egui::RawInput { screen_rect: Some(rect), time: Some(time), ..Default::default() },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        viewer.paint_markers(ui, ui.painter(), rect, None, false);
                    });
                },
            );
            let names: Vec<_> = output.shapes.iter().filter_map(|shape| {
                let egui::Shape::Text(t) = &shape.shape else { return None };
                Some((t.galley.text().to_owned(), t.pos.x))
            }).collect();
            assert!(names.len() <= 1);
            names.into_iter().next()
        };
        let first = frame(&mut viewer, 0., 0., &[0]).unwrap();
        let held = frame(&mut viewer, 0.1, 30., &[]).unwrap();
        assert_eq!(held.0, first.0);
        assert!((held.1 - first.1 - 30.).abs() < 0.01);
        assert!(frame(&mut viewer, 0.55, 30., &[0]).is_some());
        assert!(frame(&mut viewer, 0.6, 30., &[]).is_some());
        assert!(frame(&mut viewer, 1.09, 30., &[]).is_some());
        assert!(frame(&mut viewer, 1.1, 30., &[]).is_none());
        assert!(frame(&mut viewer, 1.2, 0., &[0]).is_some());
        assert!(frame(&mut viewer, 1.21, 450., &[]).is_none());
        assert!(frame(&mut viewer, 1.22, 0., &[]).is_none());
        // 重なった新しい名前への切り替えを遅らせ、選択操作は直ちに反映する。
        let old = frame(&mut viewer, 2., 0., &[0]).unwrap();
        assert_eq!(frame(&mut viewer, 2.1, 0., &[0, 1]).unwrap(), old);
        assert_ne!(frame(&mut viewer, 2.6, 0., &[0, 1]).unwrap().0, old.0);
        viewer.selected = Some(0);
        assert_eq!(frame(&mut viewer, 2.61, 0., &[0, 1]).unwrap(), old);
        viewer.show_point_names = false;
        assert!(frame(&mut viewer, 2.62, 0., &[0]).is_none());
        viewer.show_point_names = true;
        assert!(frame(&mut viewer, 2.63, 0., &[]).is_none());
    }

    #[test]
    fn selected_marker_does_not_schedule_idle_frames() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        let points = Points::read(
            br#"[{"id":"gsi:1","name":"Peak","latitude":36.2,"longitude":138.3}]"#.as_slice(),
        )
        .unwrap();
        viewer.list.reset(&points);
        viewer.points = Some(points);
        viewer.selected = Some(0);
        viewer.marker_popup = true;
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800., 600.));

        let mut delay = std::time::Duration::ZERO;
        let mut previous_mesh = None;
        for pass in 0..4 {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        viewer.paint_markers(ui, ui.painter(), rect, None, false);
                    });
                },
            );
            delay = output.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            if pass > 0 {
                let mesh = viewer.marker_mesh.as_ref().unwrap();
                assert_eq!(mesh.vertices.len(), 4 * viewer.marks.len());
                assert_eq!(mesh.indices.len(), 6 * viewer.marks.len());
                if let Some(previous) = &previous_mesh {
                    assert!(Arc::ptr_eq(previous, mesh));
                }
                previous_mesh = Some(Arc::clone(mesh));
            }
        }
        assert_eq!(viewer.marks.len(), 1);
        assert_eq!(delay, std::time::Duration::MAX);
    }
}

#[cfg(test)]
mod surface_palette_checks {
    use super::*;
    use eframe::App as _;
    #[derive(Default)]
    struct Storage(std::collections::HashMap<String, String>);
    impl eframe::Storage for Storage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }
        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }
        fn flush(&mut self) {}
    }
    #[test]
    fn photo_blend_survives_close_and_restart() {
        use eframe::App as _;
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        let mut storage = Storage::default();
        assert_eq!(photo_view::BlendSettings::load(Some(&storage)), viewer.photo_blend);
        let settings: photo_view::BlendSettings = ron::from_str(
            "(comparison:Some(Edges),opacity:Some(63),divider:0.32,swapped:true)"
        ).unwrap();
        let mut photo = photos::test_overlay(&ctx, points::project(36., 138.));
        photo.view.blend = settings;
        viewer.photo_overlay = Some(photo);
        viewer.save(&mut storage);
        assert_eq!(photo_view::BlendSettings::load(Some(&storage)), settings);
        viewer.leave_observer();
        assert_eq!(viewer.photo_blend, settings);
        let mut storage = Storage::default();
        viewer.save(&mut storage);
        assert_eq!(photo_view::BlendSettings::load(Some(&storage)), settings);
    }

    #[test]
    fn photo_alignment_survives_restart_and_stays_with_its_photo() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        let world = points::project(36., 138.);
        viewer.enter_observer_at(world, 0., true, None);
        let mut photo = photos::test_overlay(&ctx, world);
        photo.source = "山の写真.jpg".into();
        let eye = viewer.observer.as_mut().unwrap();
        photo.restore(eye, &viewer.photo_history);
        let restored = photo.source.clone();
        assert!(!photo.view.editing);
        photo.view.editing = true;
        photo.set_eye(eye, [12., -3.], 1250.);
        eye.yaw = -1.25;
        eye.pitch = 0.1;
        eye.fov = 0.8;
        photo.roll = 3.;
        photo.remember(eye, &mut viewer.photo_history);
        viewer.leave_observer();
        let mut storage = Storage::default();
        viewer.save(&mut storage);
        let history: photo_view::History = eframe::get_value(&storage, photo_view::KEY).unwrap();
        viewer.enter_observer_at(world, 0., true, None);
        let eye = viewer.observer.as_mut().unwrap();
        let saved: &photo_view::Calibration = history.get(&restored).unwrap();
        assert_eq!(saved.position(None), Some(photo.coordinates));
        assert_eq!(saved.position(Some([34., 135.])), None);
        let mut other = photos::test_overlay(&ctx, world);
        other.restore(eye, &history);
        assert_eq!(other.offset, [0.; 2]);
        let mut reopened = photos::test_overlay(&ctx, world);
        reopened.source = restored;
        reopened.restore(eye, &history);
        assert_eq!(reopened.offset, [12., -3.]);
        assert_eq!(eye.world, reopened.camera_world());
        assert_eq!((eye.height(), eye.yaw, eye.pitch, eye.fov, reopened.roll), (1250., -1.25, 0.1, 0.8, 3.));
        assert!(!reopened.view.editing);
    }

    #[test]
    fn terrain_settings_hide_removed_elevation_modes() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, map::client().unwrap(), None);
        viewer.settings_open = true;
        viewer.settings_section = SettingsSection::Terrain;
        let mut visible = false;
        let mut terrain_controls = false;
        for _ in 0..3 {
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1000., 800.))),
                    ..Default::default()
                },
                |ctx| viewer.settings_window(ctx),
            );
            visible = output.shapes.iter().any(
                |s| matches!(&s.shape, egui::Shape::Text(t) if matches!(t.galley.text(), "標高別の色分け" | "等高線（100 m ごと）")),
            );
            terrain_controls |= output.shapes.iter().any(
                |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "精細度"),
            );
        }
        assert!(!visible, "削除済みの地形設定が表示されている");
        assert!(terrain_controls, "未読込でも地形設定を表示する");
    }
    #[test]
    fn elevation_settings_survive_reopen_and_restart() -> Result<()> {
        use yamamuki_data_sqlite as db;

        let ctx = egui::Context::default();
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("surface.sqlite3");
        let conn = db::rusqlite::Connection::open(&path)?;
        db::initialize(&conn)?;
        conn.execute_batch(
            r#"
            INSERT INTO datasets VALUES (1,'test','surface','test','sample',2,'{}');
            INSERT INTO surface_layers VALUES (1,1,'elevation','elevation',1,'[]',
                '{"metersPerCode":25,"offsetMeters":-50,"noData":255}');
            INSERT INTO surface_levels VALUES (1,1,12,'z12',512);
            INSERT INTO surface_tiles VALUES (1,1,12,0,0,2,X'00');
            "#,
        )?;
        let expected = serde_json::json!({
            "enabled": true, "bands": false, "hillshade": true, "shade_strength": 45,
            "shade_blur_meters": 165, "contours": true, "vector_lines": false, "fixed_lod": 12,
        });
        let mut viewer = Viewer::new(&ctx, map::client()?, None);
        viewer.add_surface(&ctx, surface::Source::open(path.clone())?);
        let mut state = viewer.surfaces[0].snapshot();
        state.elevation = Some(serde_json::from_value(expected.clone())?);
        viewer.surfaces[0].restore_options(&state)?;
        let assert_options = |viewer: &Viewer| -> Result<()> {
            assert_eq!(
                serde_json::to_value(&viewer.surfaces[0].snapshot().elevation)?,
                expected
            );
            Ok(())
        };
        viewer
            .surfaces
            .remove(0)
            .save_elevation_preferences(&mut viewer.elevation_preferences);
        viewer.add_surface(&ctx, surface::Source::open(path.clone())?);
        assert_options(&viewer)?;

        let mut storage = Storage::default();
        viewer.save(&mut storage);
        let mut restored = Viewer::new(&ctx, map::client()?, None);
        restored.elevation_preferences =
            eframe::get_value(&storage, ELEVATION_PREFERENCES_KEY).unwrap();
        restored.add_surface(&ctx, surface::Source::open(path)?);
        assert_options(&restored)
    }

    #[test]
    fn settings_reset_is_limited_to_selected_tab() {
        let ctx = egui::Context::default();
        let client = reqwest::blocking::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap())
            .build()
            .unwrap();
        let mut viewer = Viewer::new(&ctx, client, None);
        viewer.map_borders = true;
        viewer.map_lod_animation = false;
        viewer.map_edge_filter = Interpolation::Nearest;
        viewer.surface_borders = true;
        viewer.surface_lod_animation = false;
        viewer.surface_edge_filter = Interpolation::Nearest;
        viewer.surface_palette = surface_palette::Palette::Contrast;
        viewer.show_point_names = true;
        viewer.show_point_shapes = false;
        viewer.settings_section = SettingsSection::OnlineMap;
        viewer.reset_settings_section();
        assert!(!viewer.map_borders);
        assert!(viewer.map_lod_animation);
        assert_eq!(viewer.map_edge_filter, Interpolation::Bilinear);
        assert_eq!(viewer.surface_edge_filter, Interpolation::Nearest);
        assert!(viewer.surface_borders && viewer.show_point_names);
        assert!(!viewer.surface_lod_animation);
        viewer.settings_section = SettingsSection::Surface;
        viewer.reset_settings_section();
        assert!(!viewer.surface_borders);
        assert!(viewer.surface_lod_animation);
        assert_eq!(viewer.surface_edge_filter, Interpolation::Bilinear);
        assert_eq!(viewer.surface_palette, surface_palette::Palette::default());
        assert!(viewer.show_point_names);
        viewer.settings_section = SettingsSection::Points;
        viewer.reset_settings_section();
        assert!(!viewer.show_point_names);
        assert!(viewer.show_point_shapes);
        // 未読込のタブでも安全に操作できる。
        viewer.settings_section = SettingsSection::Terrain;
        viewer.reset_settings_section();
        viewer.settings_section = SettingsSection::Observer;
        viewer.reset_settings_section();
    }

    #[test]
    fn lod_animation_settings_are_independent_and_saved() {
        let ctx = egui::Context::default();
        let mut viewer = Viewer::new(&ctx, reqwest::blocking::Client::new(), None);
        assert!(viewer.map_lod_animation && viewer.surface_lod_animation);
        viewer.settings_open = true;
        let mut tick = 0.;
        let mut frame = |v: &mut Viewer, events| {
            tick += 0.02;
            ctx.run(
                egui::RawInput {
                    time: Some(tick),
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1100., 800.))),
                    events,
                    ..Default::default()
                },
                |ctx| v.settings_window(ctx),
            )
        };
        for section in [SettingsSection::OnlineMap, SettingsSection::Surface] {
            viewer.settings_section = section;
            frame(&mut viewer, vec![]);
            let out = frame(&mut viewer, vec![]);
            let at = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == "レベル切り替えをアニメーション" => {
                        Some(t.pos + t.galley.rect.center().to_vec2())
                    }
                    _ => None,
                })
                .expect("アニメーション設定が表示されていない");
            for pressed in [true, false] {
                frame(
                    &mut viewer,
                    vec![
                        egui::Event::PointerMoved(at),
                        egui::Event::PointerButton {
                            pos: at,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                );
            }
            assert!(!viewer.map_lod_animation);
            if matches!(section, SettingsSection::OnlineMap) {
                assert!(viewer.surface_lod_animation);
            } else {
                assert!(!viewer.surface_lod_animation);
            }
        }
        let mut storage = Storage::default();
        viewer.save(&mut storage);
        let mut restored = Viewer::new(&ctx, reqwest::blocking::Client::new(), None);
        restored.restore_lod_animation_settings(Some(&storage));
        assert!(!restored.map_lod_animation && !restored.surface_lod_animation);
        restored.restore_lod_animation_settings(None);
        assert!(restored.map_lod_animation && restored.surface_lod_animation);
    }

    #[test]
    fn palette_menu_selects_and_saves_the_display_colors() {
        let ctx = egui::Context::default();
        let client = reqwest::blocking::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:9").unwrap())
            .build()
            .unwrap();
        let mut viewer = Viewer::new(&ctx, client, None);
        assert_eq!(viewer.map_edge_filter, Interpolation::Bilinear);
        assert_eq!(viewer.surface_edge_filter, Interpolation::Bilinear);
        let mut app_frame = eframe::Frame::_new_kittest();
        let mut frame = |viewer: &mut Viewer, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1100., 700.))),
                    events,
                    ..Default::default()
                },
                |ctx| viewer.update(ctx, &mut app_frame),
            )
        };
        let find = |output: &egui::FullOutput, label: &str| {
            output
                .shapes
                .iter()
                .rev()
                .find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.pos + t.galley.rect.center().to_vec2())
                    }
                    _ => None,
                })
                .expect(label)
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        frame(&mut viewer, vec![]);
        let output = frame(&mut viewer, vec![]);
        let at = find(&output, "設定");
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(at), button(at, true)],
        );
        frame(&mut viewer, vec![button(at, false)]);
        let output = frame(&mut viewer, vec![]);
        let at = find(&output, "地表");
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(at), button(at, true)],
        );
        frame(&mut viewer, vec![button(at, false)]);
        let output = frame(&mut viewer, vec![]);
        let at = find(&output, "高コントラスト");
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(at), button(at, true)],
        );
        frame(&mut viewer, vec![button(at, false)]);
        assert_eq!(viewer.surface_palette, surface_palette::Palette::Contrast);
        let mut storage = Storage::default();
        viewer.save(&mut storage);
        let saved: surface_palette::Palette =
            eframe::get_value(&storage, SURFACE_PALETTE_KEY).unwrap();
        assert_eq!(saved, surface_palette::Palette::Contrast);
        let output = frame(&mut viewer, vec![]);
        let at = find(&output, "バイリニア");
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(at), button(at, true)],
        );
        frame(&mut viewer, vec![button(at, false)]);
        let output = frame(&mut viewer, vec![]);
        let at = find(&output, "輪郭優先");
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(at), button(at, true)],
        );
        frame(&mut viewer, vec![button(at, false)]);
        assert_eq!(viewer.surface_edge_filter, Interpolation::Edge);
        assert_eq!(
            viewer.map_edge_filter,
            Interpolation::Bilinear,
            "地表と地図の設定が連動している"
        );
        viewer.save(&mut storage);
        assert_eq!(
            eframe::get_value::<Interpolation>(&storage, "surface_edge_filter"),
            Some(Interpolation::Edge)
        );
        let output = frame(&mut viewer, vec![]);
        let at = find(&output, "オンライン地図");
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(at), button(at, true)],
        );
        frame(&mut viewer, vec![button(at, false)]);
        let output = frame(&mut viewer, vec![]);
        let at = find(&output, "バイリニア");
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(at), button(at, true)],
        );
        frame(&mut viewer, vec![button(at, false)]);
        let output = frame(&mut viewer, vec![]);
        let at = find(&output, "輪郭優先");
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(at), button(at, true)],
        );
        frame(&mut viewer, vec![button(at, false)]);
        assert_eq!(viewer.map_edge_filter, Interpolation::Edge);
        viewer.save(&mut storage);
        assert_eq!(
            eframe::get_value::<Interpolation>(&storage, "map_edge_filter"),
            Some(Interpolation::Edge)
        );
        let output = frame(&mut viewer, vec![]);
        let at = find(&output, "輪郭優先");
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(at), button(at, true)],
        );
        frame(&mut viewer, vec![button(at, false)]);
        let output = frame(&mut viewer, vec![]);
        let at = find(&output, "最近傍");
        frame(
            &mut viewer,
            vec![egui::Event::PointerMoved(at), button(at, true)],
        );
        frame(&mut viewer, vec![button(at, false)]);
        assert_eq!(viewer.map_edge_filter, Interpolation::Nearest);
        assert_eq!(viewer.surface_edge_filter, Interpolation::Edge);
        viewer.save(&mut storage);
        assert_eq!(
            eframe::get_value::<Interpolation>(&storage, "map_edge_filter"),
            Some(Interpolation::Nearest)
        );
        eframe::set_value(&mut storage, "map_edge_filter", &false);
        assert_eq!(
            eframe::get_value::<Interpolation>(&storage, "map_edge_filter"),
            Some(Interpolation::Bilinear)
        );
    }
}

#[cfg(test)]
mod terrain_file_tests {
    use super::*;
    use yamamuki_data_sqlite as db;
    fn fixture() -> tempfile::NamedTempFile {
        let file = tempfile::Builder::new()
            .suffix(".sqlite3")
            .tempfile()
            .unwrap();
        let mut conn = db::rusqlite::Connection::open(file.path()).unwrap();
        db::initialize(&conn).unwrap();
        yamamuki_terrain::fixture::create(&mut conn).unwrap();
        file
    }
    #[test]
    fn ordinary_file_loading_detects_terrain() {
        let file = fixture();
        assert!(
            matches!(read_file(file.path().to_owned()).unwrap(),OpenedFile::Terrain(path) if path==file.path())
        );
    }
    #[test]
    fn mixed_sqlite_opens_as_terrain() {
        let file = fixture();
        let conn = db::rusqlite::Connection::open(file.path()).unwrap();
        conn.execute("INSERT INTO datasets(id,kind,title,data_version,format_version,metadata_json) VALUES('surface','surface','地表','test',1,'{}')",[]).unwrap();
        assert!(matches!(
            read_file(file.path().to_owned()).unwrap(),
            OpenedFile::Terrain(_)
        ));
    }
    #[test]
    fn unknown_terrain_version_is_rejected() {
        let file = fixture();
        let conn = db::rusqlite::Connection::open(file.path()).unwrap();
        conn.execute("UPDATE datasets SET format_version=99", [])
            .unwrap();
        assert!(read_file(file.path().to_owned()).is_err());
    }
}
