use crate::{elevation_render, map, surface};
use anyhow::{Context, Result, ensure};
use eframe::{egui, egui_wgpu::RenderState};
use egui::{Color32, Pos2, Rect};
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{Cursor, Read},
    path::PathBuf,
    sync::{Arc, mpsc},
};
use yamamuki_data_sqlite as db;

const BATCH: usize = 16;
const SOURCE_CACHE_TILES: usize = 32;
const MIN_AUTO_CONTOUR_LOD: u32 = 8;
type RasterQuad = (map::Tile, [Pos2; 4], elevation_render::Texture);
struct RasterPass {
    tiles: Vec<RasterQuad>,
    style: [f32; 7],
    multiply: bool,
}
pub const SOURCE: &str = "https://maps.gsi.go.jp/development/demtile.html";

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Raster,
    Vector,
}
type Key = (map::Tile, Kind);

#[derive(Deserialize)]
struct Metadata {
    zoom: u32,
    pixels: u32,
    step: f32,
    offset: f32,
    nodata: u8,
    tiles: Vec<[u32; 2]>,
}

struct Line {
    height: i16,
    points: Vec<[f32; 2]>,
}
enum Loaded {
    Raster(Vec<u8>),
    Vector(Vec<Line>),
}

pub struct SqliteSource {
    dataset: i64,
    pub(crate) layer: i64,
    encoding: db::ElevationEncoding,
    image_format: &'static str,
    levels: Vec<db::SurfaceLevel>,
    tiles: HashSet<map::Tile>,
    pub credits: Vec<String>,
}

impl SqliteSource {
    pub fn read(
        conn: &db::rusqlite::Connection,
        dataset: &db::Dataset,
        layer: db::SurfaceLayer,
    ) -> Result<Self> {
        ensure!(
            dataset.format_version == db::SURFACE_ELEVATION_VERSION && layer.id == "elevation",
            "標高レイヤーの版またはIDが不正です"
        );
        let levels = db::surface_levels(conn, dataset.key, layer.key)?;
        ensure!(
            !levels.is_empty() && levels.iter().all(|level| level.pixels <= 4094),
            "標高レイヤーのレベル定義が不正です"
        );
        let mut formats = HashSet::new();
        let tiles = conn
            .prepare(
                "SELECT z,x,y,encoding FROM surface_tiles WHERE dataset_key=?1 AND layer_key=?2",
            )?
            .query_map((dataset.key, layer.key), |row| {
                formats.insert(row.get::<_, i64>(3)?);
                Ok(map::Tile {
                    z: row.get(0)?,
                    x: row.get(1)?,
                    y: row.get(2)?,
                })
            })?
            .collect::<db::rusqlite::Result<HashSet<_>>>()?;
        ensure!(!tiles.is_empty(), "標高タイルがありません");
        let image_format = match (formats.contains(&1), formats.contains(&2), formats.len()) {
            (true, false, 1) => "8 ビット PNG",
            (false, true, 1) => "8 ビット可逆 WebP",
            (true, true, 2) => "8 ビット PNG・可逆 WebP",
            _ => anyhow::bail!("未対応の標高画像形式です"),
        };
        let credits = dataset.metadata["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|source| {
                source["name"]
                    .as_str()
                    .is_some_and(|name| layer.source_names.iter().any(|value| value == name))
            })
            .filter_map(|source| {
                source["attribution"]
                    .as_str()
                    .or_else(|| source["name"].as_str())
            })
            .map(str::to_owned)
            .collect();
        Ok(Self {
            dataset: dataset.key,
            layer: layer.key,
            levels,
            tiles,
            credits,
            image_format,
            encoding: serde_json::from_value::<db::ElevationEncoding>(layer.settings)?
                .validate()?,
        })
    }

    pub(crate) fn levels(&self) -> &[db::SurfaceLevel] {
        &self.levels
    }

    pub(crate) fn append(&mut self, other: Self) -> Result<()> {
        ensure!(
            self.dataset == other.dataset && self.layer == other.layer && self.encoding == other.encoding,
            "標高区画のレイヤー番号または変換設定が一致しません"
        );
        for level in other.levels {
            if let Some(existing) = self.levels.iter().find(|existing| existing.z == level.z) {
                ensure!(existing == &level, "標高区画のレベル定義が一致しません");
            } else {
                self.levels.push(level);
            }
        }
        self.levels.sort_by_key(|level| level.z);
        self.tiles.extend(other.tiles);
        if self.image_format != other.image_format {
            self.image_format = "8 ビット PNG・可逆 WebP";
        }
        Ok(())
    }

    pub fn bounds(&self) -> [[f64; 2]; 2] {
        tile_bounds(&self.tiles)
    }

    pub fn level_summary(&self) -> String {
        level_summary(&self.levels)
    }

    pub fn show_encoding(&self, ui: &mut egui::Ui) {
        show_encoding(ui, self.encoding, self.image_format);
    }
}

fn level_summary(levels: &[db::SurfaceLevel]) -> String {
    levels
        .iter()
        .map(|level| format!("z{}", level.z))
        .collect::<Vec<_>>()
        .join(" / ")
}

fn show_encoding(ui: &mut egui::Ui, encoding: db::ElevationEncoding, image_format: &str) {
    ui.label(format!("形式 {image_format}"));
    ui.label(format!(
        "標高（m） = 画素値 × {} {:+}",
        encoding.meters_per_code, encoding.offset_meters
    ));
    ui.label(format!("欠損値 {}", encoding.no_data));
}

enum Input {
    Files(PathBuf),
    Sqlite {
        path: PathBuf,
        shards: Option<Arc<crate::surface::shards::Catalog>>,
        dataset: i64,
        layer: i64,
    },
}
enum Reader {
    Files(PathBuf),
    Sqlite {
        connection: Box<dyn crate::surface::TileReader>,
        dataset: i64,
        layer: i64,
    },
}
impl Input {
    fn open(self) -> Result<Reader> {
        Ok(match self {
            Self::Files(path) => Reader::Files(path),
            Self::Sqlite {
                path,
                shards,
                dataset,
                layer,
            } => Reader::Sqlite {
                connection: match shards {
                    Some(catalog) => Box::new(crate::surface::shards::Reader::new(catalog)),
                    None => Box::new(db::open(&path)?),
                },
                dataset,
                layer,
            },
        })
    }
}

pub struct Layer {
    pub path: PathBuf,
    pub enabled: bool,
    pub bands: bool,
    pub hillshade: bool,
    pub(crate) precomputed_hillshade: Option<bool>,
    shade_strength: u8,
    shade_blur_meters: u8,
    pub webp_lines: bool,
    pub vector_lines: bool,
    pub error: Option<String>,
    pub fixed_lod: Option<u32>,
    partial_range: bool,
    encoding: db::ElevationEncoding,
    levels: Vec<db::SurfaceLevel>,
    tiles: HashSet<map::Tile>,
    bounds: Option<[[f64; 2]; 2]>,
    request: mpsc::Sender<(Key, u32)>,
    receive: mpsc::Receiver<(Key, Result<Loaded>)>,
    pending: HashSet<Key>,
    failed: HashSet<Key>,
    raster: HashMap<map::Tile, elevation_render::Texture>,
    vectors: HashMap<map::Tile, Vec<Line>>,
    renderer: Option<elevation_render::Renderer>,
    displayed_lod: Option<u32>,
    displayed_contour_lod: Option<u32>,
}

#[derive(Clone, Copy, serde::Deserialize)]
enum LegacyHillshadeMode {
    Off,
    Precomputed,
    Calculated,
}

#[derive(Clone, Copy)]
pub(crate) enum DisplayLayer {
    Hillshade,
    Contours,
    Bands,
    VectorContours,
}

impl DisplayLayer {
    pub(crate) const STANDARD: [Self; 3] = [Self::Hillshade, Self::Contours, Self::Bands];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Hillshade => "陰影（標高から計算）",
            Self::Contours => "等高線",
            Self::Bands => "色別標高",
            Self::VectorContours => "ベクトルの等高線",
        }
    }

    pub(crate) fn enabled(self, layer: &mut Layer) -> &mut bool {
        match self {
            Self::Hillshade => &mut layer.hillshade,
            Self::Contours => &mut layer.webp_lines,
            Self::Bands => &mut layer.bands,
            Self::VectorContours => &mut layer.vector_lines,
        }
    }
}

#[derive(Clone, serde::Serialize, Deserialize)]
pub(crate) struct DisplayOptions {
    enabled: bool,
    bands: bool,
    hillshade: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    precomputed_hillshade: Option<bool>,
    #[serde(default, skip_serializing)]
    hillshade_mode: Option<LegacyHillshadeMode>,
    #[serde(default = "default_shade_strength")]
    shade_strength: u8,
    #[serde(default = "default_shade_blur_meters")]
    shade_blur_meters: u8,
    contours: bool,
    #[serde(default)]
    vector_lines: bool,
    fixed_lod: Option<u32>,
}

const fn default_shade_strength() -> u8 {
    70
}

const MAX_SHADE_BLUR_METERS: u8 = 180;
pub(crate) const RASTER_HALO: usize = 14;

const fn default_shade_blur_meters() -> u8 {
    120
}

impl Layer {
    pub fn visible(&self) -> bool {
        self.enabled && (self.bands || self.hillshade || self.webp_lines || self.vector_lines)
    }

    pub fn open(path: PathBuf, ctx: &egui::Context) -> Result<Self> {
        let metadata: Metadata = serde_json::from_slice(&fs::read(&path)?)?;
        let encoding = db::ElevationEncoding {
            meters_per_code: metadata.step,
            offset_meters: metadata.offset,
            no_data: metadata.nodata,
        }
        .validate()?;
        ensure!(
            metadata.zoom <= 30
                && (1..=4094).contains(&metadata.pixels)
                && !metadata.tiles.is_empty(),
            "標高タイル一覧の形式に対応していません"
        );
        let side = 1 << metadata.zoom;
        ensure!(
            metadata.tiles.iter().all(|&[x, y]| x < side && y < side),
            "標高タイルの座標が範囲外です"
        );
        let tiles = metadata
            .tiles
            .into_iter()
            .map(|[x, y]| map::Tile {
                z: metadata.zoom,
                x,
                y,
            })
            .collect();
        let bounds = tile_bounds(&tiles);
        let directory = path
            .parent()
            .context("標高ファイルのディレクトリがありません")?
            .to_owned();
        let levels = vec![db::SurfaceLevel {
            z: metadata.zoom,
            lod: format!("z{}", metadata.zoom),
            pixels: metadata.pixels,
        }];
        Ok(Self::new(
            path,
            Input::Files(directory),
            encoding,
            levels,
            tiles,
            Some(bounds),
            ctx,
        ))
    }

    pub fn from_sqlite(
        path: PathBuf,
        shards: Option<Arc<crate::surface::shards::Catalog>>,
        source: &SqliteSource,
        ctx: &egui::Context,
    ) -> Self {
        let partial_range = shards.is_some();
        let input = Input::Sqlite {
            path: path.clone(),
            shards,
            dataset: source.dataset,
            layer: source.layer,
        };
        let mut layer = Self::new(
            path,
            input,
            source.encoding,
            source.levels.clone(),
            source.tiles.clone(),
            None,
            ctx,
        );
        layer.enabled = false;
        layer.partial_range = partial_range;
        layer
    }

    fn new(
        path: PathBuf,
        input: Input,
        encoding: db::ElevationEncoding,
        levels: Vec<db::SurfaceLevel>,
        tiles: HashSet<map::Tile>,
        bounds: Option<[[f64; 2]; 2]>,
        ctx: &egui::Context,
    ) -> Self {
        let (request, jobs) = mpsc::channel::<(Key, u32)>();
        let (results, receive) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let reader = input.open();
            let mut cache = HashMap::new();
            while let Ok(((tile, kind), pixels)) = jobs.recv() {
                let result = match &reader {
                    Ok(reader) => load(reader, tile, kind, pixels, &mut cache),
                    Err(error) => Err(anyhow::anyhow!("{error:#}")),
                };
                if results.send(((tile, kind), result)).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Self {
            path,
            enabled: true,
            bands: true,
            hillshade: false,
            precomputed_hillshade: None,
            shade_strength: default_shade_strength(),
            shade_blur_meters: default_shade_blur_meters(),
            webp_lines: false,
            vector_lines: false,
            error: None,
            fixed_lod: None,
            partial_range: false,
            encoding,
            levels,
            tiles,
            bounds,
            request,
            receive,
            pending: HashSet::new(),
            failed: HashSet::new(),
            raster: HashMap::new(),
            vectors: HashMap::new(),
            renderer: None,
            displayed_lod: None,
            displayed_contour_lod: None,
        }
    }

    pub(crate) fn display_options(&self) -> DisplayOptions {
        DisplayOptions {
            enabled: self.enabled,
            bands: self.bands,
            hillshade: self.hillshade,
            precomputed_hillshade: self.precomputed_hillshade,
            hillshade_mode: None,
            shade_strength: self.shade_strength,
            shade_blur_meters: self.shade_blur_meters,
            contours: self.webp_lines,
            vector_lines: self.vector_lines,
            fixed_lod: self.fixed_lod,
        }
    }

    pub(crate) fn restore_options(&mut self, options: &DisplayOptions) {
        self.enabled = options.enabled;
        self.bands = options.bands;
        self.hillshade = options.hillshade;
        if self.precomputed_hillshade.is_some() {
            self.precomputed_hillshade = options.precomputed_hillshade
                .or_else(|| options.hillshade_mode.map(|mode| matches!(mode, LegacyHillshadeMode::Precomputed)))
                .or(self.precomputed_hillshade);
        }
        self.shade_strength = options.shade_strength.min(100);
        self.shade_blur_meters = options.shade_blur_meters.min(MAX_SHADE_BLUR_METERS);
        self.webp_lines = options.contours;
        self.vector_lines = options.vector_lines;
        self.fixed_lod = options
            .fixed_lod
            .filter(|z| self.levels.iter().any(|level| level.z == *z));
    }

    pub fn max_level(&self) -> Option<u32> {
        self.levels.iter().map(|level| level.z).max()
    }

    pub fn fit_view(&mut self, rect: Rect, view: &mut map::View) {
        if let Some(bounds) = self.bounds.take() {
            view.fit(rect, bounds);
        }
    }

    pub fn lod_label(&self, zoom: f64, lod: map::Lod) -> String {
        self.fixed_lod.map_or_else(
            || format!("自動 z{}", self.level(zoom, lod).z),
            |z| format!("z{z}"),
        )
    }

    pub fn display_settings(&mut self, ui: &mut egui::Ui) {
        ui.add_enabled(
            self.hillshade,
            egui::Slider::new(&mut self.shade_strength, 0..=100)
                .suffix("%")
                .text("陰影の濃さ"),
        );
        ui.add_enabled(
            self.hillshade,
            egui::Slider::new(&mut self.shade_blur_meters, 0..=MAX_SHADE_BLUR_METERS)
                .suffix(" m")
                .text("陰影のぼかし半径"),
        );
    }

    pub fn show_info(&self, ui: &mut egui::Ui) {
        show_encoding(ui, self.encoding, "8 ビット可逆 WebP");
        ui.label(format!("収録レベル {}", level_summary(&self.levels)));
        ui.label(format!("タイル数 {}", self.tiles.len()));
    }

    pub fn reset_display_settings(&mut self) {
        self.shade_strength = default_shade_strength();
        self.shade_blur_meters = default_shade_blur_meters();
    }

    pub fn level_controls(&mut self, ui: &mut egui::Ui, zoom: f64, lod: map::Lod) {
        egui::ComboBox::from_id_salt("elevation-lod")
            .width(ui.available_width().min(88.))
            .truncate()
            .selected_text(self.lod_label(zoom, lod))
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut self.fixed_lod, None, "自動");
                for level in &self.levels {
                    ui.selectable_value(
                        &mut self.fixed_lod,
                        Some(level.z),
                        format!("z{}", level.z),
                    );
                }
            });
    }

    fn level(&self, zoom: f64, lod: map::Lod) -> &db::SurfaceLevel {
        let selected = self
            .fixed_lod
            .or_else(|| surface::auto_level(&self.levels, zoom, lod));
        self.levels
            .iter()
            .find(|level| Some(level.z) == selected)
            .unwrap_or(&self.levels[0])
    }

    fn contour_lod(&self, zoom: f64, lod: map::Lod) -> u32 {
        let base = self.level(zoom, lod).z;
        if self.fixed_lod.is_some() || base >= MIN_AUTO_CONTOUR_LOD {
            return base;
        }
        let levels = self.levels.iter().filter(|level| lod.allows(level.z));
        levels
            .clone()
            .find(|level| level.z >= MIN_AUTO_CONTOUR_LOD)
            .or_else(|| levels.last())
            .map_or(base, |level| level.z)
    }

    fn available_lod(&self, target: u32, rect: Rect, view: &map::View) -> u32 {
        if !self.partial_range || self.fixed_lod.is_some() {
            return target;
        }
        self.levels
            .iter()
            .rev()
            .filter(|level| level.z <= target)
            .find(|level| self.tiles.iter().any(|&tile| {
                tile.z == level.z && Rect::from_points(&view.tile_corners(rect, tile)).intersects(rect)
            }))
            .map_or(target, |level| level.z)
    }

    fn visible_tiles(&self, zoom: u32, rect: Rect, view: &map::View) -> Vec<map::Tile> {
        let side = f64::from(1u32 << zoom);
        let mut visible: Vec<_> = self
            .tiles
            .iter()
            .copied()
            .filter(|&tile| {
                tile.z == zoom && Rect::from_points(&view.tile_corners(rect, tile)).intersects(rect)
            })
            .collect();
        visible.sort_unstable_by(|a, b| {
            let distance = |tile: &map::Tile| {
                (f64::from(tile.x) + 0.5 - view.center[0] * side).powi(2)
                    + (f64::from(tile.y) + 0.5 - view.center[1] * side).powi(2)
            };
            distance(a).total_cmp(&distance(b))
        });
        visible
    }

    fn raster_quads(
        &mut self,
        zoom: u32,
        rect: Rect,
        view: &map::View,
        contours: bool,
    ) -> (Vec<RasterQuad>, u32) {
        let zoom = self.available_lod(zoom, rect, view);
        let visible = self.visible_tiles(zoom, rect, view);
        let pixels = self
            .levels
            .iter()
            .find(|level| level.z == zoom)
            .unwrap()
            .pixels;
        let mut rasters = Vec::new();
        let mut ready = true;
        for tile in visible {
            if let Some(texture) = self.raster.get(&tile) {
                rasters.push((tile, view.tile_corners(rect, tile), texture.clone()));
            } else {
                ready &= self.failed.contains(&(tile, Kind::Raster));
                queue(
                    &self.request,
                    &mut self.pending,
                    &self.failed,
                    (tile, Kind::Raster),
                    pixels,
                );
            }
        }
        let displayed = if contours {
            &mut self.displayed_contour_lod
        } else {
            &mut self.displayed_lod
        };
        if !ready && let Some(previous) = displayed.filter(|old| *old != zoom) {
            let fallback: Vec<_> = self
                .raster
                .iter()
                .filter(|(tile, _)| {
                    tile.z == previous
                        && Rect::from_points(&view.tile_corners(rect, **tile)).intersects(rect)
                })
                .map(|(&tile, texture)| (tile, view.tile_corners(rect, tile), texture.clone()))
                .collect();
            if !fallback.is_empty() {
                return (fallback, previous);
            }
        }
        if !rasters.is_empty() {
            *displayed = Some(zoom);
        }
        (rasters, zoom)
    }

    fn prepare_raster(
        &mut self,
        rect: Rect,
        view: &map::View,
        state: &RenderState,
        lod: map::Lod,
        has_base: bool,
        display_zoom: f64,
    ) -> Vec<RasterPass> {
        let zoom = self.level(display_zoom, lod).z;
        let renderer = self
            .renderer
            .get_or_insert_with(|| elevation_render::Renderer::new(state));
        while let Ok((key, result)) = self.receive.try_recv() {
            self.pending.remove(&key);
            match result {
                Ok(Loaded::Raster(data)) => {
                    let pixels = self
                        .levels
                        .iter()
                        .find(|level| level.z == key.0.z)
                        .unwrap()
                        .pixels;
                    self.raster.insert(
                        key.0,
                        renderer.upload(pixels + 2 * RASTER_HALO as u32, &data),
                    );
                }
                Ok(Loaded::Vector(lines)) => {
                    self.vectors.insert(key.0, lines);
                }
                Err(error) => {
                    self.failed.insert(key);
                    self.error = Some(format!(
                        "標高タイル {}/{}/{} を読み込めません: {error:#}",
                        key.0.z, key.0.x, key.0.y
                    ));
                }
            }
        }

        let contour_quads = self.webp_lines.then(|| {
            let target = self.contour_lod(display_zoom, lod);
            self.raster_quads(target, rect, view, true).0
        });
        let strength = if self.hillshade {
            f32::from(self.shade_strength) / 100.
        } else {
            0.
        };
        let base =
            (self.bands || strength > 0.).then(|| self.raster_quads(zoom, rect, view, false));
        let mut passes = Vec::new();
        if let Some((mut rasters, rendered_zoom)) = base {
            let rendered_pixels = self
                .levels
                .iter()
                .find(|level| level.z == rendered_zoom)
                .unwrap()
                .pixels;
            let density = f64::from(1u32 << rendered_zoom) * f64::from(rendered_pixels);
            let meters_per_pixel = (40_075_016.686
                / density
                / ((0.5 - view.center[1]) * std::f64::consts::TAU).cosh())
                as f32;
            let multiply = has_base && strength > 0.;
            if self.bands || !has_base {
                passes.push(RasterPass {
                    tiles: if multiply {
                        rasters.clone()
                    } else {
                        std::mem::take(&mut rasters)
                    },
                    style: [
                        self.encoding.meters_per_code,
                        self.encoding.offset_meters,
                        if !self.bands {
                            0.
                        } else if has_base {
                            0.62
                        } else {
                            1.
                        },
                        0.,
                        if !has_base && strength > 0. {
                            meters_per_pixel
                        } else {
                            0.
                        },
                        strength,
                        f32::from(self.shade_blur_meters),
                    ],
                    multiply: false,
                });
            }
            if multiply {
                passes.push(RasterPass {
                    tiles: rasters,
                    style: [
                        self.encoding.meters_per_code,
                        self.encoding.offset_meters,
                        0.,
                        0.,
                        meters_per_pixel,
                        strength,
                        f32::from(self.shade_blur_meters),
                    ],
                    multiply: true,
                });
            }
        }
        if let Some(rasters) = contour_quads {
            passes.push(RasterPass {
                tiles: rasters,
                style: [
                    self.encoding.meters_per_code,
                    self.encoding.offset_meters,
                    0.,
                    if display_zoom < 8. { 500. } else { 100. },
                    0.,
                    0.,
                    0.,
                ],
                multiply: false,
            });
        }
        passes
    }

    pub fn materials(
        &mut self,
        rect: Rect,
        view: &map::View,
        state: &RenderState,
        lod: map::Lod,
        display_zoom: f64,
        has_base: bool,
    ) -> Vec<yamamuki_terrain_view::direct_material::Quad> {
        use yamamuki_terrain_view::direct_material::{Interpolation, Quad};
        if !self.visible() {
            return Vec::new();
        }
        let uv = Rect::from_min_max(Pos2::ZERO, egui::pos2(1., 1.));
        self.prepare_raster(rect, view, state, lod, has_base, display_zoom)
            .into_iter()
            .flat_map(|pass| {
                pass.tiles.into_iter().map(move |(tile, _, texture)| {
                    let side = f64::from(1u32 << tile.z);
                    let x = f64::from(tile.x);
                    let y = f64::from(tile.y);
                    Quad {
                        bounds: [x / side, y / side, (x + 1.) / side, (y + 1.) / side],
                        uv: [uv; 2],
                        textures: [Some(texture.view), None],
                        amount: 0.,
                        tint: [1.; 4],
                        shade: pass.multiply,
                        gamma_shade: false,
                        opaque: false,
                        surface: None,
                        edge_filter: Interpolation::Bilinear,
                        border: false,
                        elevation: Some(pass.style),
                    }
                })
            })
            .collect()
    }

    pub fn paint(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
        view: &map::View,
        state: &RenderState,
        lod: map::Lod,
        has_base: bool,
    ) {
        let passes = self.prepare_raster(rect, view, state, lod, has_base, view.zoom);
        let renderer = self.renderer.as_ref().unwrap();
        for pass in passes {
            let quads = pass
                .tiles
                .into_iter()
                .map(|(_, corners, texture)| (corners, texture))
                .collect();
            renderer.paint(painter, rect, quads, pass.style, pass.multiply);
        }

        self.paint_vectors(painter, rect, view, lod, None);
    }

    pub fn paint_vectors(
        &mut self,
        painter: &egui::Painter,
        rect: Rect,
        view: &map::View,
        lod: map::Lod,
        projection: Option<&yamamuki_terrain_view::Projection>,
    ) {
        if self.enabled && self.vector_lines {
            let level = self.level(view.zoom, lod);
            let (zoom, pixels) = (level.z, level.pixels);
            let side = f64::from(1u32 << zoom);
            for tile in self.visible_tiles(zoom, rect, view) {
                if !self.vectors.contains_key(&tile) {
                    queue(
                        &self.request,
                        &mut self.pending,
                        &self.failed,
                        (tile, Kind::Vector),
                        pixels,
                    );
                }
            }
            for (&tile, lines) in &self.vectors {
                if tile.z != zoom
                    || !Rect::from_points(&view.tile_corners(rect, tile)).intersects(rect)
                {
                    continue;
                }
                let world = |[x, y]: [f32; 2]| {
                    [
                        (f64::from(tile.x) + f64::from(x) / f64::from(pixels)) / side,
                        (f64::from(tile.y) + f64::from(y) / f64::from(pixels)) / side,
                    ]
                };
                for line in lines {
                    let major = line.height % 500 == 0;
                    if !major && view.zoom < 8. {
                        continue;
                    }
                    let stroke = if major {
                        egui::Stroke::new(1.5_f32, Color32::from_rgb(49, 69, 44))
                    } else {
                        egui::Stroke::new(0.8_f32, Color32::from_rgb(99, 117, 85))
                    };
                    let project = |point| match projection {
                        Some(projection) => projection.screen(rect, world(point), 0.),
                        None => Some(view.screen(rect, world(point))),
                    };
                    paint_line(painter, &line.points, pixels as f32, project, stroke);
                }
            }
        }
    }
}

fn queue(
    request: &mpsc::Sender<(Key, u32)>,
    pending: &mut HashSet<Key>,
    failed: &HashSet<Key>,
    key: Key,
    pixels: u32,
) {
    if pending.len() < BATCH
        && !pending.contains(&key)
        && !failed.contains(&key)
        && request.send((key, pixels)).is_ok()
    {
        pending.insert(key);
    }
}

fn tile_bounds(tiles: &HashSet<map::Tile>) -> [[f64; 2]; 2] {
    let mut min = [1.0_f64; 2];
    let mut max = [0.0_f64; 2];
    for tile in tiles {
        let side = f64::from(1u32 << tile.z);
        for (axis, value) in [tile.x, tile.y].into_iter().enumerate() {
            min[axis] = min[axis].min(f64::from(value) / side);
            max[axis] = max[axis].max(f64::from(value + 1) / side);
        }
    }
    [min, max]
}

type SourceCache = HashMap<map::Tile, Option<Arc<[u8]>>>;

fn load(
    reader: &Reader,
    tile: map::Tile,
    kind: Kind,
    pixels: u32,
    cache: &mut SourceCache,
) -> Result<Loaded> {
    match kind {
        Kind::Raster => {
            let center = read_source(reader, tile, pixels, cache)?
                .context("標高 WebP ファイルがありません")?;
            let data = pad_raster(&center, pixels as usize, |dx, dy| {
                let x = tile.x as i32 + dx;
                let y = tile.y as i32 + dy;
                let side = 1 << tile.z;
                if !(0..side).contains(&x) || !(0..side).contains(&y) {
                    return Ok(None);
                }
                read_source(
                    reader,
                    map::Tile {
                        x: x as u32,
                        y: y as u32,
                        ..tile
                    },
                    pixels,
                    cache,
                )
            })?;
            Ok(Loaded::Raster(data))
        }
        Kind::Vector => {
            let Reader::Files(root) = reader else {
                anyhow::bail!("ベクトル等高線の収録がありません")
            };
            let file = File::open(root.join(format!("{}-{}.bin.gz", tile.x, tile.y)))?;
            let mut bytes = Vec::new();
            const MAX: u64 = 16 * 1024 * 1024;
            GzDecoder::new(file).take(MAX + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() as u64 <= MAX, "等高線ファイルが大きすぎます");
            Ok(Loaded::Vector(decode_lines(&bytes, pixels)?))
        }
    }
}

fn read_source(
    reader: &Reader,
    tile: map::Tile,
    pixels: u32,
    cache: &mut SourceCache,
) -> Result<Option<Arc<[u8]>>> {
    if let Some(data) = cache.get(&tile) {
        return Ok(data.clone());
    }
    let data = match reader {
        Reader::Files(root) => {
            let path = root.join(format!("{}-{}.webp", tile.x, tile.y));
            match fs::read(&path) {
                Ok(bytes) => Some(Arc::from(
                    db::decode_elevation_tile(2, &bytes, pixels)?.into_raw(),
                )),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error).with_context(|| path.display().to_string()),
            }
        }
        Reader::Sqlite {
            connection,
            dataset,
            layer,
        } => connection.read_tile(*dataset, *layer, tile)?
            .map(|image| Arc::from(image.into_luma8().into_raw())),
    };
    if cache.len() >= SOURCE_CACHE_TILES {
        cache.clear();
    }
    cache.insert(tile, data.clone());
    Ok(data)
}

fn pad_raster(
    center: &[u8],
    pixels: usize,
    mut neighbor: impl FnMut(i32, i32) -> Result<Option<Arc<[u8]>>>,
) -> Result<Vec<u8>> {
    let old_side = pixels + 2;
    let side = pixels + 2 * RASTER_HALO;
    let added_halo = RASTER_HALO - 1;
    let mut padded = vec![255; side * side];
    for (y, row) in center.chunks_exact(old_side).enumerate() {
        let start = (y + added_halo) * side + added_halo;
        padded[start..start + old_side].copy_from_slice(row);
    }
    // ファイルに入っている 1 画素の外側に、隣のタイルから不足分を補う。
    let extra = pixels.min(added_halo);
    for dy in -1..=1 {
        for dx in -1..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let Some(data) = neighbor(dx, dy)? else {
                continue;
            };
            let span = |delta| match delta {
                -1 => (added_halo - extra, pixels - extra, extra),
                1 => (side - added_halo, 2, extra),
                _ => (added_halo, 0, old_side),
            };
            let (dst_x, src_x, width) = span(dx);
            let (dst_y, src_y, height) = span(dy);
            for row in 0..height {
                let start = (dst_y + row) * side + dst_x;
                let src = (src_y + row) * old_side + src_x;
                padded[start..start + width].copy_from_slice(&data[src..src + width]);
            }
        }
    }
    Ok(padded)
}

fn decode_lines(mut bytes: &[u8], pixels: u32) -> Result<Vec<Line>> {
    let mut lines = Vec::new();
    while !bytes.is_empty() {
        let mut header = [0; 6];
        bytes.read_exact(&mut header)?;
        let height = i16::from_le_bytes(header[..2].try_into()?);
        let count = u32::from_le_bytes(header[2..].try_into()?) as usize;
        ensure!(height >= 100 && height % 100 == 0, "等高線の標高が不正です");
        ensure!(
            (2..=bytes.len() / 2).contains(&count),
            "等高線の点数が不正です"
        );
        let mut cursor = Cursor::new(bytes);
        let mut position = [0i32; 2];
        let mut points = Vec::with_capacity(count);
        for _ in 0..count {
            for value in &mut position {
                *value += read_delta(&mut cursor)?;
                ensure!(
                    (-8..=pixels as i32 * 16 + 8).contains(value),
                    "等高線の座標が範囲外です"
                );
            }
            points.push(position.map(|value| value as f32 / 16.));
        }
        bytes = &bytes[cursor.position() as usize..];
        lines.push(Line { height, points });
    }
    Ok(lines)
}

fn read_delta(reader: &mut impl Read) -> Result<i32> {
    let mut value = 0u32;
    for shift in [0, 7, 14] {
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        value |= u32::from(byte[0] & 127) << shift;
        if byte[0] & 128 == 0 {
            return Ok((value >> 1) as i32 ^ -((value & 1) as i32));
        }
    }
    anyhow::bail!("等高線の差分が範囲外です")
}

fn paint_line(
    painter: &egui::Painter,
    points: &[[f32; 2]],
    size: f32,
    project: impl Fn([f32; 2]) -> Option<Pos2>,
    stroke: egui::Stroke,
) {
    let mut path = Vec::new();
    for pair in points.windows(2) {
        if let Some((a, b)) = clip_segment(pair[0], pair[1], size)
            && let (Some(a), Some(b)) = (project(a), project(b))
        {
            if path.last() != Some(&a) {
                flush_path(painter, &mut path, stroke);
                path.push(a);
            }
            path.push(b);
        } else {
            flush_path(painter, &mut path, stroke);
        }
    }
    flush_path(painter, &mut path, stroke);
}

fn flush_path(painter: &egui::Painter, path: &mut Vec<Pos2>, stroke: egui::Stroke) {
    if path.len() >= 2 {
        painter.add(egui::Shape::line(std::mem::take(path), stroke));
    }
}

fn clip_segment(a: [f32; 2], b: [f32; 2], size: f32) -> Option<([f32; 2], [f32; 2])> {
    let mut first: f32 = 0.;
    let mut last: f32 = 1.;
    for axis in 0..2 {
        let delta = b[axis] - a[axis];
        if delta == 0. {
            if !(0. ..=size).contains(&a[axis]) {
                return None;
            }
        } else {
            let low = -a[axis] / delta;
            let high = (size - a[axis]) / delta;
            first = first.max(low.min(high));
            last = last.min(low.max(high));
        }
    }
    (first <= last).then(|| {
        let point = |t| std::array::from_fn(|axis| a[axis] + t * (b[axis] - a[axis]));
        (point(first), point(last))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageEncoder;

    #[test]
    fn old_elevation_display_options_keep_default_shade_strength() {
        let options: DisplayOptions = serde_json::from_str(
            r#"{"enabled":true,"bands":false,"hillshade":true,"contours":false,"fixed_lod":null}"#,
        )
        .unwrap();
        assert_eq!(options.shade_strength, 70);
        assert_eq!(options.shade_blur_meters, 120);
    }

    #[test]
    fn sqlite_elevation_reads_its_mapping_and_levels() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("surface.sqlite3");
        let conn = db::rusqlite::Connection::open(&path)?;
        db::initialize(&conn)?;
        conn.execute_batch(
            r#"
            INSERT INTO datasets VALUES (1,'test','surface','test','sample',2,'{}');
            INSERT INTO surface_layers VALUES (1,1,'elevation','elevation',1,'[]',
                '{"metersPerCode":50,"offsetMeters":-100,"noData":255}');
            INSERT INTO surface_levels VALUES (1,1,5,'z5',4), (1,1,6,'z6',4),
                (1,1,7,'z7',4), (1,1,8,'z8',4), (1,1,10,'z10',4);
        "#,
        )?;
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp).write_image(
            &[42; 6 * 6 * 3],
            6,
            6,
            image::ExtendedColorType::Rgb8,
        )?;
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png).write_image(
            &[42; 6 * 6],
            6,
            6,
            image::ExtendedColorType::L8,
        )?;
        for (z, x, y, encoding, payload) in [(7, 113, 50, 1, &png), (10, 904, 400, 2, &webp)] {
            conn.execute(
                "INSERT INTO surface_tiles VALUES (1,1,?1,?2,?3,?4,?5)",
                (z, x, y, encoding, payload),
            )?;
        }
        let dataset = db::datasets(&conn)?.remove(0);
        let source = SqliteSource::read(
            &conn,
            &dataset,
            db::surface_layers(&conn, dataset.key)?.remove(0),
        )?;
        let mut layer = Layer::from_sqlite(path.clone(), None, &source, &egui::Context::default());
        assert_eq!(source.image_format, "8 ビット PNG・可逆 WebP");
        assert_eq!(
            (layer.encoding.meters_per_code, layer.encoding.offset_meters),
            (50., -100.)
        );
        assert_eq!(layer.level(-1., map::Lod::default()).z, 5);
        assert_eq!(layer.level(0., map::Lod::default()).z, 6);
        assert_eq!(layer.contour_lod(-1., map::Lod::default()), 8);
        assert_eq!(layer.contour_lod(0., map::Lod::default()), 8);
        assert_eq!(layer.contour_lod(2., map::Lod::default()), 8);
        assert_eq!(layer.level(12., map::Lod::default()).z, 10);
        layer.fixed_lod = Some(7);
        assert_eq!(layer.level(12., map::Lod::default()).z, 7);
        assert_eq!(layer.contour_lod(12., map::Lod::default()), 7);
        let reader = Input::Sqlite {
            shards: None,
            path: path.clone(),
            dataset: 1,
            layer: 1,
        }
        .open()?;
        let tile = map::Tile {
            z: 10,
            x: 904,
            y: 400,
        };
        let Loaded::Raster(bytes) = load(&reader, tile, Kind::Raster, 4, &mut HashMap::new())?
        else {
            panic!("標高画像がありません")
        };
        assert_eq!(&bytes[462..466], &[42; 4]);
        assert_eq!(bytes[0], 255);
        let png_tile = map::Tile {
            z: 7,
            x: 113,
            y: 50,
        };
        let Loaded::Raster(png_bytes) =
            load(&reader, png_tile, Kind::Raster, 4, &mut HashMap::new())?
        else {
            panic!("標高 PNG がありません");
        };
        assert_eq!(png_bytes, bytes);
        surface::Source::open(path)?;
        Ok(())
    }

    #[test]
    fn smoothing_border_reads_the_same_samples_from_both_tiles() {
        fn source(x: i32, y: i32) -> Arc<[u8]> {
            let mut samples = Vec::new();
            for row in -1..=16 {
                for col in -1..=16 {
                    samples.push((100 + 16 * x + col + 9 * (16 * y + row)) as u8);
                }
            }
            samples.into()
        }
        let first = pad_raster(&source(0, 0), 16, |dx, dy| Ok(Some(source(dx, dy)))).unwrap();
        let right = pad_raster(&source(1, 0), 16, |dx, dy| Ok(Some(source(1 + dx, dy)))).unwrap();
        let below = pad_raster(&source(0, 1), 16, |dx, dy| Ok(Some(source(dx, 1 + dy)))).unwrap();
        for (left_row, right_row) in first.chunks_exact(44).zip(right.chunks_exact(44)) {
            assert_eq!(&left_row[16..], &right_row[..28]);
        }
        assert_eq!(&first[704..], &below[..1232]);
    }

    #[test]
    fn reads_vector_tile_and_rejects_incomplete_points() {
        let payload = [100, 0, 2, 0, 0, 0, 8, 15, 0, 32];
        let lines = decode_lines(&payload, 512).unwrap();
        assert_eq!(lines[0].height, 100);
        assert_eq!(lines[0].points, [[0.25, -0.5], [0.25, 0.5]]);
        assert!(decode_lines(&payload[..9], 512).is_err());
    }

    #[test]
    fn clips_halo_to_tile_edges() {
        assert_eq!(
            clip_segment([-0.5, 2.], [512.5, 2.], 512.),
            Some(([0., 2.], [512., 2.]))
        );
        assert!(clip_segment([-0.5, 0.], [-0.5, 512.], 512.).is_none());
    }
}
