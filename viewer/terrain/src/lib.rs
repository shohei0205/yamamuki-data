//! 共通SQLiteの地形を制御点からGPUで描画する。
pub mod snapshot;
pub use yamamuki_terrain::{
    natural_local_gradient, natural_regional_gpu, natural_regional_surface,
};
mod catalog_cache;
pub mod dem_preview;
mod globe;
mod gpu_culling;
mod gpu_planner;
mod gpu_profile;
mod hit_test;
pub use hit_test::Hit;
pub mod direct_material;
mod landcover;
mod point_visibility;
mod point_shape;
pub use point_shape::{PointShape, ShapeLayer};

#[derive(Clone, Copy)]
pub struct TrackPoint {
    pub world: [f64; 2],
    pub height: Option<f64>,
}

/// 区間ごとに線を分ける。単独の点は標高グラフのカーソル。
pub struct TrackLayer {
    pub points: std::sync::Arc<[TrackPoint]>,
    pub color: egui::Color32,
}
#[path = "shared_selection.rs"]
mod selection;
pub use selection::OBSERVER_MIN_FOV_DEGREES;
mod shared_data;
mod skyline;
pub use skyline::{PhotoTerrain, TerrainSkyline};
mod shared_field;
mod shared_patches;
mod shared_render;
pub mod terrain_shards;
pub fn check(path: &std::path::Path) -> anyhow::Result<()> {
    shared_data::Database::check(path)
}
use anyhow::Result;
use eframe::egui;
use shared_data::{Database, Key, Packet};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
#[derive(Clone)]
struct Request {
    version: u64,
    camera: selection::Camera,
    resident: HashSet<Key>,
    displayed: Option<Vec<Key>>,
}
enum Message {
    Catalog(HashMap<Key, usize>, String, String, [f64; 8], [f64; 2], f32),
    Packet(u64, Arc<Packet>, bool),
    Selected(u64, Vec<Key>, u32),
    Ready(u64, usize, f64),
    Error(String),
    Preparing(String),
}
fn prioritize_terrain_tiles(
    camera: &selection::Camera,
    keys: impl IntoIterator<Item = Key>,
) -> Vec<(Key, bool)> {
    let mut ranked = keys
        .into_iter()
        .map(|key| {
            let visible = camera.may_be_visible(shared_data::bounds(key));
            (key, visible, camera.projected(key).1)
        })
        .collect::<Vec<_>>();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.total_cmp(&a.2)));
    ranked.into_iter().map(|(key, visible, _)| (key, visible)).collect()
}

#[cfg(test)]
#[test]
fn visible_observer_tiles_are_read_before_nearer_tiles_behind_the_camera() {
    let eye_tile = (13, 7220, 3200);
    let [left, top, right, bottom] = shared_data::bounds(eye_tile);
    let mut camera = selection::Camera::default();
    camera.set_observer(
        [(left + right) / 2., (top + bottom) / 2.],
        1502.,
        0.,
        0.,
        0.8,
        [1200., 800.],
    );
    let front = (13, 7220, 3197);
    let behind = (13, 7220, 3201);
    assert!(camera.projected(behind).1 > camera.projected(front).1);
    assert_eq!(
        prioritize_terrain_tiles(&camera, [behind, front]),
        vec![(front, true), (behind, false)]
    );
}

fn same_meshes(a: &[Arc<shared_render::Tile>], b: &[Arc<shared_render::Tile>]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    if a.iter().zip(b).all(|(a, b)| Arc::ptr_eq(a, b)) {
        return true;
    }
    let mut a = a
        .iter()
        .map(|v| Arc::as_ptr(v) as usize)
        .collect::<Vec<_>>();
    let mut b = b
        .iter()
        .map(|v| Arc::as_ptr(v) as usize)
        .collect::<Vec<_>>();
    a.sort_unstable();
    b.sort_unstable();
    a == b
}
fn terrain_load_counts(
    wanted: &[Key],
    is_read: impl Fn(Key) -> bool,
    shown: impl IntoIterator<Item = Key>,
) -> (usize, usize, usize) {
    let read = wanted.iter().filter(|&&key| is_read(key)).count();
    let mut remaining: HashSet<_> = wanted.iter().copied().collect();
    for key in shown {
        remaining.remove(&key);
        if remaining.is_empty() {
            break;
        }
    }
    (read, wanted.len() - remaining.len(), wanted.len())
}

#[cfg(test)]
#[test]
fn terrain_progress_counts_source_tiles_once_and_excludes_old_lod() {
    let old = (12, 10, 10);
    let front = (13, 20, 20);
    let side = (13, 21, 20);
    let rear = (13, 20, 21);
    assert_eq!(
        terrain_load_counts(&[front, side, rear], |key| key != rear, [old, front, front]),
        (2, 1, 3)
    );
}

fn drain_messages(receiver: &mpsc::Receiver<Message>) -> Vec<Message> {
    receiver.try_iter().collect()
}
type LiveTerrainCamera = Arc<std::sync::Mutex<Option<selection::Camera>>>;

fn worker(
    path: PathBuf,
    requests: mpsc::Receiver<Request>,
    messages: mpsc::Sender<Message>,
    ctx: egui::Context,
    live_camera: LiveTerrainCamera,
) {
    let send = |message| {
        let _ = messages.send(message);
        ctx.request_repaint();
    };
    let result = (|| -> Result<()> {
        let mut db = Database::open(&path)?;
        send(Message::Catalog(
            db.catalog.clone(),
            db.generation.clone(),
            db.credits.clone(),
            db.level_errors,
            db.coarse_level_errors,
            db.default_slope,
        ));
        db.prepare(&|done, total| {
            let ok = messages
                .send(Message::Preparing(format!(
                    "DEMの広域表示を準備中 {done}/{total}"
                )))
                .is_ok();
            ctx.request_repaint();
            ok
        })?;
        let base_level = db.catalog.keys().map(|k| k.0).min().unwrap_or(6);
        let mut roots = db
            .catalog
            .keys()
            .filter(|k| k.0 == base_level)
            .copied()
            .collect::<Vec<_>>();
        roots.sort();
        let mut roots: VecDeque<_> = roots.into();
        let parallelism = std::thread::available_parallelism()
            .map_or(2, usize::from)
            .clamp(1, 8);
        let mut next = None;
        let mut last_selection: Option<(Instant, selection::Camera, Vec<Key>)> = None;
        loop {
            let mut request = if let Some(request) = next.take() {
                request
            } else {
                match requests.recv() {
                    Ok(v) => v,
                    Err(_) => break,
                }
            };
            while let Ok(new) = requests.try_recv() {
                request = new;
            }
            request.camera.level_errors_m = db.level_errors;
            request.camera.coarse_level_errors_m = db.coarse_level_errors;
            let started = Instant::now();
            // 同じ地点で拡大するときは、細かくした区画を予算内でさらに分割する。
            let previous = last_selection
                .as_ref()
                .filter(|(_, camera, _)| request.camera.can_extend_observer_lod(camera))
                .map_or(&[][..], |(_, _, keys)| keys);
            let target = db.select(&request.camera, previous);
            // 目標との実際の差をワーカーで判定し、2段以上なら要求間隔も待たない。
            if let (Some(displayed), Some((last, _, _))) = (&request.displayed, &last_selection) {
                if selection::level_gap(&target, displayed) < 2 {
                    let wait = Duration::from_millis(200).saturating_sub(last.elapsed());
                    if !wait.is_zero() {
                        match requests.recv_timeout(wait) {
                            Ok(new) => {
                                next = Some(new);
                                continue;
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                        }
                    }
                }
            }

            let keys = if request.camera.auto {
                request.displayed.as_ref().map_or_else(
                    || target.clone(),
                    |displayed| selection::progressive_selection(&db.catalog, &target, displayed),
                )
            } else {
                target.clone()
            };
            let remaining_gap = selection::level_gap(&target, &keys);
            if !request.camera.auto && keys.len() > 256 {
                send(Message::Error(format!(
                    "固定z{}の表示範囲が広すぎます（{}タイル）。拡大するか自動LODを選んでください。",
                    request.camera.maximum,
                    keys.len()
                )));
                continue;
            }
            send(Message::Selected(
                request.version,
                keys.clone(),
                remaining_gap,
            ));
            last_selection = Some((Instant::now(), request.camera.clone(), target));
            let mut interrupted = false;
            // 近景の詳細待ちに全国最粗レベルを露出させない。祖先を先に背景へ渡す。
            let fallback = if request.camera.auto && request.displayed.is_some() {
                // 表示済みの地形を維持できるので、飛ばす中間LODの描画準備はしない。
                Vec::new()
            } else {
                selection::fallback_ancestors(&db.catalog, &keys)
                    .into_iter()
                    .filter(|key| !request.resident.contains(key))
                    .collect::<Vec<_>>()
            };
            for batch in fallback.chunks(parallelism) {
                match requests.try_recv() {
                    Ok(new) => {
                        next = Some(new);
                        interrupted = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                db.packet_batch(batch, &|packet| {
                    send(Message::Packet(request.version, packet, true))
                })?;
            }
            if interrupted {
                continue;
            }
            let mut pending = keys
                .iter()
                .copied()
                .filter(|k| !request.resident.contains(k))
                .collect::<Vec<_>>();
            let mut offset = 0;
            let mut last_direction = None;
            while offset < pending.len() {
                match requests.try_recv() {
                    Ok(new) => {
                        next = Some(new);
                        interrupted = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                let current = live_camera.lock().unwrap().clone();
                let camera = current
                    .as_ref()
                    .filter(|camera| request.camera.same_preparation(camera))
                    .unwrap_or(&request.camera);
                let direction = (camera.yaw, camera.pitch);
                if last_direction != Some(direction) {
                    // 見回したときは未取得分だけ並べ替え、済んだ復号やLOD選択をやり直さない。
                    let ranked = prioritize_terrain_tiles(camera, pending[offset..].iter().copied());
                    for (key, (ranked_key, _)) in pending[offset..].iter_mut().zip(ranked) {
                        *key = ranked_key;
                    }
                    last_direction = Some(direction);
                }
                let end = (offset + parallelism).min(pending.len());
                db.packet_batch(&pending[offset..end], &|packet| {
                    send(Message::Packet(request.version, packet, false))
                })?;
                offset = end;
            }
            if interrupted {
                continue;
            }
            send(Message::Ready(
                request.version,
                keys.len(),
                started.elapsed().as_secs_f64(),
            ));
            // 全国の背景を先に作って現在の画面を待たせない。背景の準備も視点変更で中断する。
            while !roots.is_empty() {
                match requests.try_recv() {
                    Ok(new) => {
                        next = Some(new);
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                let batch = (0..parallelism)
                    .filter_map(|_| roots.pop_front())
                    .collect::<Vec<_>>();
                db.packet_batch(&batch, &|packet| send(Message::Packet(0, packet, true)))?;
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        send(Message::Error(format!("{error:#}")));
    }
}
type MeshKey = (Key, u32, shared_field::Field);
type PlannedField = (Key, shared_field::Field, u32, f64, bool);
// 同じ優先順位・同順位なら元の添字の小さい順を保ち、全区画の再走査を避ける。
#[derive(Debug)]
struct PreparationCandidate {
    visible: bool,
    retained: u32,
    minimum: u32,
    reduces_displayed_detail: bool,
    priority: f64,
    index: usize,
}
impl PartialEq for PreparationCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.visible == other.visible
            && self.reduces_displayed_detail == other.reduces_displayed_detail
            && self.priority.to_bits() == other.priority.to_bits()
            && self.index == other.index
    }
}
impl Eq for PreparationCandidate {}
impl Ord for PreparationCandidate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .visible
            .cmp(&self.visible)
            .then_with(|| other.reduces_displayed_detail.cmp(&self.reduces_displayed_detail))
            .then_with(|| other.priority.total_cmp(&self.priority))
            .then_with(|| other.index.cmp(&self.index))
    }
}
impl PartialOrd for PreparationCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
fn limit_preparation_samples(
    planned: &mut [PlannedField],
    budget: u64,
    priority: impl Fn(&PlannedField) -> (bool, u32, u32),
) {
    let mut samples = planned
        .iter()
        .map(|p| u64::from(p.2 + 1).pow(2))
        .sum::<u64>();
    if samples <= budget {
        return;
    }
    let mut heap = std::collections::BinaryHeap::new();
    for (index, p) in planned.iter().enumerate() {
        let (visible, retained, minimum) = priority(p);
        if p.2 > minimum {
            heap.push(PreparationCandidate {
                visible,
                retained,
                minimum,
                reduces_displayed_detail: p.2 / 2 < retained,
                priority: p.3 / p.2 as f64,
                index,
            });
        }
    }
    while samples > budget {
        let Some(candidate) = heap.pop() else {
            break;
        };
        let p = &mut planned[candidate.index];
        samples -= u64::from(p.2 + 1).pow(2);
        p.2 /= 2;
        samples += u64::from(p.2 + 1).pow(2);
        if p.2 > candidate.minimum {
            heap.push(PreparationCandidate {
                priority: p.3 / p.2 as f64,
                reduces_displayed_detail: p.2 / 2 < candidate.retained,
                ..candidate
            });
        }
    }
}
fn needs_background_mesh(field: shared_field::Field, n: u32) -> bool {
    field.depth > 0 || n != 32
}

// 曲面の完成まで必要なメッシュと、穴を塞ぐ元タイルの背景を一緒に保護する。
fn preparing_meshes(
    plan: impl IntoIterator<Item = (Key, shared_field::Field, u32)>,
) -> HashSet<MeshKey> {
    let mut protected = HashSet::new();
    for (key, field, n) in plan {
        protected.insert((key, n, field));
        if needs_background_mesh(field, n) {
            protected.insert((key, 32, shared_field::Field::default()));
        }
    }
    protected
}
struct RememberedScene {
    camera: selection::Camera,
    tiles: Vec<Arc<shared_render::Tile>>,
    background: Vec<Arc<shared_render::Tile>>,
}
fn same_remembered_view(a: &selection::Camera, b: &selection::Camera) -> bool {
    // 地点視点は眼の位置、俯瞰視点は注視点を基準に方向区画を決める。
    let ea = if a.observer {
        a.eye()
    } else {
        [a.center[0], a.center[1], a.height]
    };
    let eb = if b.observer {
        b.eye()
    } else {
        [b.center[0], b.center[1], b.height]
    };
    let distance = ((ea[0] - eb[0]).hypot(ea[1] - eb[1])) * a.scale();
    let horizontal = 2. * (a.tan_half_fov() * a.viewport[0] / a.viewport[1]).atan();
    let yaw = (a.yaw - b.yaw).sin().atan2((a.yaw - b.yaw).cos()).abs();
    a.observer == b.observer
        && a.globe == b.globe
        && a.maximum == b.maximum
        && a.auto == b.auto
        && a.lod_quality == b.lod_quality
        && distance < 50.
        && (ea[2] - eb[2]).abs() < 50.
        && yaw < horizontal * 0.1
        && (a.pitch - b.pitch).abs() < a.fov_y * 0.1
        && (a.fov_y - b.fov_y).abs() < 0.02
        && (a.distance / b.distance).ln().abs() < 0.05
        && a.viewport[0] <= b.viewport[0] * 1.05
        && a.viewport[1] <= b.viewport[1] * 1.05
}
struct App {
    frozen_morph: Option<f32>,
    embedded_rect: Option<egui::Rect>,
    photo_crop: Option<[f32; 4]>,
    renderer: shared_render::Renderer,
    send: mpsc::Sender<Request>,
    receive: mpsc::Receiver<Message>,
    live_camera: LiveTerrainCamera,
    camera: selection::Camera,
    catalog: HashMap<Key, usize>,
    base_level: u32,
    catalog_maximum: Option<u32>,
    packets: HashMap<Key, Arc<Packet>>,
    gpu: HashMap<(Key, u32), Arc<shared_render::Tile>>,
    local_gpu: HashMap<(Key, u32, shared_field::Field), Arc<shared_render::Tile>>,
    local_background: Vec<Arc<shared_render::Tile>>,
    mesh_used: HashMap<MeshKey, Instant>,
    remembered: VecDeque<RememberedScene>,
    remembered_until_selection: Option<u64>,
    roots: Vec<Arc<shared_render::Tile>>,
    shown: Vec<Arc<shared_render::Tile>>,
    previous: Vec<Arc<shared_render::Tile>>,
    previous_primary: usize,
    transition: Instant,
    transition_duration: Duration,
    wanted: Vec<Key>,
    pending_roots: VecDeque<Key>,
    fallback_keys: HashSet<Key>,
    scene_pending: bool,
    refinement_pending: Option<(Instant, u32)>,
    preparation: Option<(u64, Arc<Vec<PlannedField>>)>,
    preparation_camera: Option<selection::Camera>,
    version: u64,
    selected_version: Option<u64>,
    queued: bool,
    last_frame: Instant,
    fps: f32,
    settings: [f32; 3],
    default_slope: f32,
    smooth: bool,
    wire: u32,
    borders: bool,
    colors: bool,
    join: bool,
    animate: bool,
    resolution: u32,
    status: String,
    load_failed: bool,
    loading: bool,
    path: String,
    generation: String,
    credits: String,
    smoke: Option<PathBuf>,
    screenshot_requested: bool,
    ready_since: Option<Instant>,
    input_stamp: u64,
    last_interaction: Instant,
    settled: bool,
    zoom_probe: Option<(PathBuf, Option<Instant>)>,
    landcover: Option<landcover::Loader>,
    landcover_path: String,
    landcover_visible: bool,
    landcover_status: String,
    landcover_style: landcover::Style,
    last_landcover_request: Instant,
}
impl App {
    fn new(
        ctx: &egui::Context,
        state: eframe::egui_wgpu::RenderState,
        path: PathBuf,
        smoke: Option<PathBuf>,
        region: &str,
        landcover_path: Option<PathBuf>,
    ) -> Self {
        eprintln!("GPU {:?}", state.adapter.get_info());
        let (send, requests) = mpsc::channel();
        let (messages, receive) = mpsc::channel();
        let context = ctx.clone();
        let worker_path = path.clone();
        let live_camera = LiveTerrainCamera::default();
        if !path.as_os_str().is_empty() {
            let camera = Arc::clone(&live_camera);
            std::thread::spawn(move || worker(worker_path, requests, messages, context, camera));
        }
        let mut app = Self {
            frozen_morph: None,
            embedded_rect: None,
            photo_crop: None,
            renderer: shared_render::Renderer::new(state, ctx),
            send,
            receive,
            live_camera,
            camera: selection::Camera::default(),
            catalog: HashMap::new(),
            base_level: 6,
            catalog_maximum: None,
            packets: HashMap::new(),
            gpu: HashMap::new(),
            local_gpu: HashMap::new(),
            local_background: Vec::new(),
            mesh_used: HashMap::new(),
            remembered: VecDeque::new(),
            remembered_until_selection: None,
            roots: Vec::new(),
            shown: Vec::new(),
            previous: Vec::new(),
            previous_primary: 0,
            transition: Instant::now() - Duration::from_secs(1),
            transition_duration: Duration::from_millis(450),
            wanted: Vec::new(),
            pending_roots: VecDeque::new(),
            fallback_keys: HashSet::new(),
            scene_pending: false,
            refinement_pending: None,
            preparation: None,
            preparation_camera: None,
            version: 0,
            selected_version: None,
            queued: true,
            last_frame: Instant::now(),
            fps: 0.,
            settings: [0.25, 1., 0.],
            default_slope: 0.25,
            smooth: true,
            wire: 0,
            borders: false,
            colors: false,
            join: true,
            animate: true,
            resolution: 512,
            status: "全国z6の制御点を読み込み中".into(),
            load_failed: false,
            loading: true,
            path: path.to_string_lossy().into(),
            generation: String::new(),
            credits: String::new(),
            smoke,
            screenshot_requested: false,
            ready_since: None,
            input_stamp: u64::MAX,
            last_interaction: Instant::now(),
            settled: false,
            zoom_probe: None,
            landcover: None,
            landcover_path: landcover_path
                .as_ref()
                .map_or_else(String::new, |p| p.to_string_lossy().into()),
            landcover_visible: landcover_path.is_some(),
            landcover_status: String::new(),
            landcover_style: landcover::Style::default(),
            last_landcover_request: Instant::now() - Duration::from_secs(1),
        };
        if landcover_path.is_some() {
            app.open_landcover(ctx);
        }
        if region != "national" {
            app.region(region);
        }
        let args = std::env::args().collect::<Vec<_>>();
        if let Some(z) = args
            .iter()
            .position(|v| v == "--level")
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse::<u32>().ok())
        {
            app.camera.maximum = z.clamp(4, 13);
            app.camera.auto = false;
        }
        let option = |name: &str| {
            args.iter()
                .position(|v| v == name)
                .and_then(|i| args.get(i + 1))
        };
        if let Some(n) = option("--resolution").and_then(|s| s.parse::<u32>().ok()) {
            if [0, 32, 64, 128, 256, 512].contains(&n) {
                app.resolution = n;
            }
        }
        if let Some(n) = option("--wire-mode").and_then(|s| s.parse::<u32>().ok()) {
            app.wire = n.min(4);
        }
        if let Some(path) = option("--zoom-test-output") {
            app.zoom_probe = Some((PathBuf::from(path), None));
            app.camera.distance = 200000.;
        }
        app.borders = args.iter().any(|s| s == "--borders");
        app.colors = args.iter().any(|s| s == "--lod-colors");
        if args.iter().any(|v| v == "--wire") {
            app.wire = 1;
        }
        app
    }
    fn region(&mut self, name: &str) {
        let (lon, lat, height, distance) = match name {
            "fuji" => (138.727, 35.36, 1800., 28000.),
            "yari" => (137.647, 36.342, 2200., 18000.),
            "tsukuba" => (140.106, 36.225, 400., 18000.),
            _ => (138., 36., 500., 3600000.),
        };
        self.camera.center = selection::lonlat(lon, lat);
        self.camera.height = height;
        self.camera.distance = distance;
        self.camera.pitch = 0.9;
        self.camera.yaw = 0.;
        self.queued = true;
    }
    fn desired_resolution(&self, key: Key, field: shared_field::Field) -> (u32, f64) {
        let pixels = field.pixels(key, &self.camera).unwrap_or(0.);
        let n = if self.resolution == 0 {
            32
        } else {
            ((pixels / self.camera.mesh_pixels)
                .ceil()
                .clamp(16., self.resolution.max(16) as f64) as u32)
                .next_power_of_two()
                .min(self.resolution)
        };
        (n, pixels)
    }
    fn tile(&mut self, key: Key, n: u32) -> Result<Option<Arc<shared_render::Tile>>> {
        if let Some(tile) = self.gpu.get(&(key, n)) {
            self.mesh_used
                .insert((key, n, shared_field::Field::default()), Instant::now());
            return Ok(Some(tile.clone()));
        }
        let Some(packet) = self.packets.get(&key) else {
            return Ok(None);
        };
        if !self.renderer.can_upload(n) {
            return Ok(None);
        }
        let tile = self.renderer.upload(packet, n)?;
        self.mesh_used
            .insert((key, n, shared_field::Field::default()), Instant::now());
        self.gpu.insert((key, n), tile.clone());
        Ok(Some(tile))
    }
    fn fields(&self, key: Key, limit: usize) -> Vec<shared_field::Field> {
        if self.resolution == 0 || self.wire >= 3 {
            vec![shared_field::Field::default()]
        } else {
            shared_field::Field::visible(key, &self.camera, limit)
        }
    }
    fn cached_local(
        &mut self,
        key: Key,
        n: u32,
        field: shared_field::Field,
        sample_budget: u64,
    ) -> Option<Arc<shared_render::Tile>> {
        // 計画と完全一致する面は予算の予約量によらず再利用する。
        // 予約が不足しているだけで同じGPU曲面を毎フレーム作り直してはならない。
        if let Some(tile) = self.local_gpu.get(&(key, n, field)) {
            let tile = tile.clone();
            self.mesh_used.insert((key, n, field), Instant::now());
            return Some(tile);
        }
        // 同じ領域の候補は2の累乗の密度だけ。全キャッシュを毎区画走査しない。
        let mut size = n.max(1).next_power_of_two();
        let mut result = None;
        while size <= 512 && u64::from(size + 1).pow(2) <= sample_budget {
            if let Some(tile) = self.local_gpu.get(&(key, size, field)) {
                result = Some(tile.clone());
                break;
            }
            size *= 2;
        }
        if let Some(tile) = &result {
            self.mesh_used.insert((key, tile.n, field), Instant::now());
        }
        result
    }
    fn remember_scene(&mut self) {
        if self.shown.is_empty() {
            return;
        }
        let mut anchor = self.camera.clone();
        if let Some(i) = self
            .remembered
            .iter()
            .position(|s| same_remembered_view(&self.camera, &s.camera))
        {
            let stored = self.remembered.remove(i).unwrap();
            // 近い視点を毎回新しい基準へ移すと、連続回転で元の記録が消える。
            // 同じ視点の精細化だけを更新し、方向区画の基準は動かさない。
            let exact = stored.camera.center == self.camera.center
                && stored.camera.height == self.camera.height
                && stored.camera.distance == self.camera.distance
                && stored.camera.yaw == self.camera.yaw
                && stored.camera.pitch == self.camera.pitch
                && stored.camera.fov_y == self.camera.fov_y
                && stored.camera.viewport == self.camera.viewport;
            let finest_step = |tiles: &[Arc<shared_render::Tile>]| {
                tiles
                    .iter()
                    .map(|tile| tile.side / tile.n as f64)
                    .fold(f64::INFINITY, f64::min)
            };
            let old_step = finest_step(&stored.tiles);
            let new_step = finest_step(&self.shown);
            if new_step > old_step || (!exact && new_step >= old_step) {
                self.remembered.push_back(stored);
                return;
            }
            anchor = stored.camera;
        }
        self.remembered.push_back(RememberedScene {
            camera: anchor,
            tiles: self.shown.clone(),
            background: self.local_background.clone(),
        });
        while self.remembered.len() > 32 {
            self.remembered.pop_front();
        }
    }
    fn displayed_levels(&self) -> Vec<Key> {
        let mut keys = self.shown.iter().map(|tile| tile.key).collect::<Vec<_>>();
        keys.extend(
            self.roots
                .iter()
                .chain(&self.local_background)
                .filter(|tile| {
                    !self
                        .shown
                        .iter()
                        .any(|shown| selection::ancestor(shown.key, tile.key))
                })
                .map(|tile| tile.key),
        );
        keys.sort_unstable();
        keys.dedup();
        keys
    }
    fn restore_remembered_scene(&mut self) {
        let Some(i) = self
            .remembered
            .iter()
            .rposition(|s| same_remembered_view(&self.camera, &s.camera))
        else {
            return;
        };
        let scene = self.remembered.remove(i).unwrap();
        if self.camera.auto && !self.catalog.is_empty() {
            let mut target = scene.tiles.iter().map(|t| t.key).collect::<Vec<_>>();
            target.sort_unstable();
            target.dedup();
            if selection::progressive_selection(&self.catalog, &target, &self.displayed_levels())
                != target
            {
                self.remembered.push_back(scene);
                return;
            }
        }
        let changed = self.shown.len() != scene.tiles.len()
            || self
                .shown
                .iter()
                .zip(&scene.tiles)
                .any(|(a, b)| !Arc::ptr_eq(a, b));
        if changed {
            self.shown = scene.tiles.clone();
            self.local_background = scene.background.clone();
            self.previous.clear();
            self.transition = Instant::now() - Duration::from_secs(1);
            // 復帰直後に、まだ届いていない旧方向の選択結果で上書きしない。
            self.remembered_until_selection = Some(self.version + 1);
            self.scene_pending = true;
        }
        let used = scene
            .tiles
            .iter()
            .chain(&scene.background)
            .map(|t| Arc::as_ptr(t) as usize)
            .collect::<HashSet<_>>();
        let now = Instant::now();
        for ((key, n), tile) in &self.gpu {
            if used.contains(&(Arc::as_ptr(tile) as usize)) {
                self.mesh_used
                    .insert((*key, *n, shared_field::Field::default()), now);
            }
        }
        for (key, tile) in &self.local_gpu {
            if used.contains(&(Arc::as_ptr(tile) as usize)) {
                self.mesh_used.insert(*key, now);
            }
        }
        self.remembered.push_back(scene);
    }
    fn trim_gpu_cache(&mut self, protected: &HashSet<MeshKey>) {
        const BUDGET: usize = 512 * 1024 * 1024;
        let mut bytes = self
            .gpu
            .values()
            .chain(self.local_gpu.values())
            .map(|t| t.bytes)
            .sum::<usize>();
        if bytes + self.renderer.source_bytes() <= BUDGET {
            return;
        }
        let mut entries = self
            .gpu
            .iter()
            .map(|((k, n), t)| ((*k, *n, shared_field::Field::default()), t.bytes))
            .chain(self.local_gpu.iter().map(|(k, t)| (*k, t.bytes)))
            .collect::<Vec<_>>();
        entries.sort_by_key(|(k, _)| self.mesh_used.get(k).copied());
        // まず未使用の古いGPUデータを除き、なお不足するときだけ最古の方向記録を一件外す。
        loop {
            for &(key, size) in &entries {
                if bytes + self.renderer.source_bytes() <= BUDGET {
                    break;
                }
                if protected.contains(&key) || (key.0.0 == 6 && key.1 == 32 && key.2.depth == 0) {
                    continue;
                }
                let removable = if key.2.depth == 0 {
                    self.gpu.get(&(key.0, key.1))
                } else {
                    self.local_gpu.get(&key)
                }
                .is_some_and(|t| Arc::strong_count(t) == 1);
                if !removable {
                    continue;
                }
                if key.2.depth == 0 {
                    self.gpu.remove(&(key.0, key.1));
                } else {
                    self.local_gpu.remove(&key);
                }
                self.mesh_used.remove(&key);
                bytes = bytes.saturating_sub(size);
            }
            if bytes + self.renderer.source_bytes() <= BUDGET || self.remembered.len() <= 1 {
                break;
            }
            self.remembered.pop_front();
        }
        let keep = self
            .gpu
            .keys()
            .map(|(k, _)| *k)
            .chain(self.local_gpu.keys().map(|(k, _, _)| *k))
            .chain(self.wanted.iter().copied())
            .collect::<HashSet<_>>();
        self.packets
            .retain(|k, _| k.0 == self.base_level || keep.contains(k));
    }
    fn preparation_plan(&mut self) -> Arc<Vec<PlannedField>> {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        let c = &self.camera;
        if c.observer {
            // 全方位の曲面準備は眼の位置と画角に依存し、注視点・方角には依存しない。
            let reference = self
                .preparation_camera
                .as_ref()
                .filter(|old| old.same_preparation(c))
                .unwrap_or(c);
            for value in reference.eye().into_iter().chain([
                c.fov_y,
                c.viewport[0],
                c.viewport[1],
                c.mesh_pixels,
            ]) {
                value.to_bits().hash(&mut hash);
            }
        } else {
            for value in [
                c.center[0],
                c.center[1],
                c.height,
                c.distance,
                c.yaw,
                c.pitch,
                c.fov_y,
                c.viewport[0],
                c.viewport[1],
                c.mesh_pixels,
            ] {
                value.to_bits().hash(&mut hash);
            }
        }
        (c.observer, c.globe, self.resolution, self.wire).hash(&mut hash);
        self.wanted.hash(&mut hash);
        let mut roots = self
            .packets
            .keys()
            .filter(|k| k.0 == self.base_level)
            .copied()
            .collect::<Vec<_>>();
        roots.sort();
        roots.hash(&mut hash);
        let stamp = hash.finish();
        if let Some((id, plan)) = &self.preparation {
            if *id == stamp {
                return plan.clone();
            }
        }
        let sample_budget = self.renderer.sample_budget();
        let mut planned = Vec::new();
        // 最小密度でも全区画を予算に収められるよう、先に評価区画の分割数を抑える。
        let field_limit = if c.observer {
            (sample_budget as usize / 17usize.pow(2) / (self.wanted.len() + roots.len()).max(1))
                .clamp(1, 64)
        } else {
            64
        };

        for &key in &self.wanted {
            for field in self.fields(key, field_limit) {
                let (n, pixels) = self.desired_resolution(key, field);
                planned.push((key, field, n, pixels, false));
            }
        }
        let covered = shared_field::Coverage::new(&self.wanted);
        for &key in self
            .catalog
            .keys()
            .filter(|k| k.0 == self.base_level && self.packets.contains_key(k))
        {
            for field in self.fields(key, field_limit) {
                if covered.covers(key, field) {
                    continue;
                }
                let (n, pixels) = self.desired_resolution(key, field);
                planned.push((key, field, n, pixels, true));
            }
        }
        // 拡大時は画面外の格子と、画面内でまだ表示していない細かさから先に削る。
        let mut retained = HashMap::new();
        if self.preparation_camera.as_ref().is_some_and(|old| {
            c.can_extend_observer_lod(old) && c.yaw == old.yaw && c.pitch == old.pitch
        }) {
            retained.extend(self.shown.iter().map(|tile| ((tile.key, tile.field), tile.n)));
        }
        for (key, field, n, _, _) in &mut planned {
            if let Some(&old) = retained.get(&(*key, *field)) {
                if old > *n && c.may_be_visible(field.world_bounds(*key)) {
                    *n = old.min(self.resolution.max(32));
                }
            }
        }
        limit_preparation_samples(&mut planned, sample_budget, |&(key, field, _, _, _)| {
            let visible = c.may_be_visible(field.world_bounds(key));
            let minimum = if c.observer && !visible { 8 } else { 16 };
            (visible, retained.get(&(key, field)).copied().unwrap_or(0), minimum)
        });
        if c.observer {
            // 一枚ずつ切り替えられるよう、画面内に掛かるタイルの区画をまとめて準備する。
            let mut visible = HashMap::<Key, u32>::new();
            for &(key, field, n, _, _) in &planned {
                if c.may_be_visible(field.world_bounds(key)) {
                    let density = visible.entry(key).or_default();
                    *density = (*density).max(n);
                }
            }
            planned.sort_by_key(|&(key, _, _, _, background)| {
                (background, std::cmp::Reverse(visible.get(&key).copied().unwrap_or(0)))
            });
        } else {
            planned.sort_by_cached_key(|&(key, field, _, _, background)| {
                (!c.may_be_visible(field.world_bounds(key)), background)
            });
        }
        let planned = Arc::new(planned);
        self.preparation = Some((stamp, planned.clone()));
        self.preparation_camera = Some(self.camera.clone());
        planned
    }
    fn scene(&mut self) -> Result<bool> {
        self.renderer.begin_upload_batch();
        let result = self.prepare_scene();
        // 途中で不足・エラーになった場合も、準備済みの曲面は投入して次回へつなぐ。
        self.renderer.flush_upload_batch();
        result
    }
    fn prepare_scene(&mut self) -> Result<bool> {
        let missing = self
            .wanted
            .iter()
            .any(|key| !self.packets.contains_key(key));
        if missing && !self.loading {
            self.queued = true;
            self.ready_since = None;
            self.status = "不足している地形タイルを再取得中".into();
        }
        if self.remembered_until_selection.is_some() {
            return Ok(false);
        }
        // 復号や既存の遷移を待つ間にも、届いた曲面からGPU準備を進める。
        let mut upload_time = Duration::ZERO;
        let mut uploaded = 0;
        let mut incomplete = missing;
        if !self.animate || self.transition.elapsed() >= self.transition_duration {
            self.previous.clear();
        }
        // 地図で詳細区画を表示中は、タイル全体の仮格子を経由すると
        // 同一レベルでも一瞬粗くなる。次の区画を準備してから直接切り替える。
        let detailed_map = !self.camera.observer
            && self.camera.auto
            && self.shown.iter().any(|t| t.field.depth > 0 || t.n > 128);
        if self.camera.auto
            && !detailed_map
            && (self.resolution != 0 || self.refinement_pending.is_some())
            && !self.wanted.is_empty()
            && let Some(done) = self.prepare_tile_lod()?
        {
            return Ok(done);
        }
        let mut next = Vec::new();
        let mut background = Vec::new();
        let sample_budget = self.renderer.sample_budget();
        let planned = self.preparation_plan();
        let protected = preparing_meshes(planned.iter().map(|(k, f, n, _, _)| (*k, *f, *n)));
        self.trim_gpu_cache(&protected);
        let mut background_keys = HashSet::new();
        let mut remaining_samples = sample_budget;
        let mut required_samples = planned
            .iter()
            .map(|(_, _, n, _, _)| u64::from(*n + 1).pow(2))
            .sum::<u64>();
        let mut pending_tiles = HashSet::new();
        for (key, field, n, _, is_background) in planned.iter().copied() {
            let mut mark_pending = || {
                incomplete = true;
                if !is_background {
                    pending_tiles.insert(key);
                }
            };
            let samples = u64::from(n + 1).pow(2);
            required_samples -= samples;
            let available_samples = remaining_samples.saturating_sub(required_samples);
            if !self.packets.contains_key(&key) {
                mark_pending();
                continue;
            }
            if needs_background_mesh(field, n) && background_keys.insert(key) {
                if !self.gpu.contains_key(&(key, 32)) {
                    if uploaded >= shared_render::MAX_UPLOAD_JOBS
                        || (uploaded > 0 && upload_time >= Duration::from_millis(2))
                    {
                        mark_pending();
                        continue;
                    }
                    uploaded += 1;
                }
                let upload_started = Instant::now();
                let Some(base) = self.tile(key, 32)? else {
                    mark_pending();
                    continue;
                };
                upload_time += upload_started.elapsed();
                background.push(base);
            }
            let cached = if field.depth > 0 {
                self.cached_local(key, n, field, available_samples)
            } else {
                self.gpu.get(&(key, n)).cloned()
            };
            if let Some(tile) = cached {
                self.mesh_used.insert((key, tile.n, field), Instant::now());
                remaining_samples = remaining_samples.saturating_sub(u64::from(tile.n + 1).pow(2));
                if is_background {
                    background.push(tile);
                } else {
                    next.push(tile);
                }
                continue;
            }
            if uploaded >= shared_render::MAX_UPLOAD_JOBS
                || (uploaded > 0 && upload_time >= Duration::from_millis(2))
                || !self.renderer.can_upload(n)
            {
                mark_pending();
                continue;
            }
            uploaded += 1;
            let upload_started = Instant::now();
            let tile = if field.depth > 0 {
                let packet = self.packets.get(&key).unwrap();
                let tile = self.renderer.upload_field(packet, n, field)?;
                self.mesh_used.insert((key, n, field), Instant::now());
                self.local_gpu.insert((key, n, field), tile.clone());
                tile
            } else {
                let Some(tile) = self.tile(key, n)? else {
                    mark_pending();
                    continue;
                };
                tile
            };
            upload_time += upload_started.elapsed();
            remaining_samples = remaining_samples.saturating_sub(samples);
            if is_background {
                background.push(tile);
            } else {
                next.push(tile);
            }
        }
        if incomplete {
            if self.camera.auto && !detailed_map {
                // タイルの全区画が揃ったものだけ切り替え、未準備の地形を残す。
                let prepared: HashSet<_> = self
                    .wanted
                    .iter()
                    .copied()
                    .filter(|key| {
                        !pending_tiles.contains(key)
                            && self.camera.may_be_visible(shared_data::bounds(*key))
                    })
                    .collect();
                next.retain(|tile| prepared.contains(&tile.key));
                next.extend(
                    self.shown
                        .iter()
                        .filter(|tile| !prepared.contains(&tile.key))
                        .cloned(),
                );
                // 完成時の予算には遷移用の余裕がある。旧区画と新しい格子が
                // 一時的に混ざるときは、実際の描画アトラスの上限で判定する。
                let samples = next.iter().chain(&self.local_background).chain(&self.roots)
                    .chain(&self.previous)
                    .map(|tile| u64::from(tile.n + 1).pow(2))
                    .sum::<u64>();
                let atlas_limit = self.renderer.state.device.limits().max_storage_buffer_binding_size;
                // 地図では次のズームでこの混在した面も遷移元になる。
                let budget = if self.camera.observer { u64::from(atlas_limit) } else { u64::from(atlas_limit) / 2 };
                if samples.saturating_mul(32) <= budget
                    && !same_meshes(&self.shown, &next)
                {
                    self.install_prepared_scene(next, self.local_background.clone());
                }
            }
            return Ok(false);
        }
        let installed = self.install_prepared_scene(next, background);
        if installed {
            self.trim_gpu_cache(&HashSet::new());
        }
        Ok(installed)
    }

    // 地図のズーム中も、画面内を一律32分割の仮表示に戻さない。
    // 全対象に予算を分け、到着順で密度が変わるのを防ぐ。
    fn tile_lod_density(&self) -> HashMap<Key, u32> {
        let base = shared_field::Field::default();
        let map = !self.camera.observer && self.resolution > 0 && self.wire < 3;
        let mut plan = self
            .wanted
            .iter()
            .map(|&key| {
                let (n, pixels) = if map && self.camera.may_be_visible(shared_data::bounds(key)) {
                    let (n, pixels) = self.desired_resolution(key, base);
                    // 分割区画が届くまでの格子は、旧地形と重ねられるよう128分割までにする。
                    (n.clamp(32, 128), pixels)
                } else {
                    (32, 0.)
                };
                (key, base, n, pixels, false)
            })
            .collect::<Vec<_>>();
        // 先に届いたタイルを表示するとき、入れ替え前の区画にも半分を残す。
        limit_preparation_samples(&mut plan, self.renderer.sample_budget() / 2, |_| (true, 0, 32));
        plan.into_iter().map(|(key, _, n, _, _)| (key, n)).collect()
    }

    fn prepare_tile_lod(&mut self) -> Result<Option<bool>> {
        let wanted: HashSet<_> = self.wanted.iter().copied().collect();
        let shown: HashSet<_> = self.shown.iter().map(|tile| tile.key).collect();
        if wanted == shown {
            // 中間LODはすでに表示できる。細かい格子を待たず次の選択へ進む。
            return Ok(self.refinement_pending.map(|_| true));
        }
        let base = shared_field::Field::default();
        let density = self.tile_lod_density();
        let protected = preparing_meshes(density.iter().map(|(&key, &n)| (key, base, n)));
        self.trim_gpu_cache(&protected);
        let pending = prioritize_terrain_tiles(
            &self.camera,
            self.wanted.iter().copied().filter(|key| !shown.contains(key)),
        );
        let mut ready = Vec::new();
        let mut uploaded = 0;
        let started = Instant::now();
        for (key, visible) in pending.iter().copied() {
            if !self.packets.contains_key(&key) {
                continue;
            }
            let n = density[&key];
            if !self.gpu.contains_key(&(key, n)) {
                if uploaded >= shared_render::MAX_UPLOAD_JOBS
                    || (uploaded > 0 && started.elapsed() >= Duration::from_millis(2))
                {
                    continue;
                }
                uploaded += 1;
            }
            if let Some(tile) = self.tile(key, n)? {
                ready.push((tile, visible));
            }
        }
        let complete = ready.len() == pending.len();
        let mut next = ready
            .into_iter()
            .filter_map(|(tile, visible)| (complete || visible).then_some(tile))
            .collect::<Vec<_>>();
        if !complete && next.is_empty() {
            return Ok(Some(false));
        }

        // 子だけ先に届いても、まだ子が覆わない部分には元の親を背景として残す。
        let replacements = next.iter().map(|tile| tile.key).collect::<Vec<_>>();
        let mut background = self.local_background.clone();
        let mut background_keys: HashSet<_> = background
            .iter()
            .map(|tile| (tile.key, tile.n, tile.field))
            .collect();
        for tile in &self.shown {
            if replacements.iter().any(|&key| selection::ancestor(tile.key, key)) {
                if background_keys.insert((tile.key, tile.n, tile.field)) {
                    background.push(tile.clone());
                }
            } else if wanted.contains(&tile.key)
                || (!complete && !replacements.iter().any(|&key| selection::ancestor(key, tile.key)))
            {
                next.push(tile.clone());
            }
        }
        // ズームを続けると、前の範囲の親や細分化済みの区画も同時に残る。
        // 新旧の面を重ねられなければ、仮表示を挟まず通常の区画準備へ進む。
        let samples = next.iter().chain(&background).chain(&self.roots)
            .map(|tile| u64::from(tile.n + 1).pow(2))
            .sum::<u64>();
        let limit = self.renderer.state.device.limits().max_storage_buffer_binding_size;
        if samples.saturating_mul(32) > u64::from(limit) / 2 {
            return Ok(None);
        }
        let installed = self.install_prepared_scene(next, background);
        if installed {
            self.trim_gpu_cache(&protected);
        }
        Ok(Some(installed && complete && self.refinement_pending.is_some()))
    }

    fn install_prepared_scene(
        &mut self,
        next: Vec<Arc<shared_render::Tile>>,
        background: Vec<Arc<shared_render::Tile>>,
    ) -> bool {
        // 同じ評価区画の順番だけが変わっても、再遷移やその完了待ちを発生させない。
        let changed = !same_meshes(&self.shown, &next);
        if changed
            && !self.previous.is_empty()
            && self.transition.elapsed() < self.transition_duration
        {
            return false;
        }
        // 呼び出し元で未準備の区画を補い、背景と本体を同時に切り替える。
        if changed {
            let old_keys: HashSet<_> = self.shown.iter().map(|tile| tile.key).collect();
            let new_keys: HashSet<_> = next.iter().map(|tile| tile.key).collect();
            let lod_changed = old_keys != new_keys && old_keys.iter().any(|&old| {
                new_keys.iter().any(|&new| {
                    old.0 != new.0
                        && (selection::ancestor(old, new) || selection::ancestor(new, old))
                })
            });
            let prior = if self.animate && lod_changed {
                self.renderer.animation_source()
            } else {
                None
            };
            if let Some((tiles, primary)) = prior {
                self.previous = tiles;
                self.previous_primary = primary;
                self.transition_duration = Duration::from_millis(
                    if self.refinement_pending.is_some_and(|(_, gap)| {
                        gap.saturating_add(selection::level_gap(
                            &self.wanted,
                            &self.displayed_levels(),
                        )) >= 2
                    }) {
                        100
                    } else {
                        450
                    },
                );
                self.transition = Instant::now();
            } else {
                self.previous.clear();
                self.previous_primary = 0;
                self.transition = Instant::now() - Duration::from_secs(1);
            }
            self.shown = next;
            if let Some((displayed, _)) = self.refinement_pending.as_mut() {
                *displayed = Instant::now();
            }
        }
        self.local_background = background;
        if !self.animate || self.transition.elapsed() >= self.transition_duration {
            self.previous.clear();
        }
        self.remember_scene();
        true
    }
    fn open_landcover(&mut self, ctx: &egui::Context) {
        self.renderer.clear_landcover();
        self.landcover = None;
        self.landcover_status.clear();
        if !self.landcover_path.trim().is_empty() {
            self.landcover = Some(landcover::Loader::start(
                PathBuf::from(&self.landcover_path),
                ctx.clone(),
                true,
            ));
            self.landcover_visible = true;
            self.landcover_status = "地表SQLiteを読み込み中".into();
        }
    }

    fn update_landcover(&mut self) {
        let Some(loader) = &mut self.landcover else {
            return;
        };
        if self.renderer.landcover_blend(self.landcover_style.animate) >= 1. {
            self.renderer.finish_landcover_transition();
            let mut detail = None;
            for message in loader.receive.try_iter() {
                match message {
                    landcover::Message::Extent {
                        bounds,
                        credits,
                        supports_blur,
                        layered,
                        has_hillshade,
                        split_land,
                        unified_land,
                        has_bare,
                        default_bare_on_top,
                        l3_zoom,
                        l4_zoom,
                        has_l2,
                        has_z7,
                    } => {
                        loader.extent = Some(bounds);
                        loader.credits = credits;
                        loader.supports_blur = supports_blur;
                        loader.has_hillshade = has_hillshade;
                        loader.layered = layered;
                        loader.split_land = split_land;
                        loader.unified_land = unified_land;
                        loader.has_bare = has_bare;
                        self.landcover_style.bare_on_top = default_bare_on_top;
                        self.landcover_style.l3_zoom = l3_zoom;
                        self.landcover_style.l4_zoom = l4_zoom;
                        self.landcover_style.has_l2 = has_l2;
                        self.landcover_style.has_z7 = has_z7;
                    }
                    landcover::Message::Overview(image) => {
                        self.renderer.upload_landcover(image, true, false);
                        if self.landcover_status == "地表SQLiteを読み込み中" {
                            self.landcover_status = "地表プレビュー".into();
                        }
                    }
                    landcover::Message::Detail(image) => detail = Some(image),
                    landcover::Message::Error(error) => self.landcover_status = error,
                }
            }
            if let Some(image) = detail {
                self.landcover_status = format!("{}", image.status());
                self.renderer
                    .upload_landcover(image, false, self.landcover_style.animate);
            }
        }
        if self.landcover_visible
            && loader.extent.is_some()
            && self.last_landcover_request.elapsed() > Duration::from_millis(160)
        {
            let span = 2f64.powf((self.camera.distance.max(100.).log2() * 2.).ceil() / 2.) * 4.;
            let step = span / 16.;
            let center = self.camera.center.map(|v| (v / step).round() * step);
            let size = [1536, 1536];
            loader.request(
                self.landcover_style
                    .request(center, size, span / size[0] as f64),
            );
            self.last_landcover_request = Instant::now();
        }
    }

    fn start_worker(&mut self, ctx: &egui::Context) {
        let (send, requests) = mpsc::channel();
        let (messages, receive) = mpsc::channel();
        let path = PathBuf::from(&self.path);
        let context = ctx.clone();
        self.live_camera = LiveTerrainCamera::default();
        let camera = Arc::clone(&self.live_camera);
        std::thread::spawn(move || worker(path, requests, messages, context, camera));
        self.send = send;
        self.receive = receive;
    }
    fn open(&mut self, ctx: &egui::Context) {
        self.start_worker(ctx);
        self.selected_version = None;
        self.load_failed = false;
        self.catalog.clear();
        self.packets.clear();
        self.gpu.clear();
        self.renderer.reset_sources();
        self.local_gpu.clear();
        self.mesh_used.clear();
        self.remembered.clear();
        self.remembered_until_selection = None;
        self.local_background.clear();
        self.roots.clear();
        self.shown.clear();
        self.previous.clear();
        self.wanted.clear();
        self.pending_roots.clear();
        self.scene_pending = false;
        self.refinement_pending = None;
        self.preparation = None;
        self.queued = true;
        self.loading = true;
        self.ready_since = None;
    }
}
/// 停止直後・0.4秒後・1.2秒後の3段階。DPIに依存せず実画面のpxを基準にする。
fn refinement_spacing(idle: Duration, pixels_per_point: f32) -> f64 {
    let pixels = if idle < Duration::from_millis(400) {
        3.
    } else if idle < Duration::from_millis(1200) {
        1.5
    } else {
        0.75
    };
    pixels / f64::from(pixels_per_point.max(1.))
}

fn terrain_canvas(ui: &mut egui::Ui, embedded: Option<egui::Rect>) -> (egui::Rect, egui::Response) {
    if let Some(rect) = embedded {
        // 写真の縦横比に合わせた端数を保つ。再配置で丸めると、カメラ設定時と
        // 描画時で寸法が交互に変わり、毎フレーム地形の選択をやり直してしまう。
        let response = ui.allocate_rect(rect, egui::Sense::hover());
        (rect, response)
    } else {
        ui.allocate_exact_size(ui.available_size().max(egui::vec2(1., 1.)), egui::Sense::drag())
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if self.frozen_morph.is_none() {
            self.update_landcover();
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = now;
        if dt > 0. {
            self.fps = self.fps * 0.9 + 0.1 / dt;
        }
        if self.frozen_morph.is_none() {
            let dropped = ctx.input(|i| i.raw.dropped_files.iter().find_map(|f| f.path.clone()));
            if let Some(path) = dropped.filter(|_| self.embedded_rect.is_none()) {
                self.path = path.to_string_lossy().into();
                self.open(ctx);
            }
            let idle = now.duration_since(self.last_interaction);
            let spacing = refinement_spacing(idle, ctx.pixels_per_point());
            // 準備が済んだら段階的に細かくする。操作を再開しただけで完成済みの
            // 密度を粗く戻すと同じ座標の標高が上下するため、密度を下げない。
            if !self.path.is_empty() && spacing < self.camera.mesh_pixels && !self.scene_pending {
                self.camera.mesh_pixels = spacing;
                self.scene_pending = true;
            }
            let mut scene_changed = false;
            // 通知はArc参照だけなので全件取り込み、GPUへの転送件数は別に制限する。
            for message in drain_messages(&self.receive) {
                match message {
                    Message::Catalog(
                        catalog,
                        generation,
                        credits,
                        level_errors,
                        coarse_level_errors,
                        default_slope,
                    ) => {
                        self.default_slope = default_slope;
                        if self.generation.is_empty() && self.frozen_morph.is_none() {
                            self.settings[0] = default_slope;
                        }

                        self.camera.level_errors_m = level_errors;
                        self.camera.coarse_level_errors_m = coarse_level_errors;
                        self.base_level = catalog.keys().map(|k| k.0).min().unwrap_or(6);
                        self.catalog_maximum = catalog.keys().map(|k| k.0).max();
                        let maximum = self.catalog_maximum.unwrap_or(6);
                        self.camera.maximum = if self.camera.auto {
                            maximum
                        } else {
                            self.camera.maximum.clamp(self.base_level, maximum)
                        };
                        if self.smoke.is_some() {
                            if let Some(z) = std::env::var("YAMAMUKI_TERRAIN_CHECK_LEVEL")
                                .ok()
                                .and_then(|v| v.parse::<u32>().ok())
                                .filter(|z| catalog.keys().any(|k| k.0 == *z))
                            {
                                self.camera.maximum = z;
                                self.camera.auto = false;
                            }
                        }
                        self.catalog = catalog;
                        self.generation = generation;
                        self.credits = credits;
                        self.queued = true;
                    }
                    Message::Packet(version, packet, root) => {
                        let key = packet.key;
                        self.packets.insert(key, packet);
                        if root {
                            if key.0 != self.base_level && !self.fallback_keys.contains(&key) {
                                continue;
                            }
                            scene_changed |= self.camera.projected(key).0;
                            if !self.roots.iter().any(|t| t.key == key)
                                && !self.pending_roots.contains(&key)
                            {
                                self.pending_roots.push_back(key);
                            }
                        } else if version == self.version || self.wanted.contains(&key) {
                            scene_changed = true;
                        }
                    }
                    Message::Selected(version, keys, remaining_gap) => {
                        if version == self.version {
                            self.selected_version = Some(version);
                            self.load_failed = false;
                            if self
                                .remembered_until_selection
                                .is_some_and(|v| version >= v)
                            {
                                self.remembered_until_selection = None;
                            }
                            self.refinement_pending =
                                (remaining_gap > 0).then(|| (Instant::now(), remaining_gap));
                            self.wanted = keys;
                            let mut fallback_keys = self.wanted.clone();
                            fallback_keys.extend(self.shown.iter().map(|tile| tile.key));
                            let keep = selection::fallback_ancestors(&self.catalog, &fallback_keys)
                                .into_iter()
                                .collect::<HashSet<_>>();
                            self.roots.retain(|tile| {
                                tile.key.0 == self.base_level || keep.contains(&tile.key)
                            });
                            self.pending_roots
                                .retain(|key| key.0 == self.base_level || keep.contains(key));
                            self.fallback_keys = keep;
                            for &key in &self.fallback_keys {
                                if self.packets.contains_key(&key)
                                    && !self.roots.iter().any(|tile| tile.key == key)
                                    && !self.pending_roots.contains(&key)
                                {
                                    self.pending_roots.push_front(key);
                                }
                            }
                            scene_changed = true;
                        }
                    }
                    Message::Ready(version, n, seconds) => {
                        if version == self.version {
                            self.loading = false;
                            self.status = if self.refinement_pending.is_some() {
                                format!(
                                    "地形を段階的に精細化中 {n}タイル ／ 復号・補助情報 {seconds:0.2}秒"
                                )
                            } else {
                                format!("読込完了 {n}タイル ／ 復号・補助情報 {seconds:0.2}秒")
                            };
                            self.ready_since = Some(now);
                            if self.smoke.is_some() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                            }
                            scene_changed = true;
                        }
                    }
                    Message::Preparing(message) => {
                        self.status = message;
                    }
                    Message::Error(error) => {
                        self.load_failed = true;
                        self.refinement_pending = None;
                        self.remembered_until_selection = None;
                        eprintln!("地形読込: {error}");
                        self.loading = false;
                        self.status = error;
                    }
                }
            }
            for _ in 0..4 {
                let Some(key) = self.pending_roots.pop_front() else {
                    break;
                };
                match self.tile(key, 32) {
                    Ok(Some(tile)) => self.roots.push(tile),
                    Err(e) => self.status = format!("{e:#}"),
                    _ => {
                        self.pending_roots.push_front(key);
                        break;
                    }
                }
            }
            if scene_changed {
                self.scene_pending = true;
            }
            if self.scene_pending
                || (!self.previous.is_empty()
                    && self.transition.elapsed() >= self.transition_duration)
            {
                match self.scene() {
                    Ok(done) => self.scene_pending = !done,
                    Err(e) => {
                        self.status = format!("{e:#}");
                        self.load_failed = true;
                        self.loading = false;
                        self.scene_pending = false;
                        self.refinement_pending = None;
                    }
                }
            }
            let mut changed = false;
            if self.embedded_rect.is_none() {
                egui::TopBottomPanel::top("settings").show(ctx,|ui|{
            ui.horizontal_wrapped(|ui|{
                ui.strong("山むき・データビューワ／地形");
                for (label,name) in [("全国","national"),("富士山","fuji"),("槍ヶ岳","yari"),("筑波山","tsukuba")] {
                    if ui.button(label).clicked(){self.region(name);}
                }
                ui.label(format!("{:0.0} fps",self.fps));
            });
            if let Some(loader) = self.landcover.as_ref().filter(|_| self.landcover_visible) {
                ui.horizontal_wrapped(|ui| self.landcover_style.level_picker(ui, loader.layered, loader.split_land, loader.unified_land, loader.has_bare, loader.has_hillshade));
            }
            egui::CollapsingHeader::new("表示・SQLite設定").default_open(true).show(ui,|ui|{
                ui.horizontal(|ui|{ui.text_edit_singleline(&mut self.path);if ui.button("地形SQLiteを開く").clicked(){self.open(ctx);}});
                ui.horizontal_wrapped(|ui|{
                    ui.checkbox(&mut self.landcover_visible,"地表分類");
                    ui.text_edit_singleline(&mut self.landcover_path);
                    if ui.button("地表SQLiteを開く").clicked(){self.open_landcover(ctx);}
                    ui.label(&self.landcover_status);
                    if let Some(loader) = self.landcover.as_ref().filter(|_| self.landcover_visible) {
                        self.landcover_style.controls(ui, loader.supports_blur, loader.layered, loader.has_hillshade);
                    }
                });
                ui.horizontal_wrapped(|ui|{
                    changed|=ui.checkbox(&mut self.camera.auto,"自動LOD").changed();
                    let old=self.camera.maximum;
                    egui::ComboBox::from_label("最大／固定").selected_text(format!("z{old}")).show_ui(ui,|ui|{
                        for z in self.catalog.keys().map(|k|k.0).collect::<std::collections::BTreeSet<_>>() {let label=format!("z{z}・{}m",self.camera.level_error(z));ui.selectable_value(&mut self.camera.maximum,z,label);}
                    });
                    changed|=old!=self.camera.maximum;
                    changed|=ui.add(egui::Slider::new(&mut self.camera.lod_quality,0.5..=4.).text("LOD精細度")).changed();
                    let old=self.resolution;
                    egui::ComboBox::from_label("GPU描画分割の上限").selected_text(old.to_string()).show_ui(ui,|ui|{
                        for n in [0,32,64,128,256,512] {ui.selectable_value(&mut self.resolution,n,if n==0{"なし・制御点TIN".into()}else{n.to_string()});}
                    });
                    changed|=old!=self.resolution;
                    ui.add(egui::Slider::new(&mut self.settings[0],0.0..=1.).text("全域傾き調整"));
                    ui.add(egui::Slider::new(&mut self.settings[1],0.0..=6.).text("陰影の強さ"));
                    ui.checkbox(&mut self.smooth,"滑らかな陰影");
                    egui::ComboBox::from_id_salt("wire").selected_text(["ワイヤーなし","描画網＋陰影","描画網のみ","制御点TIN＋陰影","制御点TINのみ"][self.wire as usize]).show_ui(ui,|ui|{
                        for (i,label) in ["ワイヤーなし","描画網＋陰影","描画網のみ","制御点TIN＋陰影","制御点TINのみ"].iter().enumerate(){ui.selectable_value(&mut self.wire,i as u32,*label);}
                    });
                    ui.checkbox(&mut self.borders,"タイル境界");ui.checkbox(&mut self.colors,"LOD色分け");ui.checkbox(&mut self.join,"異LOD接合");ui.checkbox(&mut self.animate,"レベル切り替えをアニメーション");
                });
            });
            if self.scene_pending&&!self.loading{ui.label("GPU曲面を準備中（直前の地形を維持）");}else{ui.label(&self.status);}
            ui.label(&self.credits);
            if let Some(loader)=self.landcover.as_ref().filter(|_|self.landcover_visible){ui.label(&loader.credits);}
            let levels=self.shown.iter().map(|t|t.key.0).collect::<std::collections::BTreeSet<_>>();
            ui.label(format!("左ドラッグ 移動 ／ ホイール 拡大縮小 ／ 右ドラッグ 回転・傾き ／ 表示 {:?} ／ z6常駐 {}枚 ／ GPU {:0.1} MiB",
                levels,self.roots.len(),self.gpu.values().map(|t|t.bytes as f64).sum::<f64>()/1048576.));
            let (triangles,patches,extra_bytes)=self.renderer.metrics();
            ui.label(format!("制御点 {} ／ 描画三角形 {} ／ {}パッチ ／ GPU接合・モーフ {:0.1} MiB ／ 表示タイルの圧縮BLOB {:0.1} MiB",
                self.shown.iter().map(|t|t.controls).sum::<usize>(),
                triangles,patches,extra_bytes as f64/1048576.,
                self.shown.iter().map(|t|t.compressed_bytes as f64).sum::<f64>()/1048576.));
        });
            }
            if changed {
                self.last_interaction = now;
                self.settled = false;
                self.queued = true;
            }
            if self.camera.auto
                && !self.settled
                && self.last_interaction.elapsed() >= Duration::from_secs(3)
            {
                self.settled = true;
                self.queued = true;
            }
        }
        let time = ctx.input(|i| i.time).to_bits();
        let fresh_input =
            self.frozen_morph.is_none() && self.embedded_rect.is_none() && time != self.input_stamp;
        self.input_stamp = time;
        let mut draw = |ui: &mut egui::Ui| {
            let (rect, response) = terrain_canvas(ui, self.embedded_rect);
            let viewport = [rect.width() as f64, rect.height() as f64];
            // 写真の拡大中は画面に収まる部分だけを描く。LOD は写真全体の寸法を保つ。
            if self.frozen_morph.is_none() && self.photo_crop.is_none() && self.camera.viewport != viewport {
                self.camera.viewport = viewport;
                self.queued = true;
            }
            if fresh_input {
                let delta = ctx.input(|i| i.pointer.delta());
                if response.dragged_by(egui::PointerButton::Secondary) {
                    self.camera.yaw -= delta.x as f64 * 0.006;
                    self.camera.pitch =
                        (self.camera.pitch + delta.y as f64 * 0.006).clamp(0.05, 1.56);
                    self.queued = true;
                } else if response.dragged_by(egui::PointerButton::Primary) {
                    self.camera.pan(delta.x as f64, delta.y as f64);
                    self.queued = true;
                }
                if response.dragged() {
                    self.last_interaction = now;
                    self.settled = false;
                }
                if response.hovered() {
                    let wheel = ctx.input(|i| i.smooth_scroll_delta.y);
                    if wheel != 0. {
                        self.last_interaction = now;
                        self.settled = false;
                        self.camera.distance =
                            (self.camera.distance * (-wheel as f64 * 0.003).exp()).min(10_000_000.);
                        self.queued = true;
                    }
                }
            }
            let callback = self.renderer.frame(
                self.shown.clone(),
                self.local_background
                    .iter()
                    .chain(&self.roots)
                    .cloned()
                    .collect(),
                &self.camera,
                self.settings,
                self.smooth,
                self.wire,
                self.borders,
                self.colors,
                self.join,
                self.previous.clone(),
                {
                    let t = if self.animate {
                        (self.transition.elapsed().as_secs_f32()
                            / self.transition_duration.as_secs_f32())
                        .min(1.)
                    } else {
                        1.
                    };
                    self.frozen_morph.unwrap_or(t * t * (3. - 2. * t))
                },
                self.resolution == 0,
                self.photo_crop,
                rect,
                ctx.pixels_per_point(),
                self.landcover_visible,
                self.landcover_style.animate,
                self.landcover_style.bilinear,
            );
            ui.painter().add(callback);
            ui.painter().image(
                self.renderer.texture,
                rect,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                egui::Color32::WHITE,
            );
        };
        if let Some(rect) = self.embedded_rect {
            let mut ui = egui::Ui::new(
                ctx.clone(),
                egui::Id::new("terrain-map-canvas"),
                egui::UiBuilder::new().max_rect(rect),
            );
            ui.set_clip_rect(rect);
            draw(&mut ui);
        } else {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, draw);
        }

        if self.frozen_morph.is_some() {
            return;
        }
        if self.zoom_probe.is_some() {
            let begin = self.zoom_probe.as_ref().unwrap().1;
            if begin.is_none()
                && !self.loading
                && !self.scene_pending
                && self.refinement_pending.is_none()
                && !self.shown.is_empty()
            {
                self.zoom_probe.as_mut().unwrap().1 = Some(now);
            }
            if let Some(start) = self.zoom_probe.as_ref().unwrap().1 {
                let seconds = start.elapsed().as_secs_f64();
                let distance = 200000. * (500f64 / 200000.).powf((seconds / 4.).min(1.));
                if (self.camera.distance - distance).abs() > 0.001 {
                    self.camera.distance = distance;
                    self.queued = true;
                    self.last_interaction = now;
                    self.settled = false;
                }
                let done = seconds > 4.5
                    && self.refinement_pending.is_none()
                    && !self.loading
                    && !self.scene_pending
                    && !self.queued
                    && self
                        .shown
                        .iter()
                        .map(|t| t.key)
                        .collect::<std::collections::BTreeSet<_>>()
                        == self
                            .wanted
                            .iter()
                            .copied()
                            .collect::<std::collections::BTreeSet<_>>();
                if done || seconds > 60. {
                    let center_level = self
                        .shown
                        .iter()
                        .filter(|t| {
                            let b = shared_data::bounds(t.key);
                            self.camera.center[0] >= b[0]
                                && self.camera.center[0] < b[2]
                                && self.camera.center[1] >= b[1]
                                && self.camera.center[1] < b[3]
                        })
                        .map(|t| t.key.0)
                        .max();
                    let result = serde_json::json!({"complete":done,"seconds":seconds,"zoom_seconds":4.,"distance":self.camera.distance,"center_level":center_level,"maximum":self.camera.maximum,"shown":self.shown.len(),"wanted":self.wanted.len(),"gpu_pending":self.scene_pending,"loading":self.loading,"status":self.status});
                    let path = self.zoom_probe.take().unwrap().0;
                    let _ = std::fs::write(path, serde_json::to_vec_pretty(&result).unwrap());
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        // 中間地形を実際に表示してから次へ進む。視点変更の要求は従来通り優先する。
        if !self.loading
            && !self.scene_pending
            && self
                .refinement_pending
                .is_some_and(|(t, gap)| gap >= 2 || t.elapsed() >= Duration::from_millis(100))
        {
            self.refinement_pending = None;
            self.queued = true;
        }
        if self.queued && !self.catalog.is_empty() {
            self.version += 1;
            self.load_failed = false;
            self.loading = true;
            self.queued = false;
            self.ready_since = None;
            if self
                .send
                .send(Request {
                    version: self.version,
                    camera: self.camera.clone(),
                    resident: self.packets.keys().copied().collect(),
                    displayed: Some(self.displayed_levels()),
                })
                .is_err()
            {
                // 復号エラー等でワーカーが終了していても、次の操作を永久に待たせない。
                // 表示済みメッシュは保ち、元データを読み出すスレッドだけを再開する。
                self.start_worker(ctx);
                self.queued = true;
                self.status = "地形の読み込み処理を再開中".into();
            }
        }
        if self.smoke.is_some()
            && (self
                .ready_since
                .is_some_and(|t| now.duration_since(t) > Duration::from_secs(8))
                || now.duration_since(self.last_interaction) > Duration::from_secs(20))
            && !self.screenshot_requested
        {
            eprintln!(
                "描画検査: {} / loading={} / shown={} / wanted={}",
                self.status,
                self.loading,
                self.shown.len(),
                self.wanted.len()
            );
            for tile in &self.shown {
                if tile.local_field() {
                    eprintln!(
                        "局所評価 z{} / {:.1} m / {}分割 / 格子間隔 {:.3} m",
                        tile.key.0,
                        tile.side,
                        tile.n,
                        tile.side / tile.n as f64
                    );
                }
            }
            let (triangles, patches, bytes) = self.renderer.metrics();
            eprintln!(
                "描画量: {triangles} 三角形 / {patches} パッチ / 共有GPU情報 {:.2} MiB",
                bytes as f64 / 1048576.
            );
            self.screenshot_requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        for event in ctx.input(|i| i.events.clone()) {
            if let egui::Event::Screenshot { image, .. } = event {
                if let Some(path) = &self.smoke {
                    if let Err(e) = landcover::write_screenshot(path, &image) {
                        self.status = format!("{e:#}");
                    }
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
        if self.smoke.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if !self.path.is_empty()
            && (self.last_interaction.elapsed() < Duration::from_millis(1200)
                || self.camera.mesh_pixels
                    > refinement_spacing(Duration::from_millis(1200), ctx.pixels_per_point()))
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if self.loading
            || self.scene_pending
            || self.refinement_pending.is_some()
            || self.transition.elapsed() < self.transition_duration
            || self.renderer.landcover_blend(self.landcover_style.animate) < 1.
            || !self.pending_roots.is_empty()
        {
            ctx.request_repaint_after(Duration::from_millis(16));
        } else if !self.settled {
            ctx.request_repaint_after(Duration::from_secs(1));
        }
    }
}
fn install_fonts(ctx: &egui::Context) {
    for path in [
        "C:/Windows/Fonts/meiryo.ttc",
        "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
        "/System/Library/Fonts/ヒラギノ角ゴシック W3.otf",
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts
                .font_data
                .insert("日本語".into(), Arc::new(egui::FontData::from_owned(bytes)));
            fonts
                .families
                .get_mut(&egui::FontFamily::Proportional)
                .unwrap()
                .push("日本語".into());
            ctx.set_fonts(fonts);
            break;
        }
    }
}

/// 地形と同じ透視投影を地点マークとクリック座標にも使う。
#[derive(Clone)]
pub struct Projection {
    camera: selection::Camera,
}
/// 正規化した地図座標から、地球の丸みを含めて対象を中央に置く方位と傾きを求める。
pub fn observer_target_angles(
    origin: [f64; 2], height: f64, target: [f64; 2], elevation: f64,
) -> Option<[f64; 2]> {
    let origin = origin.map(|v| v * shared_data::WORLD);
    let target = target.map(|v| v * shared_data::WORLD);
    let mut direction = globe::local(origin, target, elevation) - glam::DVec3::Y * height;
    if !direction.is_finite() || direction.x.hypot(direction.z) < 0.01 {
        return None;
    }
    let angles = |v: glam::DVec3| {
        [(-v.x).atan2(-v.z), (-v.y).atan2(v.x.hypot(v.z)).clamp(-1.5, 1.5)]
    };
    // 描画の接平面は視点の 1 km 前方を基準にするため、同じ座標系で向きを補正する。
    let mut camera = selection::Camera::default();
    for _ in 0..3 {
        let [yaw, pitch] = angles(direction);
        camera.set_observer(origin, height, yaw, pitch, camera.fov_y, camera.viewport);
        direction = globe::local(camera.center, target, elevation)
            - glam::DVec3::Y * camera.height - camera.back() * camera.distance;
    }
    Some(angles(direction))
}

impl Projection {
    fn cylinder_ray(&self, x: f64, y: f64) -> glam::DVec3 {
        let c = &self.camera;
        let (s, cos) = c.roll.sin_cos();
        let angle = x * cos + y * s - c.yaw;
        glam::DVec3::new(angle.sin(), x * s - y * cos - c.pitch.tan(), -angle.cos())
    }

    /// 視点位置を固定し、掴んだ地点がカーソルへ来る方位・傾きだけを求める。
    pub fn observer_grab_angles(
        &self,
        rect: egui::Rect,
        world: [f64; 2],
        height: f64,
        pointer: egui::Pos2,
    ) -> Option<[f64; 2]> {
        let source = &self.camera;
        if !source.observer {
            return None;
        }
        let eye = source.eye();
        let project = |yaw: f64, pitch: f64| {
            let mut camera = source.clone();
            camera.set_observer(
                [eye[0], eye[1]],
                eye[2],
                yaw,
                pitch,
                source.fov_y,
                source.viewport,
            );
            // 描画済みの地面には、足元を掘り下げて標高 0 m より低くなった部分もある。
            // 通常の地点表示用の地平線判定では、そこをつかんで回転できない。
            Projection { camera }.projected(rect, world, height, false).map(|(p, _)| p)
        };
        let mut angles = [source.yaw, source.pitch];
        for _ in 0..8 {
            let at = project(angles[0], angles[1])?;
            let error = pointer - at;
            if error.length() < 0.1 {
                break;
            }
            let step = 0.001;
            let dx = (project(angles[0] + step, angles[1])? - at) / step as f32;
            let dy = (project(angles[0], angles[1] + step)? - at) / step as f32;
            let det = f64::from(dx.x) * f64::from(dy.y) - f64::from(dx.y) * f64::from(dy.x);
            if det.abs() < 1e-8 {
                return None;
            }
            let yaw =
                (f64::from(error.x) * f64::from(dy.y) - f64::from(error.y) * f64::from(dy.x)) / det;
            let pitch =
                (f64::from(dx.x) * f64::from(error.y) - f64::from(dx.y) * f64::from(error.x)) / det;
            angles[0] += yaw.clamp(-0.25, 0.25);
            angles[1] = (angles[1] + pitch.clamp(-0.25, 0.25)).clamp(-1.5, 1.5);
        }
        Some(angles)
    }
    pub fn shape_in_view(&self, shape: &PointShape) -> bool {
        shape.in_view(&self.camera)
    }

    /// 貼付画像の準備前に、地形の標高範囲を含む保守的な視野判定を行う。
    pub fn tile_visible(&self, bounds: [f64; 4]) -> bool {
        self.camera
            .may_be_visible(bounds.map(|v| v * shared_data::WORLD))
    }
    pub fn screen(&self, rect: egui::Rect, world: [f64; 2], height: f64) -> Option<egui::Pos2> {
        self.projected(rect, world, height, true).map(|(screen, _)| screen)
    }
    /// 投影位置と、その奥行きでの地図座標 1 単位あたりの画面上の長さ。
    pub fn screen_with_scale(
        &self,
        rect: egui::Rect,
        world: [f64; 2],
        height: f64,
    ) -> Option<(egui::Pos2, f64)> {
        let (screen, pixels_per_meter) = self.projected(rect, world, height, true)?;
        let meters_per_unit = if self.camera.globe {
            globe::latitude(world[1] * shared_data::WORLD).cos()
                * (1. + height / globe::RADIUS)
                * shared_data::WORLD
        } else {
            self.camera.scale() * shared_data::WORLD
        };
        Some((screen, pixels_per_meter * meters_per_unit))
    }
    fn projected(
        &self,
        rect: egui::Rect,
        world: [f64; 2],
        height: f64,
        check_horizon: bool,
    ) -> Option<(egui::Pos2, f64)> {
        let c = &self.camera;
        let back = c.back();
        let right = c.right();
        let up = back.cross(right);
        let d = if c.globe {
            globe::local(c.center, world.map(|v| v * shared_data::WORLD), height)
                - glam::DVec3::Y * c.height
        } else {
            glam::DVec3::new(
                (world[0] * shared_data::WORLD - c.center[0]) * c.scale(),
                height - c.height,
                (world[1] * shared_data::WORLD - c.center[1]) * c.scale(),
            )
        };
        if check_horizon && c.globe {
            let point = d + glam::DVec3::Y * c.height;
            let eye = back * c.distance + glam::DVec3::Y * c.height;
            if let Some(hit) = globe::intersect(eye, point - eye, 0.) {
                if hit.distance(eye) + 1. < point.distance(eye) {
                    return None;
                }
            }
        }
        if c.cylindrical {
            let v = d - back * c.distance;
            let depth = v.x.hypot(v.z);
            if !depth.is_finite() || depth <= 0.2 || depth > c.far_depth() { return None; }
            let angle = v.x.atan2(-v.z) + c.yaw;
            let scale = rect.height() as f64 / (2. * c.tan_half_fov());
            let offset = egui::vec2(
                (scale * angle.sin().atan2(angle.cos())) as f32,
                (-scale * (v.y / depth + c.pitch.tan())) as f32,
            );
            return Some((rect.center() + egui::emath::Rot2::from_angle(c.roll as f32) * offset, scale / depth));
        }
        let depth = c.distance - d.dot(back);
        if !depth.is_finite() || depth <= (c.distance / 10000.).max(0.2) || depth > c.far_depth() {
            return None;
        }
        let scale = rect.height() as f64 / (2. * c.tan_half_fov() * depth);
        Some((
            egui::pos2(
                rect.center().x + (d.dot(right) * scale) as f32,
                rect.center().y - (d.dot(up) * scale) as f32,
            ),
            scale,
        ))
    }
    /// 地理的な境界を球面と透視投影に沿う短い線分へ分ける。
    pub fn boundary_segments(&self, rect: egui::Rect, edge: [[f64; 2]; 2]) -> Vec<[egui::Pos2; 2]> {
        fn split(
            projection: &Projection,
            rect: egui::Rect,
            [a, b]: [[f64; 2]; 2],
            depth: u32,
            output: &mut Vec<[egui::Pos2; 2]>,
        ) {
            let middle = [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5];
            let samples = [a, middle, b].map(|p| projection.screen(rect, p, 0.));
            let span = (a[0] - b[0]).abs().max((a[1] - b[1]).abs());
            if let [Some(start), Some(mid), Some(end)] = samples {
                // 中点の位置だけでなく、長い地理的な辺も先に分ける。
                let delta = end - start;
                let t = if delta.length_sq() > 0. {
                    ((mid - start).dot(delta) / delta.length_sq()).clamp(0., 1.)
                } else {
                    0.
                };
                let error = mid.distance(start + delta * t);
                if depth >= 20 || (span <= 1. / 128. && error <= 0.25) {
                    output.push([start, end]);
                    return;
                }
            } else {
                if depth >= 20 {
                    return;
                }
                if samples.iter().all(Option::is_none) && span <= 1. / 128. {
                    if projection.camera.globe {
                        let camera = &projection.camera;
                        let eye = camera.back() * camera.distance + glam::DVec3::Y * camera.height;
                        let hidden = [a, middle, b].into_iter().all(|world| {
                            let point = globe::local(
                                camera.center,
                                world.map(|v| v * shared_data::WORLD),
                                0.,
                            );
                            (point + glam::DVec3::Y * globe::RADIUS).dot(eye - point) < 0.
                        });
                        if hidden {
                            return;
                        }
                    }
                    let bounds = [
                        a[0].min(b[0]),
                        a[1].min(b[1]),
                        a[0].max(b[0]),
                        a[1].max(b[1]),
                    ];
                    if !projection.tile_visible(bounds) {
                        return;
                    }
                }
            }
            split(projection, rect, [a, middle], depth + 1, output);
            split(projection, rect, [middle, b], depth + 1, output);
        }
        let mut output = Vec::new();
        split(self, rect, edge, 0, &mut output);
        output
    }

    /// 詳細画像は、供給元の最大画素密度より狭い領域へ縮めない。
    pub fn near_material_bounds(&self, minimum_span: f64) -> [f64; 4] {
        let c = &self.camera;
        let half = (c.distance / c.scale()).max(minimum_span * shared_data::WORLD / 2.);
        [
            c.center[0] - half,
            c.center[1] - half,
            c.center[0] + half,
            c.center[1] + half,
        ]
        .map(|v| v / shared_data::WORLD)
    }
    /// 注視平面だけでなく、描画時の地形標高範囲への透視投影を含める。
    pub fn material_bounds(&self, rect: egui::Rect) -> [f64; 4] {
        let c = &self.camera;
        let back = c.back();
        let right = c.right();
        let up = back.cross(right);
        let f = 2. * c.tan_half_fov() / rect.height() as f64;
        let mut bounds = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for height in [-500., c.height, 4500.] {
            let limit = 8. * (c.distance + (height - c.height).abs());
            for row in 0..=8 {
                for col in 0..=8 {
                    let x = rect.width() as f64 * (col as f64 / 8. - 0.5);
                    let y = rect.height() as f64 * (row as f64 / 8. - 0.5);
                    let ray = if c.cylindrical {
                        self.cylinder_ray(x * f, y * f)
                    } else { right * (x * f) - up * (y * f) - back };
                    if c.globe {
                        let origin = back * c.distance + glam::DVec3::Y * c.height;
                        // 視点を内包する高い標高球面の、地球の裏側の交点は視野に含めない。
                        if (origin + glam::DVec3::Y * globe::RADIUS).length()
                            <= globe::RADIUS + height
                        {
                            continue;
                        }
                        if let Some(p) = globe::intersect(
                            back * c.distance + glam::DVec3::Y * c.height,
                            ray,
                            height,
                        ) {
                            let mut world = globe::world(c.center, p);
                            // 範囲計算中は注視点から連続した経度に保ち、取得するときに分割する。
                            world[0] = c.center[0]
                                + (world[0] - c.center[0] + shared_data::WORLD / 2.)
                                    .rem_euclid(shared_data::WORLD)
                                - shared_data::WORLD / 2.;
                            for axis in 0..2 {
                                bounds[axis] = bounds[axis].min(world[axis]);
                                bounds[axis + 2] = bounds[axis + 2].max(world[axis]);
                            }
                        }
                        continue;
                    }
                    if ray.y.abs() < 1e-9 {
                        continue;
                    }
                    let t = (height - c.height - back.y * c.distance) / ray.y;
                    if t < 0. {
                        continue;
                    }
                    let local = back * c.distance + ray * t.min(limit);
                    let world = [
                        c.center[0] + local.x / c.scale(),
                        c.center[1] + local.z / c.scale(),
                    ];
                    for axis in 0..2 {
                        bounds[axis] = bounds[axis].min(world[axis]);
                        bounds[axis + 2] = bounds[axis + 2].max(world[axis]);
                    }
                }
            }
        }
        for axis in 0..2 {
            let pad = (bounds[axis + 2] - bounds[axis]) * 0.08;
            bounds[axis] -= pad;
            bounds[axis + 2] += pad;
        }
        bounds.map(|v| v / shared_data::WORLD)
    }
    pub fn world_at(&self, rect: egui::Rect, p: egui::Pos2) -> Option<[f64; 2]> {
        self.world_at_height(rect, p, self.camera.height)
    }
    pub fn points_at_sky(&self, rect: egui::Rect, p: egui::Pos2) -> bool {
        if self.camera.globe {
            // 水平より下を向く視線でも、地球の縁をかすめて外れることがある。
            return self.world_at_height(rect, p, 0.).is_none();
        }
        if self.camera.cylindrical {
            let f = 2. * self.camera.tan_half_fov() / rect.height() as f64;
            let q = p - rect.center();
            return self.cylinder_ray(q.x as f64 * f, q.y as f64 * f).y > 0.;
        }
        let (sin_pitch, cos_pitch) = self.camera.pitch.sin_cos();
        let vertical = f64::from(rect.center().y - p.y) * 2. * self.camera.tan_half_fov()
            / f64::from(rect.height());
        cos_pitch * vertical > sin_pitch
    }
    /// 指定標高の平面・球面と視線の交点。掴んだ地形の高さをドラッグ中に維持する。
    pub fn world_at_height(
        &self,
        rect: egui::Rect,
        p: egui::Pos2,
        height: f64,
    ) -> Option<[f64; 2]> {
        if !height.is_finite() {
            return None;
        }
        let c = &self.camera;
        let back = c.back();
        let right = c.right();
        let up = back.cross(right);
        let f = 2. * c.tan_half_fov() / rect.height() as f64;
        let x = (p.x - rect.center().x) as f64 * f;
        let y = (p.y - rect.center().y) as f64 * f;
        let ray = if c.cylindrical { self.cylinder_ray(x, y) } else { right * x - up * y - back };
        if c.globe {
            let origin = back * c.distance + glam::DVec3::Y * c.height;
            let p = globe::intersect(origin, ray, height)?;
            return Some(globe::world(c.center, p).map(|v| v / shared_data::WORLD));
        }
        if ray.y >= -1e-9 {
            return None;
        }
        let local = back * c.distance + ray * ((height - c.height - back.y * c.distance) / ray.y);
        Some([
            c.center[0] / shared_data::WORLD + local.x / (c.scale() * shared_data::WORLD),
            c.center[1] / shared_data::WORLD + local.z / (c.scale() * shared_data::WORLD),
        ])
    }
}
fn projected_material_bands(
    c: &selection::Camera,
    rect: egui::Rect,
    minimum_span: f64,
    regions: [[f64; 4]; 3],
) -> Vec<([f64; 4], f64)> {
    let eye = c.eye();
    let center = [eye[0] / shared_data::WORLD, eye[1] / shared_data::WORLD];
    let scale = c.preparation_scale();
    // 景色モードの最遠景を可視矩形の幅で決めると、回転だけで地図LODが変わる。
    let observer_limit = c.far_depth() / (scale * shared_data::WORLD);
    let overview_span = if c.observer {
        2. * observer_limit
    } else {
        (regions[0][2] - regions[0][0]).max(regions[0][3] - regions[0][1])
    };
    let mut result = vec![(
        regions[0],
        (rect.width().max(rect.height()) as f64 / (256. * overview_span * 1.02)).log2(),
    )];
    let mut radius = (minimum_span / 2.).max(64. / (scale * shared_data::WORLD));
    let limit = (0..2)
        .flat_map(|axis| {
            [
                (regions[2][axis] - center[axis]).abs(),
                (regions[2][axis + 2] - center[axis]).abs(),
            ]
        })
        .fold(0., f64::max)
        .max(radius);
    let limit = if c.observer {
        // 遠景は広域画像で覆い、画角を狭めても近・中景だけを精細化する。
        const DETAIL_RADIUS_M: f64 = 64_000.;
        observer_limit.min(DETAIL_RADIUS_M / (scale * shared_data::WORLD))
    } else {
        limit
    };
    radius = radius.min(limit);
    for _ in 0..20 {
        let bounds = [
            center[0] - radius,
            center[1] - radius,
            center[0] + radius,
            center[1] + radius,
        ];
        // 内側の境界（半径の半分）を基準に、横方向の2画素に必要な密度を確保する。
        let horizontal = radius * shared_data::WORLD * scale / 2.;
        let vertical = eye[2] - eye[2].clamp(-500., 4500.);
        let distance = horizontal.hypot(vertical).max(1.);
        let zoom = (shared_data::WORLD * scale * rect.height() as f64
            / (1024. * c.tan_half_fov() * distance))
            .log2();
        result.push((bounds, zoom));
        if radius >= limit {
            break;
        }
        radius *= 2.;
        if c.observer {
            radius = radius.min(limit);
        }
    }
    result
}
fn wire_control(ui: &mut egui::Ui, wire: &mut u32) {
    let labels = ["なし", "描画網", "描画網のみ", "制御点TIN", "制御点TINのみ"];
    // 親メニューと同じ階層管理を使い、選択前に親だけ閉じることを防ぐ。
    ui.menu_button(labels[*wire as usize], |ui| {
        for (i, label) in labels.iter().enumerate() {
            if ui.selectable_value(wire, i as u32, *label).clicked() {
                ui.close_menu();
            }
        }
    })
    .response
    .on_hover_text("ワイヤーフレーム表示");
}

#[derive(Clone, Copy, PartialEq)]
pub struct DisplaySettings {
    maximum: Option<u32>,
    quality: f64,
    slope: Option<f32>,
    shade: f32,
    foot_radius: u32,
    foot_depth: u32,
    gpu_culling: bool,
    gpu_planning: bool,
    join: bool,
    animate: bool,
    borders: bool,
    colors: bool,
    wire: u32,
}

impl Default for DisplaySettings {
    fn default() -> Self {
        let camera = selection::Camera::default();
        Self {
            maximum: None,
            quality: camera.lod_quality,
            slope: None,
            shade: 1.,
            foot_radius: camera.foot_lowering_radius_m,
            foot_depth: camera.foot_lowering_depth_m,
            gpu_culling: false,
            gpu_planning: false,
            join: true,
            animate: true,
            borders: false,
            colors: false,
            wire: 0,
        }
    }
}

impl DisplaySettings {
    pub fn controls(&mut self, ui: &mut egui::Ui, terrain: Option<&TerrainView>) {
        let (min, max) = terrain.and_then(TerrainView::level_limits).unwrap_or((4, 13));
        let mut maximum = self.maximum.unwrap_or(max).clamp(min, max);
        ui.strong("自動LOD");
        if ui
            .add(egui::Slider::new(&mut maximum, min..=max).prefix("z").text("レベル上限"))
            .changed()
        {
            self.maximum = Some(maximum);
        }
        ui.add(egui::Slider::new(&mut self.quality, 0.5..=4.).text("精細度"));
        ui.separator();
        let mut slope = self.slope.unwrap_or_else(|| terrain.map_or(0.25, |t| t.app.default_slope));
        if ui.add(egui::Slider::new(&mut slope, 0.0..=1.).text("傾き調整")).changed() {
            self.slope = Some(slope);
        }
        ui.add(egui::Slider::new(&mut self.shade, 0.0..=3.).text("地形の陰影の強さ"));
        ui.add(
            egui::Slider::new(&mut self.foot_radius, 0..=selection::MAX_FOOT_LOWERING_RADIUS_M)
                .suffix(" m")
                .text("足元を下げる半径"),
        )
        .on_hover_text("景色モードに適用します。半径の 2 倍の距離で元の地形につなぎます。0 m で無効にします。");
        ui.add_enabled(
            self.foot_radius > 0,
            egui::Slider::new(&mut self.foot_depth, 1..=selection::MAX_FOOT_LOWERING_DEPTH_M)
                .suffix(" m")
                .text("足元を下げる深さ"),
        )
        .on_hover_text("カメラより何 m 低くするかを指定します。半径の縁で測った周囲の標高を目安にし、足元は視点より下に保ちます。");
        ui.add_enabled_ui(!self.gpu_planning, |ui| {
            ui.checkbox(&mut self.gpu_culling, "GPUカリング＋間接描画（試験）");
        });
        ui.checkbox(&mut self.gpu_planning, "GPUで可視判定・分割計画（試験）");
        if let Some(terrain) = terrain {
            let (pending, error) = terrain.app.renderer.planning_status();
            if self.gpu_planning && pending {
                ui.small("GPU分割計画を準備中");
            }
            if let Some(error) = error {
                ui.colored_label(egui::Color32::RED, error);
            }
        }
        ui.checkbox(&mut self.join, "境界接合");
        ui.checkbox(&mut self.animate, "レベル切り替えをアニメーション");
        ui.checkbox(&mut self.borders, "タイル境界");
        ui.checkbox(&mut self.colors, "タイルをレベル別に色分け");
        wire_control(ui, &mut self.wire);
        if let Some(terrain) = terrain {
            ui.small(&terrain.app.status);
        }
    }
}

/// 地点の座標は正規化メルカトル、標高と寸法は m。
#[derive(Clone, Copy, Debug)]
pub struct Landmark {
    pub world: [f64; 2],
    pub ground: f64,
    pub height: f64,
    pub base_diameter: f64,
    pub top_diameter: f64,
}

impl Landmark {
    pub fn summit(&self) -> f64 {
        self.ground + self.height
    }
}

/// 通常ビューワーへ埋め込む3D地形表示。
pub struct TerrainView {
    label: String,
    app: App,
    automatic_maximum: Option<u32>,
}
impl TerrainView {
    pub fn flat(ctx: &egui::Context, state: &eframe::egui_wgpu::RenderState) -> Result<Self> {
        let mut app = App::new(ctx, state.clone(), PathBuf::new(), None, "national", None);
        app.shown = vec![app.renderer.upload(&Packet::flat()?, 1)?];
        app.camera.height = 0.;
        app.camera.globe = true;
        app.camera.auto = false;
        app.resolution = 0;
        app.loading = false;
        app.queued = false;
        app.settled = true;
        app.scene_pending = false;
        app.camera.mesh_pixels =
            refinement_spacing(Duration::from_millis(1200), ctx.pixels_per_point());
        Ok(Self {
            label: String::new(),
            app,
            automatic_maximum: None,
        })
    }
    pub fn new(
        ctx: &egui::Context,
        state: &eframe::egui_wgpu::RenderState,
        path: PathBuf,
    ) -> Result<Self> {
        let label = if terrain_shards::recognizes(&path) {
            let (index, parts) = terrain_shards::Index::open(&path)?;
            let conn = yamamuki_data_sqlite::open(&parts[0].path)?;
            index.dataset(&conn)?.title
        } else if yamamuki_terrain::dem_cache::is_source(&path)? {
            dem_preview::TITLE.to_owned()
        } else {
            yamamuki_data_sqlite::open(&path)
                .and_then(|conn| yamamuki_data_sqlite::datasets(&conn))?
                .into_iter()
                .find(|d| d.kind == "terrain")
                .map(|d| d.title)
                .unwrap_or_else(|| {
                    path.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                })
        };
        let mut app = App::new(ctx, state.clone(), path, None, "national", None);
        app.camera.globe = true;
        Ok(Self {
            label,
            app,
            automatic_maximum: None,
        })
    }
    /// GPUへ最初の地形メッシュを描画したか。ファイルのメタデータ取得とは区別する。
    pub fn has_drawn_terrain(&self) -> bool {
        !self.app.path.is_empty() && self.app.renderer.has_drawn_mesh()
    }
    pub fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        hit_test::poll(
            &self.app.renderer.hit_state,
            &self.app.renderer.state.device,
            ctx,
        );
        eframe::App::update(&mut self.app, ctx, frame);
    }
    pub fn hit_test(
        &self,
        ctx: &egui::Context,
        rect: egui::Rect,
        position: egui::Pos2,
    ) -> mpsc::Receiver<Result<Option<Hit>>> {
        hit_test::request(
            &self.app.renderer.hit_state,
            ctx,
            [
                (position.x - rect.left()) / rect.width(),
                (position.y - rect.top()) / rect.height(),
            ],
        )
    }
    // show の後で、そのフレームの地形を写真と比較するための描画先を返す。
    pub fn rendered_texture(&self) -> egui::TextureId {
        self.app.renderer.texture
    }

    pub fn show(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame, rect: egui::Rect) {
        self.app.photo_crop = None;
        self.app.embedded_rect = Some(rect);
        self.update(ui.ctx(), frame);
    }
    pub fn show_on_photo(
        &mut self,
        ui: &mut egui::Ui,
        frame: &mut eframe::Frame,
        image: egui::Rect,
        clip: egui::Rect,
    ) {
        if !clip.is_positive() || !image.is_positive() {
            return;
        }
        let origin = (clip.min - image.min) / image.size();
        let size = clip.size() / image.size();
        self.app.photo_crop = Some([origin.x, origin.y, size.x, size.y]);
        self.app.embedded_rect = Some(clip);
        self.update(ui.ctx(), frame);
    }

    pub fn set_map_camera(
        &mut self,
        center: [f64; 2],
        zoom: f64,
        yaw: f64,
        tilt: f64,
        rect: egui::Rect,
    ) {
        if self.app.camera.set_map_view(
            center,
            zoom,
            yaw,
            tilt,
            [rect.width() as f64, rect.height() as f64],
        ) {
            if !self.app.path.is_empty() {
                self.app.restore_remembered_scene();
                self.app.queued = true;
                self.app.settled = false;
            }
            self.app.last_interaction = Instant::now();
        }
    }
    pub fn elevation_revision(&self, world: [f64; 2]) -> Option<(u32, i32, i32, u32)> {
        let p = world.map(|v| v * shared_data::WORLD);
        self.app
            .shown
            .iter()
            .chain(&self.app.local_background)
            .chain(&self.app.roots)
            .filter(|tile| {
                let b = shared_data::bounds(tile.key);
                p[0] >= b[0] && p[0] < b[2] && p[1] >= b[1] && p[1] < b[3]
            })
            .map(|tile| tile.key)
            .max_by_key(|key| key.0)
            .or_else(|| {
                self.app
                    .catalog
                    .keys()
                    .filter(|key| {
                        let b = shared_data::bounds(**key);
                        p[0] >= b[0] && p[0] < b[2] && p[1] >= b[1] && p[1] < b[3]
                    })
                    .max_by_key(|key| key.0)
                    .copied()
            })
            .map(|key| (key.0, key.1, key.2, self.app.settings[0].to_bits()))
    }
    pub fn request_elevation(
        &self,
        ctx: &egui::Context,
        world: [f64; 2],
    ) -> mpsc::Receiver<Result<f64>> {
        let (send, receive) = mpsc::channel();
        let path = PathBuf::from(&self.app.path);
        let amount = f64::from(self.app.settings[0]);
        let ctx = ctx.clone();
        let key = self.elevation_revision(world).map(|(z, x, y, _)| (z, x, y));
        let packet = key.and_then(|key| self.app.packets.get(&key).cloned());
        std::thread::spawn(move || {
            let result = (|| -> Result<f64> {
                let meters = world.map(|v| v * shared_data::WORLD);
                let packet = if let Some(packet) = packet {
                    packet
                } else {
                    let mut db = Database::open(&path)?;
                    let key = key.or_else(|| {
                        db.catalog
                            .keys()
                            .filter(|key| {
                                let b = shared_data::bounds(**key);
                                meters[0] >= b[0]
                                    && meters[0] < b[2]
                                    && meters[1] >= b[1]
                                    && meters[1] < b[3]
                            })
                            .max_by_key(|key| key.0)
                            .copied()
                    });
                    let Some(key) = key else {
                        return Ok(0.);
                    };
                    db.packet(key)?
                };
                packet.elevation_at(meters, amount)
            })();
            let _ = send.send(result);
            ctx.request_repaint();
        });
        receive
    }
    pub fn set_tracks(&mut self, tracks: Vec<TrackLayer>) {
        self.app.renderer.tracks = tracks;
    }

    pub fn set_point_shapes(&mut self, shapes: Vec<ShapeLayer>) {
        self.app.renderer.point_shapes = shapes;
    }

    pub fn set_landmarks(&mut self, landmarks: Vec<Landmark>, focus: Option<usize>) {
        self.app.renderer.landmarks = landmarks;
        self.app.renderer.focused_landmark = focus;
    }

    pub fn point_projection(
        &self,
        ctx: &egui::Context,
        points: &[[f64; 3]],
    ) -> Option<Vec<[f32; 4]>> {
        let queries: Vec<_> = points.iter().map(|p| [p[0], p[1], 0., 0.]).collect();
        self.marker_projection(ctx, &queries)
    }

    /// XY、標高、種別。0 は地形に載せ、1 は指定標高を使う。
    /// 湖面の標高には岸の誤差を許容する 3、注目中の湖面には 4 を使う。
    /// 注目地点は地形なら -1、指定標高なら 2 とし、隠れたときに結果の第 4 成分で -1 を返す。
    pub fn marker_projection(
        &self,
        ctx: &egui::Context,
        points: &[[f64; 4]],
    ) -> Option<Vec<[f32; 4]>> {
        self.marker_projection_with_candidates(ctx, points, points.len())
    }

    /// 代表点の後ろに湖面・堤頂の候補を並べる。候補だけ変わった場合は
    /// 新しい判定が届くまで代表点だけを返すことがある。
    pub fn marker_projection_with_candidates(
        &self,
        ctx: &egui::Context,
        points: &[[f64; 4]],
        base_count: usize,
    ) -> Option<Vec<[f32; 4]>> {
        use std::hash::{Hash, Hasher};
        let c = &self.app.camera;
        if points.is_empty() {
            return Some(Vec::new());
        }
        if self.app.shown.is_empty()
            && self.app.local_background.is_empty()
            && self.app.roots.is_empty()
        {
            let rect = egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(c.viewport[0] as f32, c.viewport[1] as f32),
            );
            let projection = self.projection();
            return Some(
                points
                    .iter()
                    .map(|p| {
                        let height = if p[3] > 0. { p[2] } else { 2. };
                        projection
                            .screen(rect, [p[0], p[1]], height)
                            .map_or([0.; 4], |v| {
                                [
                                    v.x / rect.width(),
                                    v.y / rect.height(),
                                    height as f32,
                                    if rect.contains(v) { 1. } else { 0. },
                                ]
                            })
                    })
                    .collect(),
            );
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        ctx.pixels_per_point().to_bits().hash(&mut hash);
        // 移動だけでも山頂の遮蔽を調べる画面領域は変わる。
        self.app.photo_crop.map(|crop| crop.map(f32::to_bits)).hash(&mut hash);
        for x in [
            c.center[0],
            c.center[1],
            c.height,
            c.distance,
            c.yaw,
            c.pitch,
            c.roll,
            f64::from(c.cylindrical),
            c.fov_y,
            c.viewport[0],
            c.viewport[1],
        ] {
            x.to_bits().hash(&mut hash);
        }
        self.app.settings[0].to_bits().hash(&mut hash);
        self.app.join.hash(&mut hash);
        for tile in self
            .app
            .shown
            .iter()
            .chain(&self.app.local_background)
            .chain(&self.app.roots)
        {
            (Arc::as_ptr(tile) as usize).hash(&mut hash);
        }
        if self.app.transition.elapsed() < self.app.transition_duration {
            (self.app.transition.elapsed().as_millis() / 100).hash(&mut hash);
        }
        point_visibility::query(
            &self.app.renderer.state.device,
            ctx,
            &self.app.renderer.point_state,
            c,
            hash.finish(),
            points,
            base_count,
        )
    }
    pub fn camera_height(&self) -> f64 {
        self.app.camera.height
    }
    pub fn restore_camera_height(&mut self, height: f64) {
        self.app.camera.height = height;
    }
    pub fn set_observer_camera(
        &mut self,
        world: [f64; 2],
        height: f64,
        yaw: f64,
        pitch: f64,
        fov: f64,
        rect: egui::Rect,
    ) -> f64 {
        self.set_rolled_observer_camera(world, height, yaw, pitch, fov, 0., false, rect)
    }

    pub fn set_rolled_observer_camera(
        &mut self,
        world: [f64; 2],
        height: f64,
        yaw: f64,
        pitch: f64,
        fov: f64,
        roll: f64,
        cylindrical: bool,
        rect: egui::Rect,
    ) -> f64 {
        let before = self.app.camera.clone();
        self.app.camera.roll = roll;
        self.app.camera.cylindrical = cylindrical;
        if self.app.camera.set_observer(
            world.map(|v| v * shared_data::WORLD),
            height,
            yaw,
            pitch,
            fov,
            [rect.width() as f64, rect.height() as f64],
        ) || before.roll != roll || before.cylindrical != cylindrical {
            *self.app.live_camera.lock().unwrap() = Some(self.app.camera.clone());
            // 方角だけなら全方位の準備を中断せず、描画方向と未取得分の優先順位を変える。
            if !self.app.path.is_empty() && !before.same_preparation(&self.app.camera) {
                let after = &self.app.camera;
                let height_only = before.observer
                    && before.center == after.center
                    && before.height != after.height
                    && before.yaw == after.yaw
                    && before.pitch == after.pitch
                    && before.fov_y == after.fov_y
                    && before.viewport == after.viewport;
                // 高さの微調整で、以前の画角で作った地形に戻すと稜線が揺れる。
                if !height_only {
                    self.app.restore_remembered_scene();
                }
                self.app.queued = true;
                self.app.scene_pending = true;
                self.app.settled = false;
                self.app.last_interaction = Instant::now();
            }
        }
        let c = &self.app.camera;
        (shared_data::WORLD * c.scale() * c.viewport[1]
            / (256. * 2. * c.tan_half_fov() * c.distance))
            .log2()
    }
    pub fn label(&self) -> &str {
        &self.label
    }
    /// 主表示の実際の描画レベル。全国の常駐背景だけでは低レベル表示と判定しない。
    pub fn displayed_levels(&self) -> Vec<u32> {
        let previous = self
            .app
            .previous
            .iter()
            .take(self.app.previous_primary)
            .filter(|_| self.app.transition.elapsed() < self.app.transition_duration);
        let levels = self
            .app
            .shown
            .iter()
            .chain(previous)
            .filter(|tile| {
                self.app
                    .camera
                    .visible_depth([
                        tile.origin[0],
                        tile.origin[1],
                        tile.origin[0] + tile.side,
                        tile.origin[1] + tile.side,
                    ])
                    .is_some()
            })
            .map(|tile| tile.key.0)
            .collect::<std::collections::BTreeSet<_>>();
        levels.into_iter().collect()
    }
    pub fn level_label(&self) -> String {
        let levels = self.displayed_levels();
        if levels.is_empty() && self.app.frozen_morph.is_some() {
            return "固定表示".into();
        }
        let level = match (levels.first(), levels.last()) {
            (Some(first), Some(last)) if first != last => format!("z{first}〜z{last}"),
            (Some(z), _) => format!("z{z}"),
            _ => "読込中".into(),
        };
        if self.app.camera.auto {
            format!("自動 {level}")
        } else {
            level
        }
    }
    fn select_level(&mut self, level: Option<u32>) {
        match level {
            Some(z) => {
                if self.app.camera.auto {
                    self.automatic_maximum = Some(self.app.camera.maximum);
                }
                self.app.camera.auto = false;
                self.app.camera.maximum = z;
            }
            None => {
                if !self.app.camera.auto {
                    self.app.camera.maximum = self.automatic_maximum.take().unwrap_or_else(|| {
                        self.app.catalog.keys().map(|k| k.0).max().unwrap_or(13)
                    });
                }
                self.app.camera.auto = true;
            }
        }
        self.app.queued = true;
        self.app.settled = false;
        self.app.last_interaction = Instant::now();
    }
    pub fn loading_progress(&self) -> String {
        let a = &self.app;
        if a.frozen_morph.is_some() {
            return "地形 固定表示".into();
        }
        let counts = a.selected_version.map(|_| {
            terrain_load_counts(
                &a.wanted,
                |key| a.packets.contains_key(&key),
                a.shown.iter().map(|tile| tile.key),
            )
        });
        let stage = if a.load_failed {
            "読み込み失敗"
        } else if a.catalog.is_empty() {
            "データ準備中"
        } else if a.queued || a.selected_version != Some(a.version) {
            "LOD 選択中"
        } else if let Some((read, shown, total)) = counts {
            if a.loading && read < total {
                "タイル読込中"
            } else if a.scene_pending && shown < total {
                "描画準備中"
            } else if a.scene_pending || a.refinement_pending.is_some() {
                "精細化中"
            } else if shown == 0 {
                "表示なし"
            } else {
                "表示中"
            }
        } else {
            "LOD 選択中"
        };
        if !a.load_failed
            && let Some((read, shown, total)) = counts.filter(|&(_, _, total)| total > 0)
        {
            format!("地形 {stage} / 読込 {read}/{total} / 表示 {shown}/{total}")
        } else {
            format!("地形 {stage}")
        }
    }

    pub fn layer_lod(&mut self, ui: &mut egui::Ui) {
        let before = (!self.app.camera.auto).then_some(self.app.camera.maximum);
        let mut selected = before;
        let label = if self.app.camera.auto {
            self.level_label()
        } else {
            format!("z{}", self.app.camera.maximum)
        };
        let levels = self
            .app
            .catalog
            .keys()
            .map(|k| k.0)
            .collect::<std::collections::BTreeSet<_>>();
        egui::ComboBox::from_id_salt("terrain-layer-lod")
            .width(ui.available_width())
            .truncate()
            .selected_text(label)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut selected, None, "自動");
                for z in levels {
                    ui.selectable_value(&mut selected, Some(z), format!("z{z}"));
                }
            })
            .response
            .on_hover_text(format!("現在の主表示: {}", self.level_label()));
        if selected != before {
            self.select_level(selected);
        }
    }
    fn level_limits(&self) -> Option<(u32, u32)> {
        self.app.catalog_maximum.map(|max| (self.app.base_level, max))
    }

    pub fn apply_display_settings(&mut self, settings: &DisplaySettings) {
        let maximum = self
            .level_limits()
            .map(|(min, max)| settings.maximum.unwrap_or(max).clamp(min, max));
        let camera = &mut self.app.camera;
        let lod_changed = camera.lod_quality != settings.quality
            || (camera.auto && maximum.is_some_and(|value| camera.maximum != value));
        if camera.auto {
            if let Some(maximum) = maximum {
                camera.maximum = maximum;
            }
        } else {
            self.automatic_maximum = maximum;
        }
        camera.lod_quality = settings.quality;
        camera.gpu_culling = settings.gpu_culling;
        camera.gpu_planning = settings.gpu_planning;
        camera.foot_lowering_radius_m = settings.foot_radius;
        camera.foot_lowering_depth_m = settings.foot_depth;
        self.app.settings[0] = settings.slope.unwrap_or(self.app.default_slope);
        self.app.settings[1] = settings.shade;
        self.app.join = settings.join;
        self.app.animate = settings.animate;
        self.app.borders = settings.borders;
        self.app.colors = settings.colors;
        self.app.wire = settings.wire;
        if lod_changed && camera.auto {
            self.app.queued = true;
            self.app.settled = false;
            self.app.last_interaction = Instant::now();
        }
    }

    pub fn set_haze_strength(&mut self, strength: f64) {
        self.app.camera.haze_strength = if strength.is_finite() {
            strength.clamp(0., 2.)
        } else {
            1.
        };
    }
    pub fn interpolation_pending(&self) -> bool {
        self.app.renderer.interpolation_pending()
    }
    pub fn interpolation_error(&self) -> Option<String> {
        self.app.renderer.interpolation_error()
    }
    pub fn level_colors(&self) -> bool {
        self.app.colors
    }
    pub fn set_surface_grid(&mut self, enabled: bool, spacing_m: u32, reference_y: Option<f64>) {
        self.app.camera.surface_grid = enabled;
        self.app.camera.surface_grid_spacing_m = spacing_m;
        self.app.camera.surface_grid_reference_y = reference_y.map(|y| y * shared_data::WORLD);
    }
    /// 俯瞰・景色とも、一枚の広域範囲で中景全体のLODを落とさない。
    /// 距離が2倍になるごとに、投影画素密度に対応する一段粗い画像へ移る。
    pub fn projected_material_regions(
        &self,
        rect: egui::Rect,
        minimum_span: f64,
    ) -> Vec<([f64; 4], f64)> {
        let regions = self.material_regions(rect, minimum_span);
        if !self.app.camera.observer && self.app.camera.pitch >= std::f64::consts::FRAC_PI_3 {
            let c = &self.app.camera;
            let zoom = (shared_data::WORLD * c.scale() * f64::from(rect.height())
                / (512. * c.tan_half_fov() * c.distance))
                .log2();
            // 平面球面の俯瞰では背景と近景の取得範囲が同じになる。
            // 透明マスクを二重に重ねると、粗い水域が詳細画像の透明部へ残る。
            if self.app.path.is_empty() {
                return vec![(regions[2], zoom)];
            }
            // 視野全体は同じLODにするが、視野外の常駐背景まで詳細画像で埋めない。
            let overview = (f64::from(rect.width().max(rect.height()))
                / (256.
                    * (regions[0][2] - regions[0][0]).max(regions[0][3] - regions[0][1])
                    * 1.02))
                .log2()
                .min(zoom);
            return vec![(regions[0], overview), (regions[2], zoom)];
        }
        projected_material_bands(&self.app.camera, rect, minimum_span, regions)
    }

    pub fn material_regions(&self, rect: egui::Rect, minimum_span: f64) -> [[f64; 4]; 3] {
        let camera = &self.app.camera;
        let near = self
            .projection()
            .near_material_bounds(minimum_span)
            .map(|v| v * shared_data::WORLD);
        let mut far = near;
        // 読込・切替中の粗タイルも必ず材質で覆う。
        for tile in self
            .app
            .roots
            .iter()
            .chain(&self.app.shown)
            .chain(&self.app.previous)
        {
            // 標高0mの一枚の平面は全世界を覆うが、全世界分の画像は要求しない。
            let b = shared_data::bounds(tile.key);
            if !self.app.path.is_empty() && camera.visible_depth(b).is_some() {
                for axis in 0..2 {
                    far[axis] = far[axis].min(b[axis]);
                    far[axis + 2] = far[axis + 2].max(b[axis + 2]);
                }
            }
        }
        let mut mid = self
            .projection()
            .material_bounds(rect)
            .map(|v| v * shared_data::WORLD);
        for axis in 0..2 {
            mid[axis] = mid[axis].min(near[axis]);
            mid[axis + 2] = mid[axis + 2].max(near[axis + 2]);
            far[axis] = far[axis].min(mid[axis]);
            far[axis + 2] = far[axis + 2].max(mid[axis + 2]);
        }
        [far, near, mid].map(|b| b.map(|v| v / shared_data::WORLD))
    }
    pub fn material_parts(&self, area: [f64; 4]) -> Vec<[f64; 4]> {
        if self.app.camera.globe {
            globe::texture_parts(area)
        } else {
            vec![area]
        }
    }
    pub fn set_direct_materials(&mut self, commands: Vec<direct_material::Quad>) {
        self.app.renderer.direct = Some(commands);
        self.app.renderer.clear_landcover();
    }
    pub fn set_materials(&mut self, views: [Option<(eframe::wgpu::TextureView, [f64; 4])>; 3]) {
        self.app.renderer.direct = None;
        self.app.landcover = None;
        self.app.landcover_visible = views.iter().any(Option::is_some);
        if self.app.landcover_visible {
            self.app.renderer.set_external_materials(views);
        } else {
            self.app.renderer.clear_landcover();
        }
    }
    pub fn projection(&self) -> Projection {
        Projection {
            camera: self.app.camera.clone(),
        }
    }
    pub fn capture(&mut self, output: PathBuf) {
        self.app.smoke = Some(output);
        self.app.region("fuji");
        if let Some(height) = std::env::var("YAMAMUKI_TERRAIN_CHECK_HEIGHT")
            .ok()
            .and_then(|v| v.parse::<f64>().ok())
        {
            self.app.camera.height = height;
        }
    }
    pub fn open_surface(&mut self, ctx: &egui::Context, path: PathBuf) {
        self.app.landcover_path = path.to_string_lossy().into_owned();
        self.app.landcover_visible = true;
        self.app.open_landcover(ctx);
    }
}
/// SQLiteの内容で判別する。未知の地形版は別種類として読み替えない。
pub fn is_terrain(path: &std::path::Path) -> Result<bool> {
    if terrain_shards::recognizes(path) || yamamuki_terrain::dem_cache::is_source(path)? {
        return Ok(true);
    }

    let conn = yamamuki_data_sqlite::open(path)?;
    let sets = yamamuki_data_sqlite::datasets(&conn)?;
    if let Some(dataset) = sets.iter().find(|d| d.kind == "terrain") {
        anyhow::ensure!(
            dataset.format_version == yamamuki_terrain::sqlite::FORMAT_VERSION,
            "未対応の地形形式です"
        );
        Ok(true)
    } else {
        Ok(false)
    }
}

pub fn launch(path: PathBuf, surface: Option<PathBuf>) -> Result<()> {
    launch_internal(path, surface, None, "national")
}
/// 実ウィンドウのGPU描画をPNGへ保存して終了する、手元の表示検査用入口。
pub fn render_check(path: PathBuf, output: PathBuf) -> Result<()> {
    launch_internal(path, None, Some(output), "fuji")
}
fn launch_internal(
    path: PathBuf,
    surface: Option<PathBuf>,
    smoke: Option<PathBuf>,
    region: &'static str,
) -> Result<()> {
    Database::open(&path)?;
    let surface = surface.or_else(|| {
        let conn = yamamuki_data_sqlite::open(&path).ok()?;
        yamamuki_data_sqlite::datasets(&conn)
            .ok()?
            .iter()
            .any(|dataset| dataset.kind == "surface")
            .then(|| path.clone())
    });
    let mut setup = eframe::egui_wgpu::WgpuSetupCreateNew::default();
    #[cfg(target_os = "windows")]
    {
        setup.instance_descriptor.backends = wgpu::Backends::DX12;
    }
    #[cfg(target_os = "macos")]
    {
        setup.instance_descriptor.backends = wgpu::Backends::METAL;
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        vsync: false,
        wgpu_options: eframe::egui_wgpu::WgpuConfiguration {
            present_mode: wgpu::PresentMode::AutoNoVsync,
            desired_maximum_frame_latency: Some(1),
            wgpu_setup: setup.into(),
            ..Default::default()
        },
        viewport: egui::ViewportBuilder::default().with_inner_size([1400., 950.]),
        ..Default::default()
    };
    eframe::run_native(
        "山むき・データビューワ — 地形",
        options,
        Box::new(move |cc| {
            install_fonts(&cc.egui_ctx);
            Ok(Box::new(App::new(
                &cc.egui_ctx,
                cc.wgpu_render_state.as_ref().expect("wgpu初期化").clone(),
                path,
                smoke,
                region,
                surface,
            )))
        }),
    )
    .map_err(|error| anyhow::anyhow!("{error}"))
}
#[cfg(test)]
mod notification_tests {
    use super::*;
    #[test]
    fn camera_idle_refines_in_stages_and_scales_for_dpi() {
        for ppp in [1., 1.5, 2.] {
            for (millis, pixels) in [
                (0, 3.),
                (399, 3.),
                (400, 1.5),
                (1199, 1.5),
                (1200, 0.75),
                (8000, 0.75),
            ] {
                assert_eq!(
                    refinement_spacing(Duration::from_millis(millis), ppp) * f64::from(ppp),
                    pixels
                );
            }
        }
    }
    #[test]
    #[ignore = "実データでズーム往復の計画を計測する"]
    fn benchmark_zoom_roundtrip_planning() -> Result<()> {
        let path = std::env::var("YAMAMUKI_TERRAIN_BENCH_DB")?;
        let db = Database::open(std::path::Path::new(&path))?;
        let mut camera = selection::Camera {
            height: 1800.,
            ..Default::default()
        };
        let center = selection::lonlat(138.7274, 35.3606).map(|v| v / shared_data::WORLD);
        for zoom in [8., 12., 16., 20., 24., 28., 24., 20., 16., 12., 8.] {
            camera.set_map_view(center, zoom, 0., 0.8, [1600., 1000.]);
            let start = Instant::now();
            let keys = selection::select(&db.catalog, &camera);
            let selected = start.elapsed();
            let mut fields = 0;
            let mut cells = 0u64;
            let coverage = shared_field::Coverage::new(&keys);
            for (key, background) in keys
                .iter()
                .map(|k| (*k, false))
                .chain(db.catalog.keys().filter(|k| k.0 == 6).map(|k| (*k, true)))
            {
                for field in shared_field::Field::visible(key, &camera, 64) {
                    if background && coverage.covers(key, field) {
                        continue;
                    }
                    let pixels = field.pixels(key, &camera).unwrap_or(0.);
                    let n = ((pixels / 3.).ceil().clamp(16., 512.) as u32).next_power_of_two();
                    fields += 1;
                    cells += u64::from(n + 1).pow(2);
                }
            }
            eprintln!(
                "z{zoom}: {}タイル / {fields}区画 / {cells}候補点 / 選択 {:.2} ms / 全計画 {:.2} ms",
                keys.len(),
                selected.as_secs_f64() * 1000.,
                start.elapsed().as_secs_f64() * 1000.
            );
        }
        Ok(())
    }
    #[test]
    fn cached_fine_packets_follow_catchup_and_final_lod_requests() -> Result<()> {
        let path = std::env::temp_dir().join(format!(
            "terrain-progressive-{}.sqlite3",
            std::process::id()
        ));
        let mut conn = yamamuki_data_sqlite::rusqlite::Connection::open(&path)?;
        yamamuki_data_sqlite::initialize(&conn)?;
        yamamuki_terrain::fixture::create(&mut conn)?;
        drop(conn);
        let db = Database::open(&path)?;
        let fine = *db.catalog.keys().find(|key| key.0 == 13).unwrap();
        let b = shared_data::bounds(fine);
        let camera = selection::Camera {
            center: [(b[0] + b[2]) / 2., (b[1] + b[3]) / 2.],
            distance: 100.,
            pitch: 1.56,
            maximum: 13,
            auto: true,
            viewport: [1200., 800.],
            level_errors_m: db.level_errors,
            ..Default::default()
        };
        assert_eq!(selection::select(&db.catalog, &camera), vec![fine]);
        let resident = db.catalog.keys().copied().collect::<HashSet<_>>();
        let (tx, requests) = mpsc::channel();
        let (messages, rx) = mpsc::channel();
        let source = path.clone();
        let handle = std::thread::spawn(move || {
            worker(source, requests, messages, egui::Context::default(), Default::default())
        });
        let mut displayed = Vec::new();
        for z in [6, 12, 13] {
            let version = u64::from(z);
            tx.send(Request {
                version,
                camera: camera.clone(),
                resident: resident.clone(),
                displayed: Some(displayed.clone()),
            })?;
            let mut stage = None;
            loop {
                match rx.recv_timeout(Duration::from_secs(10))? {
                    Message::Selected(v, keys, more) if v == version => {
                        assert!(keys.iter().all(|key| key.0 == z), "{keys:?}");
                        assert_eq!(more > 0, z < 13);
                        stage = Some(keys);
                    }
                    Message::Ready(v, ..) if v == version => break,
                    Message::Error(e) => anyhow::bail!("{e}"),
                    _ => {}
                }
            }
            displayed = stage.expect("段階選択が通知されない");
        }
        // 中間を飛ばす場合、UIが未保持の中間LODも先回りして準備しない。
        let root = *db.catalog.keys().find(|key| key.0 == 6).unwrap();
        let mut displayed = vec![root];
        let mut resident = HashSet::from([root]);
        for z in [12, 13] {
            let version = 100 + u64::from(z);
            tx.send(Request {
                version,
                camera: camera.clone(),
                resident: resident.clone(),
                displayed: Some(displayed.clone()),
            })?;
            let mut packets = 0;
            loop {
                match rx.recv_timeout(Duration::from_secs(10))? {
                    Message::Selected(v, keys, _) if v == version => {
                        assert!(keys.iter().all(|key| key.0 == z));
                        displayed = keys;
                    }
                    Message::Packet(v, packet, background) if v == version => {
                        assert!(!background);
                        assert_eq!(packet.key.0, z, "飛ばすLODを描画準備している");
                        resident.insert(packet.key);
                        packets += 1;
                    }
                    Message::Ready(v, ..) if v == version => break,
                    Message::Error(e) => anyhow::bail!("{e}"),
                    _ => {}
                }
            }
            assert!(packets > 0);
        }
        drop(tx);
        handle.join().unwrap();
        drop(db);
        std::fs::remove_file(path)?;
        Ok(())
    }
    #[test]
    fn decoded_children_do_not_change_the_requested_automatic_lod() -> Result<()> {
        use yamamuki_terrain::sqlite::{ENCODING, Tile, WORLD, point_hash};
        let path = std::env::temp_dir().join(format!(
            "terrain-cache-policy-{}-{}.sqlite3",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        let mut conn = yamamuki_data_sqlite::rusqlite::Connection::open(&path)?;
        yamamuki_data_sqlite::initialize(&conn)?;
        yamamuki_terrain::fixture::create(&mut conn)?;
        let dataset: i64 = conn.query_row(
            "SELECT rowid FROM datasets WHERE id='terrain-fixture'",
            [],
            |r| r.get(0),
        )?;
        let parent: Key = conn.query_row(
            "SELECT l.z,t.x,t.y FROM terrain_tiles t JOIN terrain_levels l USING(dataset_key,level_key) WHERE l.z=12 LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        let children = (0..2)
            .flat_map(|y| (0..2).map(move |x| (13, parent.1 * 2 + x, parent.2 * 2 + y)))
            .collect::<Vec<Key>>();
        for key in &children {
            let side = WORLD / 2f64.powi(key.0 as i32);
            let origin = [
                (key.1 as f64 * side * 16.).round() as i32,
                (key.2 as f64 * side * 16.).round() as i32,
            ];
            let n = (side * 16.).ceil() as i32;
            let local = vec![[0, 0, 0], [n, 0, 0], [n, n, 0], [0, n, 0]];
            let points = local
                .iter()
                .map(|p| [p[0] + origin[0], p[1] + origin[1], p[2]])
                .collect::<Vec<_>>();
            let tile = Tile {
                origin,
                count: local.len(),
                parents: vec![],
                hash: point_hash(&points),
                controls: yamamuki_terrain::natural_codec::independent(&local)?,
            };
            conn.execute(
                "INSERT OR REPLACE INTO terrain_tiles VALUES(?1,?2,?3,?4,?5,?6)",
                yamamuki_data_sqlite::rusqlite::params![
                    dataset,
                    key.0,
                    key.1,
                    key.2,
                    ENCODING,
                    tile.encode()?
                ],
            )?;
        }
        drop(conn);
        let db = Database::open(&path)?;
        let b = shared_data::bounds(parent);
        let mut camera = selection::Camera {
            center: [(b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5],
            distance: 9000.,
            pitch: 1.56,
            maximum: 13,
            auto: false,
            viewport: [1200., 800.],
            level_errors_m: db.level_errors,
            ..Default::default()
        };
        let (tx, requests) = mpsc::channel();
        let (messages, rx) = mpsc::channel();
        tx.send(Request {
            version: 1,
            camera: camera.clone(),
            resident: HashSet::new(),
            displayed: None,
        })?;
        let source = path.clone();
        let handle = std::thread::spawn(move || {
            worker(source, requests, messages, egui::Context::default(), Default::default())
        });
        let mut resident = HashSet::new();
        loop {
            match rx.recv_timeout(Duration::from_secs(5))? {
                Message::Packet(_, p, _) => {
                    resident.insert(p.key);
                }
                Message::Ready(1, ..) => break,
                Message::Error(e) => anyhow::bail!("{e}"),
                _ => {}
            }
        }
        assert!(
            children.iter().all(|c| resident.contains(c)),
            "4子タイルがすべて復号済みになっていない"
        );
        camera.auto = true;
        camera.distance = 40000.;
        let expected = selection::select(&db.catalog, &camera);
        assert!(
            expected.contains(&parent),
            "検査対象の親タイルが通常の自動LODに選ばれていない: {expected:?}"
        );
        tx.send(Request {
            version: 2,
            camera,
            resident,
            displayed: None,
        })?;
        loop {
            match rx.recv_timeout(Duration::from_secs(5))? {
                Message::Selected(2, keys, _) => {
                    assert_eq!(
                        keys, expected,
                        "復号済みの細かいデータがあるだけで目標LODを変更した"
                    );
                    break;
                }
                Message::Error(e) => anyhow::bail!("{e}"),
                _ => {}
            }
        }
        drop(tx);
        handle.join().unwrap();
        drop(db);
        std::fs::remove_file(path)?;
        Ok(())
    }
    #[test]
    fn latest_visible_tiles_arrive_before_background_roots() -> Result<()> {
        let path = std::env::temp_dir().join(format!(
            "terrain-worker-{}-{}.sqlite3",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        let mut conn = yamamuki_data_sqlite::rusqlite::Connection::open(&path)?;
        yamamuki_data_sqlite::initialize(&conn)?;
        yamamuki_terrain::fixture::create(&mut conn)?;
        drop(conn);
        let (tx, requests) = mpsc::channel();
        let (messages, rx) = mpsc::channel();
        let camera = selection::Camera {
            center: selection::lonlat(138.7274, 35.3606),
            distance: 10000.,
            auto: false,
            maximum: 13,
            ..Default::default()
        };
        for version in [1, 2] {
            tx.send(Request {
                version,
                camera: camera.clone(),
                resident: HashSet::new(),
                displayed: None,
            })?;
        }
        let source = path.clone();
        let handle = std::thread::spawn(move || {
            worker(source, requests, messages, egui::Context::default(), Default::default())
        });
        let db = shared_data::Database::open(&path)?;
        let expected_fallback =
            selection::fallback_ancestors(&db.catalog, &selection::select(&db.catalog, &camera));
        drop(db);
        let mut received_fallback = HashSet::new();
        let mut selected = false;
        let mut delivered = false;
        loop {
            match rx.recv_timeout(Duration::from_secs(5))? {
                Message::Catalog(..) => {}
                Message::Selected(version, keys, _) => {
                    assert_eq!(version, 2);
                    assert!(!keys.is_empty());
                    selected = true;
                }
                Message::Packet(version, packet, root) => {
                    assert!(selected);
                    assert_eq!(version, 2);
                    if root {
                        assert!(packet.key.0 < 13 && packet.key.0 >= 6);
                        received_fallback.insert(packet.key);
                    } else {
                        assert!(
                            expected_fallback
                                .iter()
                                .all(|key| received_fallback.contains(key)),
                            "代替の祖先を先に準備していない"
                        );
                        delivered = true;
                    }
                }
                Message::Ready(version, ..) => {
                    assert!(delivered);
                    assert_eq!(version, 2);
                    break;
                }
                Message::Error(error) => anyhow::bail!(error),
                Message::Preparing(_) => {}
            }
        }
        drop(tx);
        handle.join().unwrap();
        std::fs::remove_file(path)?;
        Ok(())
    }
    #[test]
    fn cached_notification_backlog_does_not_hide_latest_selection() {
        let (tx, rx) = mpsc::channel();
        for version in 0..100 {
            for _ in 0..96 {
                tx.send(Message::Ready(version, 96, 0.)).unwrap();
            }
        }
        tx.send(Message::Selected(100, vec![(13, 1, 2)], 0))
            .unwrap();
        tx.send(Message::Ready(100, 1, 0.)).unwrap();
        let messages = drain_messages(&rx);
        assert_eq!(messages.len(), 9602);
        assert!(
            matches!(&messages[messages.len()-2],Message::Selected(100,keys,_)if keys==&vec![(13,1,2)])
        );
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    #[test]
    fn photo_frame_keeps_observer_lod_stable() {
        let ctx = egui::Context::default();
        for aspect in [4. / 3., 3. / 4., 16. / 9.] {
            let rect = egui::Rect::from_center_size(
                egui::pos2(700., 410.), egui::vec2(673. * aspect, 673.),
            );
            let mut camera = selection::Camera::default();
            camera.set_observer(selection::lonlat(139., 36.), 250., 0.1, 0.2, 1.,
                [f64::from(rect.width()), f64::from(rect.height())]);
            let before = camera.clone();
            let _ = ctx.run(Default::default(), |ctx| {
                let mut ui = egui::Ui::new(ctx.clone(), egui::Id::new("terrain-map-canvas"),
                    egui::UiBuilder::new().max_rect(rect));
                let (drawn, _) = terrain_canvas(&mut ui, Some(rect));
                camera.viewport = [f64::from(drawn.width()), f64::from(drawn.height())];
            });
            assert_eq!(camera.viewport, before.viewport);
            assert!(camera.same_preparation(&before));
        }
    }

    #[test]
    fn coverage_boundary_follows_globe_instead_of_endpoint_chord() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600., 900.));
        let mut camera = selection::Camera {
            globe: true,
            ..Default::default()
        };
        let world = |lon, lat| selection::lonlat(lon, lat).map(|v| v / shared_data::WORLD);
        camera.set_map_view(world(130., 39.), 6., 0.4, 0.8, [1600., 900.]);
        let projection = Projection { camera };
        // ESA の全体範囲にある、朝鮮半島付近の長い緯線。
        let edge = [
            world(123.75, 40.97989806962013),
            world(135., 40.97989806962013),
        ];
        let segments = projection.boundary_segments(rect, edge);
        assert!(segments.len() > 1);
        let distance = |p: egui::Pos2, [a, b]: [egui::Pos2; 2]| {
            let d = b - a;
            let t = if d.length_sq() > 0. {
                ((p - a).dot(d) / d.length_sq()).clamp(0., 1.)
            } else {
                0.
            };
            p.distance(a + d * t)
        };
        let chord = edge.map(|p| projection.screen(rect, p, 0.).unwrap());
        let mut maximum_old_error = 0_f32;
        for step in 0..=256 {
            let t = step as f64 / 256.;
            let world = [edge[0][0] * (1. - t) + edge[1][0] * t, edge[0][1]];
            let point = projection.screen(rect, world, 0.).unwrap();
            maximum_old_error = maximum_old_error.max(distance(point, chord));
            let error = segments
                .iter()
                .map(|&segment| distance(point, segment))
                .fold(f32::INFINITY, f32::min);
            assert!(error < 0.5, "境界が地理座標から {error}px ずれた");
        }
        assert!(
            maximum_old_error > 1.,
            "旧描画でずれる境界を検証する: {maximum_old_error}px"
        );
    }

    #[test]
    fn coverage_finds_short_visible_part_of_long_edge_at_high_zoom() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 800.));
        let mut camera = selection::Camera {
            globe: true,
            ..Default::default()
        };
        let world = |lon| selection::lonlat(lon, 40.97989806962013).map(|v| v / shared_data::WORLD);
        camera.height = 0.;
        camera.set_map_view(world(125.75), 18., 0.4, 0.8, [1200., 800.]);
        let projection = Projection { camera };
        let segments = projection.boundary_segments(rect, [world(123.75), world(135.)]);
        assert!(segments.iter().flatten().any(|&point| rect.contains(point)));
        assert!(segments.len() < 4096, "画面外の長い辺を無制限に細分しない");
    }

    #[test]
    fn coverage_keeps_visible_middle_when_endpoints_are_behind_globe() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 800.));
        let mut camera = selection::Camera {
            globe: true,
            ..Default::default()
        };
        let world = |lon| selection::lonlat(lon, 0.).map(|v| v / shared_data::WORLD);
        camera.set_map_view(world(0.), 3., 0., 0., [1200., 800.]);
        let projection = Projection { camera };
        assert!(projection.screen(rect, world(-90.), 0.).is_none());
        assert!(projection.screen(rect, world(90.), 0.).is_none());
        assert!(
            !projection
                .boundary_segments(rect, [world(-90.), world(90.)])
                .is_empty()
        );
        assert!(
            projection
                .boundary_segments(rect, [world(170.), world(180.)])
                .is_empty()
        );
    }

    #[test]
    fn panoramic_ground_pick_round_trips_beyond_ninety_degrees() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600., 400.));
        let mut camera = selection::Camera::default();
        camera.set_observer(selection::lonlat(139., 36.), 500., 0.3, 0.25, 1.1, [1600., 400.]);
        camera.roll = 0.04;
        camera.cylindrical = true;
        let projection = Projection { camera };
        for x in [80., 800., 1520.] {
            let point = egui::pos2(x, 230.);
            let world = projection.world_at_height(rect, point, 0.).unwrap();
            assert!(projection.screen(rect, world, 0.).unwrap().distance(point) < 0.01);
        }
    }

    #[test]
    fn terrain_roll_moves_peak_clockwise_and_preserves_ground_pick() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 800.));
        let mut camera = selection::Camera::default();
        camera.set_observer(selection::lonlat(139., 36.), 500., 0.2, 0.65, 0.9, [1200., 800.]);
        let point = rect.center() + egui::vec2(120., -25.);
        let world = Projection { camera: camera.clone() }.world_at_height(rect, point, 0.).unwrap();
        for angle in [0.36, -0.17, std::f64::consts::FRAC_PI_2] {
            camera.roll = angle;
            let expected = rect.center() + egui::emath::Rot2::from_angle(angle as f32) * (point - rect.center());
            let projection = Projection { camera: camera.clone() };
            let p = projection.screen(rect, world, 0.).unwrap();
            assert!(p.distance(expected) < 0.01);
            let picked = projection.world_at_height(rect, p, 0.).unwrap();
            assert!((picked[0]-world[0]).abs().max((picked[1]-world[1]).abs()) < 1e-8);
        }
        camera.set_map_view([0.5,0.5], 10., 0., 0., [1200.,800.]);
        assert_eq!(camera.roll,0.);
    }

    #[test]
    fn skytree_observer_can_grab_lowered_ground_below_sea_level() {
        let origin = selection::lonlat(139.810714, 35.710045);
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 800.));
        let mut camera = selection::Camera { globe: true, ..Default::default() };
        camera.set_observer(origin, 3.9, 0., 0., 0.8, [1200., 800.]);
        let projection = Projection { camera: camera.clone() };
        let start = rect.center() + egui::vec2(0., 250.);
        let ground = -1.;
        let anchor = projection.world_at_height(rect, start, ground).unwrap();
        assert!(projection.screen(rect, anchor, ground).is_none());
        let pointer = start + egui::vec2(70., -35.);
        let [yaw, pitch] = projection.observer_grab_angles(rect, anchor, ground, pointer).unwrap();
        camera.set_observer(origin, 3.9, yaw, pitch, 0.8, [1200., 800.]);
        let (after, _) = Projection { camera }.projected(rect, anchor, ground, false).unwrap();
        assert!(after.distance(pointer) < 0.5, "{after:?}, {pointer:?}");
    }

    #[test]
    fn target_angles_center_skytree_from_tsukuba() {
        let origin = selection::lonlat(140.1068, 36.2254);
        let world = origin.map(|v| v / shared_data::WORLD);
        let target = selection::lonlat(139.810714, 35.710045).map(|v| v / shared_data::WORLD);
        assert!(observer_target_angles(world, 879., world, 635.9).is_none());
        let [yaw, pitch] = observer_target_angles(world, 879., target, 635.9).unwrap();
        assert!((204. ..206.).contains(&(-yaw).to_degrees().rem_euclid(360.)));
        assert!((0.008..0.010).contains(&pitch));
        let mut camera = selection::Camera { globe: true, ..Default::default() };
        camera.set_observer(origin, 879., yaw, pitch, 0.08, [1200., 800.]);
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 800.));
        let (at, _) = (Projection { camera }).projected(rect, target, 635.9, false).unwrap();
        assert!(at.distance(rect.center()) < 0.1);
    }

    #[test]
    fn observer_grab_keeps_ground_under_pointer_on_globe() {
        let origin = selection::lonlat(140.1, 36.2);
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 800.));
        for pitch in [0.2, 0.5, 1.2] {
            let mut camera = selection::Camera {
                globe: true,
                ..Default::default()
            };
            camera.set_observer(origin, 100., 0.8, pitch, 0.8, [1200., 800.]);
            let projection = Projection {
                camera: camera.clone(),
            };
            let anchor = projection.world_at_height(rect, rect.center(), 0.).unwrap();
            let pointer = rect.center() + egui::vec2(70., 35.);
            let angles = projection
                .observer_grab_angles(rect, anchor, 0., pointer)
                .unwrap();
            // 右下への左ドラッグは、空の場合と同じく方位を増やし、傾きを減らす。
            assert!(angles[0] > camera.yaw && angles[1] < camera.pitch);
            let eye = camera.eye();
            camera.set_observer(
                [eye[0], eye[1]],
                eye[2],
                angles[0],
                angles[1],
                0.8,
                [1200., 800.],
            );
            let after = camera.eye();
            assert!(
                eye.iter().zip(after).all(|(a, b)| (a - b).abs() < 1e-6),
                "ドラッグで現在位置が動いた"
            );
            let screen = Projection { camera }.screen(rect, anchor, 0.).unwrap();
            assert!(
                screen.distance(pointer) < 0.5,
                "掴んだ位置がカーソルへ追従しない: {screen:?}"
            );
        }
    }
    #[test]
    fn observer_map_lod_does_not_follow_visible_bounds() {
        let mut camera = selection::Camera::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600., 900.));
        let mut reference: Option<Vec<f64>> = None;
        for (yaw, span) in [(0., 0.001), (0.7, 0.01), (1.4, 0.1), (0., 0.001)] {
            camera.set_observer(
                selection::lonlat(140.1, 36.2),
                550.,
                yaw,
                0.3,
                0.85,
                [1600., 900.],
            );
            let eye = camera.eye();
            let x = eye[0] / shared_data::WORLD;
            let y = eye[1] / shared_data::WORLD;
            let area = [x - span, y - span, x + span, y + span];
            let bands = projected_material_bands(&camera, rect, 0.00002, [area; 3]);
            let levels: Vec<_> = bands.iter().map(|v| v.1).collect();
            if let Some(old) = &reference {
                assert_eq!(old.len(), levels.len(), "方角で距離帯数が変わる");
                assert!(
                    old.iter().zip(&levels).all(|(a, b)| (a - b).abs() < 1e-8),
                    "方角でオンライン地図のLODが変わる"
                );
            } else {
                reference = Some(levels);
            }
        }
    }
    #[test]
    fn observer_images_use_gradual_distance_levels() {
        let mut camera = selection::Camera::default();
        camera.set_observer(
            selection::lonlat(138.7274, 35.3606),
            3778.,
            0.,
            0.,
            45f64.to_radians(),
            [1200., 800.],
        );
        let center = camera.eye();
        let cx = center[0] / shared_data::WORLD;
        let cy = center[1] / shared_data::WORLD;
        let area = |r: f64| [cx - r, cy - r, cx + r, cy + r];
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 800.));
        let bands = projected_material_bands(
            &camera,
            rect,
            0.00002,
            [area(0.1), area(0.00001), area(0.01)],
        );
        assert!(bands.len() > 8 && bands.len() <= 21);
        for pair in bands[1..bands.len() - 1].windows(2) {
            let r0 = pair[0].0[2] - pair[0].0[0];
            let r1 = pair[1].0[2] - pair[1].0[0];
            assert!((r1 / r0 - 2.).abs() < 1e-7);
            assert!((pair[0].1 - pair[1].1 - 1.).abs() < 1e-7);
        }
        // 近景の外に出ても、数km先にz8等の広域密度を使わない。
        assert!(bands[4].1 > 14.);
        let detail_radius = |band: &([f64; 4], f64)| {
            (band.0[2] - cx) * shared_data::WORLD * camera.preparation_scale()
        };
        assert!((detail_radius(bands.last().unwrap()) - 64_000.).abs() < 1e-6);
        assert_eq!(bands[0].0, area(0.1));

        let mut zoomed = camera.clone();
        zoomed.fov_y = 15f64.to_radians();
        let zoomed_bands = projected_material_bands(
            &zoomed,
            rect,
            0.00002,
            [area(0.1), area(0.00001), area(0.01)],
        );
        assert_eq!(zoomed_bands[0], bands[0]);
        assert_eq!(zoomed_bands.len(), bands.len());
        assert!((detail_radius(zoomed_bands.last().unwrap()) - 64_000.).abs() < 1e-6);
        assert!(zoomed_bands[1].1 > bands[1].1);
    }
    #[test]
    fn tilted_orbit_uses_projected_density_beyond_the_near_texture() {
        let camera = selection::Camera {
            center: [35231276.17590823, 15878191.672569184],
            height: 500.,
            distance: 4652.565323126368,
            yaw: 1.2048033475875854,
            pitch: 0.3329332629826407,
            viewport: [2686., 1562.8125],
            ..Default::default()
        };
        let projection = Projection {
            camera: camera.clone(),
        };
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(2686., 1562.8125));
        let near = projection.near_material_bounds(0.00004);
        let mid = projection.material_bounds(rect);
        let bands = projected_material_bands(&camera, rect, 0.00004, [mid, near, mid]);
        let eye = camera.eye();
        let back = camera.back();
        let p = [
            (eye[0] - back.x * 12000. / camera.scale()) / shared_data::WORLD,
            (eye[1] - back.z * 12000. / camera.scale()) / shared_data::WORLD,
        ];
        assert!(
            !(p[0] >= near[0] && p[0] <= near[2] && p[1] >= near[1] && p[1] <= near[3]),
            "中景の点を検証できていない"
        );
        let chosen = bands[1..]
            .iter()
            .find(|(b, _)| p[0] >= b[0] && p[0] <= b[2] && p[1] >= b[1] && p[1] <= b[3])
            .unwrap()
            .1;
        let old = (2686. / (256. * (mid[2] - mid[0]).max(mid[3] - mid[1]) * 1.02)).log2();
        assert!(
            chosen >= old + 1.,
            "中景全体の面積に引きずられている: old={old}, selected={chosen}"
        );
        eprintln!("提供視点の中景: 旧z{old:.2} → 距離別z{chosen:.2}");
        // 高空の俯瞰では、近景の小さな範囲を理由に最高LODを要求しない。
        let mut high = camera;
        high.distance = 2_000_000.;
        high.pitch = 1.4;
        let high_bands = projected_material_bands(&high, rect, 0.00004, [mid, near, mid]);
        assert!(high_bands[1].1 < 10.);
    }
    #[test]
    fn provided_globe_view_keeps_texture_coverage_across_the_date_line() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1955.2188, 1326.8125));
        let mut c = selection::Camera {
            height: 0.,
            globe: true,
            ..Default::default()
        };
        c.set_map_view(
            [0.8569477284471069, 0.40443680425979317],
            3.444444410337342,
            0.,
            0.,
            [rect.width() as f64, rect.height() as f64],
        );
        let p = Projection { camera: c };
        let mut b = p.material_bounds(rect);
        let n = p.near_material_bounds(0.0001);
        for axis in 0..2 {
            b[axis] = b[axis].min(n[axis]);
            b[axis + 2] = b[axis + 2].max(n[axis + 2]);
        }
        let parts = globe::texture_parts(b);
        let mut wrapped = 0;
        for row in 0..64 {
            for col in 0..96 {
                let pixel = egui::pos2(
                    (col as f32 + 0.5) * rect.width() / 96.,
                    (row as f32 + 0.5) * rect.height() / 64.,
                );
                if let Some(w) = p.world_at(rect, pixel) {
                    if !(0. ..=1.).contains(&w[1]) {
                        continue;
                    }
                    if w[0] < 0.2 {
                        wrapped += 1;
                    }
                    assert!(
                        parts
                            .iter()
                            .any(|b| w[0] >= b[0] && w[0] <= b[2] && w[1] >= b[1] && w[1] <= b[3]),
                        "表示中の球面を画像取得範囲が覆っていない: {w:?} / {parts:?}"
                    );
                }
            }
        }
        assert!(wrapped > 0, "日付変更線の先を検証していない");
    }
    #[test]
    fn overview_detects_sky_outside_the_globe_and_near_the_horizon() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600., 1000.));
        let center = selection::lonlat(138.7274, 35.3606).map(|v| v / shared_data::WORLD);
        let mut camera = selection::Camera {
            globe: true,
            height: 0.,
            ..Default::default()
        };
        camera.set_map_view(center, 3., 0., 0., [1600., 1000.]);
        let mut projection = Projection { camera };
        assert!(!projection.points_at_sky(rect, rect.center()));
        assert!(projection.points_at_sky(rect, rect.left_top()));

        let tilt = 80_f64.to_radians();
        projection.camera.set_map_view(center, 11.5, 0., tilt, [1600., 1000.]);
        let horizontal_y = rect.center().y
            - (projection.camera.pitch.tan() * f64::from(rect.height())
                / (2. * projection.camera.tan_half_fov())) as f32;
        let just_below_horizontal = egui::pos2(rect.center().x, horizontal_y + 4.);
        assert!(projection.points_at_sky(rect, just_below_horizontal));
        assert!(!projection.points_at_sky(rect, rect.center()));
        projection.camera.globe = false;
        assert!(!projection.points_at_sky(rect, just_below_horizontal));
        assert!(projection.points_at_sky(rect, rect.center_top()));
    }

    #[test]
    fn sea_level_plane_uses_the_same_camera_for_pan_zoom_orbit_and_picking() {
        let rect = egui::Rect::from_min_size(egui::pos2(40., 70.), egui::vec2(1600., 1000.));
        let center = selection::lonlat(138.7274, 35.3606).map(|v| v / shared_data::WORLD);
        let mut camera = selection::Camera {
            height: 0.,
            ..Default::default()
        };
        for zoom in [6., 12., 18., 24.] {
            for tilt in [0., 0.5, 1.2] {
                for yaw in [0., 1.4, 3.] {
                    camera.set_map_view(center, zoom, yaw, tilt, [1600., 1000.]);
                    let projection = Projection {
                        camera: camera.clone(),
                    };
                    assert!(
                        projection
                            .screen(rect, center, 0.)
                            .unwrap()
                            .distance(rect.center())
                            < 0.001
                    );
                    for pixel in [rect.center(), rect.center() + egui::vec2(150., 200.)] {
                        let world = projection.world_at(rect, pixel).unwrap();
                        assert!(projection.screen(rect, world, 0.).unwrap().distance(pixel) < 0.1);
                    }
                    assert_eq!(camera.height, 0.);
                }
            }
        }
    }
    #[test]
    fn observer_rotation_and_zoom_keep_the_eye_at_the_selected_point() {
        let world = selection::lonlat(138.7274, 35.3606);
        let mut camera = selection::Camera::default();
        for yaw in [0., 1., 2., 4., 6.] {
            for pitch in [-1., 0., 1.] {
                for degrees in [20f64, 45., 90.] {
                    camera.set_observer(
                        world,
                        3778.,
                        yaw,
                        pitch,
                        degrees.to_radians(),
                        [1600., 900.],
                    );
                    let eye = camera.eye();
                    assert!(
                        (eye[0] - world[0]).abs() < 0.0001 && (eye[1] - world[1]).abs() < 0.0001
                    );
                    assert!((eye[2] - 3778.).abs() < 0.0001);
                }
            }
        }
    }
    #[test]
    fn overzoom_does_not_collapse_texture_coverage() {
        let minimum = 1536. / (256. * 2f64.powi(18));
        let mut camera = selection::Camera {
            center: selection::lonlat(138.7274, 35.3606),
            height: 500.,
            pitch: 0.3,
            ..Default::default()
        };
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 800.));
        let mut previous = None;
        for distance in [10., 1., 0.01, 0.000001] {
            camera.distance = distance;
            let projection = Projection {
                camera: camera.clone(),
            };
            let near = projection.near_material_bounds(minimum);
            assert!((near[2] - near[0] - minimum).abs() < 1e-12);
            if let Some(old) = previous {
                assert_eq!(near, old);
            }
            previous = Some(near);
            let mid = projection.material_bounds(rect);
            assert!(mid.iter().all(|v| v.is_finite()));
            // 起伏のある地形が見える範囲を、距離ゼロ付近でもゼロへ縮めない。
            assert!((mid[2] - mid[0]) * shared_data::WORLD > 1000.);
        }
    }
    #[test]
    fn tilted_material_covers_visible_ground_and_finite_horizon() {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 800.));
        for pitch in [0.15, 0.5, 0.9, 1.55] {
            let p = Projection {
                camera: selection::Camera {
                    pitch,
                    ..Default::default()
                },
            };
            let b = p.material_bounds(rect);
            assert!(b.iter().all(|v| v.is_finite()));
            for point in [rect.center(), rect.left_bottom(), rect.right_bottom()] {
                let world = p.world_at(rect, point).unwrap();
                assert!(
                    world[0] >= b[0] && world[0] <= b[2] && world[1] >= b[1] && world[1] <= b[3]
                );
            }
        }
    }
    #[test]
    fn grabbed_terrain_height_round_trips_through_tilted_projection() {
        let rect = egui::Rect::from_min_size(egui::pos2(100., 50.), egui::vec2(1200., 800.));
        for globe in [false, true] {
            for yaw in [0., 1.4, 3.] {
                let camera = selection::Camera {
                    center: selection::lonlat(138.7274, 35.3606),
                    height: 500.,
                    distance: 10000.,
                    pitch: 0.8,
                    yaw,
                    globe,
                    ..Default::default()
                };
                let world = camera.center.map(|v| v / shared_data::WORLD);
                let projection = Projection { camera };
                for height in [0., 1500., 3776.] {
                    let screen = projection.screen(rect, world, height).unwrap();
                    let restored = projection.world_at_height(rect, screen, height).unwrap();
                    assert!(
                        restored
                            .iter()
                            .zip(world)
                            .all(|(a, b)| (a - b).abs() < 1e-8),
                        "{restored:?} / {world:?}"
                    );
                }
            }
        }
    }
    #[test]
    fn markers_and_clicks_share_the_terrain_camera() {
        let rect = egui::Rect::from_min_size(egui::pos2(100., 50.), egui::vec2(900., 600.));
        for yaw in [0., 1.4, 3.] {
            for pitch in [0.3, 0.8, 1.55] {
                let camera = selection::Camera {
                    center: selection::lonlat(138.7274, 35.3606),
                    height: 1200.,
                    distance: 10000.,
                    yaw,
                    pitch,
                    ..Default::default()
                };
                let center = camera.center.map(|v| v / shared_data::WORLD);
                let p = Projection { camera };
                assert!(
                    p.screen(rect, center, 1200.)
                        .unwrap()
                        .distance(rect.center())
                        < 0.001
                );
                for delta in [[0., 0.], [0.00001, -0.00001], [-0.00001, 0.00002]] {
                    let world = [center[0] + delta[0], center[1] + delta[1]];
                    let screen = p.screen(rect, world, 1200.).unwrap();
                    let restored = p.world_at(rect, screen).unwrap();
                    assert!(
                        (world[0] - restored[0]).abs() < 1e-9
                            && (world[1] - restored[1]).abs() < 1e-9
                    );
                }
                assert!(p.screen(rect, center, 1300.).unwrap().y < rect.center().y);
            }
        }
    }
}

#[cfg(test)]
mod wire_menu_tests {
    use super::*;
    #[test]
    fn wire_mode_can_be_selected_from_toolbar_settings() {
        let ctx = egui::Context::default();
        let mut wire = 0;
        let mut time = 0.;
        let mut frame = |events: Vec<egui::Event>| {
            time += 1. / 60.;
            let out = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(900., 600.),
                    )),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
                        ui.menu_button("settings", |ui| wire_control(ui, &mut wire));
                    });
                },
            );
            out.shapes
                .into_iter()
                .filter_map(|shape| {
                    if let egui::Shape::Text(t) = shape.shape {
                        Some((t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5))
                    } else {
                        None
                    }
                })
                .collect::<std::collections::HashMap<_, _>>()
        };
        let mut click = |position: egui::Pos2| {
            frame(vec![egui::Event::PointerMoved(position)]);
            frame(vec![egui::Event::PointerButton {
                pos: position,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            }]);
            frame(vec![egui::Event::PointerButton {
                pos: position,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }])
        };
        // 初回のレイアウトを確定させてから、親メニューと子リストを操作する。
        let mut labels = click(egui::pos2(30., 12.));
        labels = click(*labels.get("settings").unwrap_or(&egui::pos2(30., 12.)));
        if !labels.contains_key("なし") {
            labels = click(*labels.get("settings").unwrap());
        }
        let labels = click(*labels.get("なし").expect("選択リスト"));
        let target = *labels
            .get("描画網のみ")
            .unwrap_or_else(|| panic!("描画網のみの選択肢: {:?}", labels.keys()));
        click(target);
        assert_eq!(wire, 2);
    }
}

#[cfg(test)]
mod remembered_scene_tests {
    use super::*;
    #[test]
    fn scale_at_a_projected_pin_keeps_an_eastward_arrow_the_same_size() {
        let center = selection::lonlat(139., 35.);
        let world = center.map(|v| v / shared_data::WORLD);
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 600.));
        for distance in [1000., 10000.] {
            let projection = Projection {
                camera: selection::Camera {
                    center,
                    height: 0.,
                    distance,
                    pitch: 0.7,
                    globe: true,
                    ..Default::default()
                },
            };
            let (anchor, scale) = projection.screen_with_scale(rect, world, 0.).unwrap();
            let tip = projection.screen(rect, [world[0] + 72. / scale, world[1]], 0.).unwrap();
            assert!((tip.distance(anchor) - 72.).abs() < 0.1);
        }
    }
    #[test]
    fn orbit_cache_direction_uses_target_instead_of_moving_eye() {
        let a = selection::Camera {
            distance: 1_000_000.,
            pitch: 0.2,
            ..Default::default()
        };
        let mut b = a.clone();
        b.pitch += 0.02;
        assert!(same_remembered_view(&a, &b));
        b.center[0] += 1000.;
        assert!(!same_remembered_view(&a, &b));
        b = a.clone();
        b.maximum = 12;
        assert!(!same_remembered_view(&a, &b));
    }

    pub(super) fn app() -> Option<App> {
        app_with_backend(eframe::wgpu::Backends::all())
    }
    pub(super) fn app_with_backend(backends: eframe::wgpu::Backends) -> Option<App> {
        use eframe::wgpu;
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends,
            ..Default::default()
        });
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default(), None)).unwrap();
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let ui = eframe::egui_wgpu::Renderer::new(&device, format, None, 1, false);
        let state = eframe::egui_wgpu::RenderState {
            adapter,
            available_adapters: Vec::new(),
            device,
            queue,
            target_format: format,
            renderer: Arc::new(egui::epaint::mutex::RwLock::new(ui)),
        };
        Some(App::new(
            &egui::Context::default(),
            state,
            PathBuf::new(),
            None,
            "national",
            None,
        ))
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUで地図の切り替え途中の密度を検査する"
    )]
    fn detailed_map_keeps_subdivisions_until_replacement_is_ready() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let parent = (6, 56, 25);
        let child = (7, 112, 50);
        let [left, top, right, bottom] = shared_data::bounds(child);
        app.camera.center = [(left + right) / 2., (top + bottom) / 2.];
        app.camera.distance = 500_000.;
        app.camera.viewport = [2174., 1276.];
        app.camera.pitch = 1.56;
        app.camera.mesh_pixels = 0.5;
        app.camera.auto = true;
        app.camera.observer = false;
        app.animate = false;
        app.loading = true;
        for (from, to) in [(child, parent), (parent, child)] {
            let field = shared_field::Field { depth: 2, x: 2, y: 2 };
            let old = app.renderer.upload_field(&Packet::constant_plane(from, 1200.)?, 128, field)?;
            app.shown = vec![old.clone()];
            app.packets.insert(to, Arc::new(Packet::constant_plane(to, 1200.)?));
            // 別のタイルが未着でも、表示中の詳細区画を仮の一枚に置き換えない。
            app.wanted = vec![to, (6, 57, 25)];
            assert!(!app.scene()?);
            assert!(Arc::ptr_eq(&app.shown[0], &old));
            app.wanted = vec![to];
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let done = app.scene()?;
                assert!(app.shown.iter().all(|t| Arc::ptr_eq(t, &old)
                    || (t.key == to && (t.field.depth > 0 || t.n > 128))));
                if done {
                    break;
                }
                anyhow::ensure!(Instant::now() < deadline, "詳細区画への切り替えが完了しません");
                let _ = app.renderer.state.device.poll(eframe::wgpu::Maintain::Wait);
            }
            assert!(app.shown.iter().any(|t| t.key == to));
        }
        Ok(())
    }

    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでズーム中の地形の分割数を検査する"
    )]
    fn zoom_keeps_visible_map_tiles_detailed_within_sample_budget() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        app.camera.center = [35379194.9, 15709839.9];
        app.camera.viewport = [2174., 1276.];
        app.camera.height = 500.;
        app.camera.yaw = 0.228;
        app.camera.pitch = 0.831;
        app.camera.mesh_pixels = 0.5;
        app.camera.globe = true;
        app.camera.observer = false;
        app.resolution = 512;
        let center = (12, 3616, 1605);
        app.wanted = (3610..3622)
            .flat_map(|x| (1601..1609).map(move |y| (12, x, y)))
            .collect();
        for distance in [51000., 75000., 51000.] {
            app.camera.distance = distance;
            let density = app.tile_lod_density();
            assert!(density[&center] >= 64);
            let samples: u64 = density.values().map(|n| u64::from(n + 1).pow(2)).sum();
            assert!(samples <= app.renderer.sample_budget() / 2);
        }
        app.resolution = 0;
        assert!(app.tile_lod_density().values().all(|&n| n == 32));
        Ok(())
    }

    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUで段階ごとの表示完了を検査する"
    )]
    fn progressive_gpu_scene_commits_catchup_then_final_refinement() -> Result<()> {
        let mut app = app().ok_or_else(|| anyhow::anyhow!("GPUがありません"))?;
        let fine = (13, 7228, 3207);
        app.catalog.clear();
        app.packets.clear();
        app.roots.clear();
        app.shown.clear();
        app.camera.auto = true;
        app.camera.maximum = 13;
        app.camera.pitch = 1.56;
        app.camera.distance = 5000.;
        app.camera.viewport = [128., 128.];
        app.camera.mesh_pixels = 32.;
        let b = shared_data::bounds(fine);
        app.camera.center = [(b[0] + b[2]) / 2., (b[1] + b[3]) / 2.];
        app.resolution = 16;
        app.base_level = 6;
        app.loading = false;
        for z in 6..=13 {
            let key = (z, fine.1 >> (13 - z), fine.2 >> (13 - z));
            app.catalog.insert(key, 4);
            app.packets
                .insert(key, Arc::new(Packet::constant_plane(key, 0.)?));
        }
        let root = (6, fine.1 >> 7, fine.2 >> 7);
        let base = app.renderer.upload(&app.packets[&root], 8)?;
        app.shown = vec![base.clone()];
        app.roots = vec![base];
        for z in [12, 13] {
            app.wanted =
                selection::progressive_selection(&app.catalog, &[fine], &app.displayed_levels());
            assert_eq!(app.wanted[0].0, z);
            app.refinement_pending =
                (z < 13).then(|| (Instant::now() - Duration::from_secs(1), 13 - z));
            let start = Instant::now();
            loop {
                if app.scene()? {
                    break;
                }
                anyhow::ensure!(
                    start.elapsed() < Duration::from_secs(30),
                    "z{z}のGPU準備が完了しません"
                );
                app.renderer.state.device.poll(eframe::wgpu::Maintain::Poll);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(
                app.shown.iter().all(|tile| tile.key.0 == z),
                "z{z}を表示せずに先へ進んだ"
            );
            if z < 13 {
                assert!(
                    app.refinement_pending.unwrap().0.elapsed() < Duration::from_millis(100),
                    "表示完了時刻が更新されない"
                );
            }
        }
        Ok(())
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでメッシュの再利用を検査する"
    )]
    fn orbit_pitch_roundtrip_restores_prepared_mesh_without_uploading() {
        let Some(mut app) = app() else {
            return;
        };
        let center = [0.8892653752263564, 0.3921356730222418];
        let zoom = 18.77777736816143;
        let yaw = 0.3792136609554291;
        let tilt = 80f64.to_radians();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(2686., 1562.8125));
        app.camera.set_map_view(
            center,
            zoom,
            yaw,
            tilt,
            [rect.width() as f64, rect.height() as f64],
        );
        let original = app.camera.clone();
        app.path = "俯瞰の上下往復を検査するfixture".into();
        let packet = Packet::constant_plane((13, 7284, 3212), 200.).unwrap();
        let detailed = app.renderer.upload(&packet, 2).unwrap();
        let other = app.renderer.upload(&packet, 1).unwrap();
        app.shown = vec![detailed.clone()];
        app.remember_scene();
        for i in 1..=70 {
            app.camera.pitch = original.pitch + (1.4 - original.pitch) * i as f64 / 70.;
            app.shown = vec![other.clone()];
            app.remember_scene();
        }
        assert!(app.remembered.len() > 2 && app.remembered.len() <= 32);
        let bytes = app.renderer.source_bytes();
        let mut view = TerrainView {
            app,
            label: String::new(),
            automatic_maximum: None,
        };
        view.set_map_camera(center, zoom, yaw, tilt, rect);
        assert!(
            Arc::ptr_eq(&view.app.shown[0], &detailed),
            "俯瞰の往復で詳細メッシュが復帰しない"
        );
        assert_eq!(view.app.renderer.source_bytes(), bytes);
        assert_eq!(
            view.app.remembered_until_selection,
            Some(view.app.version + 1)
        );
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn completed_camera_mesh_updates_do_not_start_a_deformation() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let key = (13, 7234, 3199);
        let first = Arc::new(Packet::constant_plane(key, 1500.)?);
        app.camera.center = [
            first.origin[0] + first.side / 2.,
            first.origin[1] + first.side / 2.,
        ];
        app.camera.viewport = [256., 256.];
        app.camera.distance = 10000.;
        app.camera.pitch = 1.56;
        app.resolution = 32;
        app.shown = vec![app.renderer.upload(&first, 8)?];
        app.packets.insert(key, first);
        app.wanted = vec![key];
        for target in [key, (12, key.1 >> 1, key.2 >> 1)] {
            app.packets
                .entry(target)
                .or_insert(Arc::new(Packet::constant_plane(target, 1700.)?));
            app.wanted = vec![target];
            let deadline = Instant::now() + Duration::from_secs(10);
            while !app.scene()? {
                anyhow::ensure!(Instant::now() < deadline, "完成メッシュに切り替わらない");
                let _ = app.renderer.state.device.poll(eframe::wgpu::Maintain::Wait);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!app.shown.is_empty());
            assert!(app.shown.iter().all(|t| t.key == target));
            assert!(app.previous.is_empty(), "操作の更新で旧面を保持している");
            assert!(
                app.transition.elapsed() >= Duration::from_millis(450),
                "操作の更新で形状遷移が始まった"
            );
        }
        Ok(())
    }
    #[test]
    #[cfg_attr(not(feature = "gpu-tests"), ignore = "実機 GPU で地形を準備する")]
    fn observer_height_adjustment_does_not_restore_an_old_mesh() -> Result<()> {
        let Some(app) = app() else {
            return Ok(());
        };
        let mut terrain = TerrainView {
            label: String::new(),
            app,
            automatic_maximum: None,
        };
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 600.));
        let world = [0.8856, 0.3918];
        terrain.set_observer_camera(world, 325., 0.2, 0.01, 0.86, rect);
        let packet = Packet::constant_plane((13, 7254, 3209), 330.)?;
        let current = terrain.app.renderer.upload(&packet, 4)?;
        let old = terrain.app.renderer.upload(&packet, 8)?;
        terrain.app.shown = vec![Arc::clone(&current)];
        let mut remembered = terrain.app.camera.clone();
        remembered.fov_y -= 0.01;
        terrain.app.remembered.push_back(RememberedScene {
            camera: remembered,
            tiles: vec![old],
            background: Vec::new(),
        });
        terrain.app.path = "terrain.sqlite3".into();
        terrain.set_observer_camera(world, 312., 0.2, 0.01, 0.86, rect);
        assert!(Arc::ptr_eq(&terrain.app.shown[0], &current));
        assert!(terrain.app.queued);
        Ok(())
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn turning_back_restores_the_same_gpu_mesh_without_uploading() {
        let Some(mut app) = app() else {
            eprintln!("GPUがないためGPU試験を省略します");
            return;
        };
        let packet = Packet::constant_plane((13, 7220, 3200), 1500.).unwrap();
        let a = app.renderer.upload(&packet, 1).unwrap();
        let b = app.renderer.upload(&packet, 2).unwrap();
        let world = [
            packet.origin[0] + packet.side / 2.,
            packet.origin[1] + packet.side / 2.,
        ];
        app.camera
            .set_observer(world, 1502., 0., 0., 0.8, [1200., 800.]);
        app.shown = vec![a.clone()];
        app.remember_scene();
        app.camera
            .set_observer(world, 1502., std::f64::consts::PI, 0., 0.8, [1200., 800.]);
        app.shown = vec![b.clone()];
        app.remember_scene();
        app.camera
            .set_observer(world, 1502., std::f64::consts::TAU, 0., 0.8, [1200., 800.]);
        let sources = app.renderer.source_bytes();
        app.restore_remembered_scene();
        assert!(Arc::ptr_eq(&app.shown[0], &a));
        assert_eq!(app.renderer.source_bytes(), sources);
        assert_eq!(app.remembered_until_selection, Some(app.version + 1));
        assert!(!app.scene().unwrap());
        assert!(Arc::ptr_eq(&app.shown[0], &a));
        for i in 0..20 {
            let (yaw, expected) = if i % 2 == 0 {
                (std::f64::consts::PI, &b)
            } else {
                (std::f64::consts::TAU, &a)
            };
            app.camera
                .set_observer(world, 1502., yaw, 0., 0.8, [1200., 800.]);
            app.restore_remembered_scene();
            assert!(Arc::ptr_eq(&app.shown[0], expected));
            assert_eq!(app.renderer.source_bytes(), sources);
        }
        assert_eq!(app.remembered.len(), 2);
        let _ = app.renderer.state.device.poll(eframe::wgpu::Maintain::Wait);
    }
    #[test]
    #[ignore = "実スナップショットの曲面準備計画をズームと左右回転で比較する"]
    fn benchmark_external_preparation_rotation() -> Result<()> {
        let value: serde_json::Value = serde_json::from_reader(std::fs::File::open(
            std::env::var("YAMAMUKI_SNAPSHOT_TEST_INPUT")?,
        )?)?;
        let Some(mut app) = app_with_backend(eframe::wgpu::Backends::DX12) else {
            return Ok(());
        };
        let original: selection::Camera = serde_json::from_value(value["camera"].clone())?;
        let eye = original.eye();
        app.resolution = value["resolution"].as_u64().unwrap() as u32;
        let current = value["counts"][0].as_u64().unwrap() as usize;
        for (i, mesh) in value["meshes"].as_array().unwrap().iter().enumerate() {
            let key: Key = serde_json::from_value(mesh["key"].clone())?;
            app.catalog.insert(key, 0);
            if i < current {
                app.wanted.push(key);
            }
            if key.0 == 6 {
                app.packets
                    .insert(key, Arc::new(Packet::constant_plane(key, 0.)?));
            }
        }
        app.wanted.sort_unstable();
        app.wanted.dedup();
        for multiplier in [1., 1.2] {
            app.preparation = None;
            let mut previous: Option<Arc<Vec<PlannedField>>> = None;
            let mut times = Vec::new();
            let mut reused = 0;
            let mut fields = 0;
            for step in 0..8 {
                app.camera = original.clone();
                app.camera.set_observer(
                    [eye[0], eye[1]],
                    eye[2],
                    original.yaw + step as f64 * 0.025,
                    original.pitch,
                    original.fov_y * multiplier,
                    original.viewport,
                );
                let started = Instant::now();
                let plan = app.preparation_plan();
                times.push(started.elapsed().as_secs_f64() * 1000.);
                if previous.as_ref().is_some_and(|old| Arc::ptr_eq(old, &plan)) {
                    reused += 1;
                }
                fields = plan.len();
                previous = Some(plan);
            }
            eprintln!(
                "曲面準備 画角倍率={multiplier}: 初回 {:.2}ms / 回転平均 {:.2}ms / {fields}区画 / 再利用{reused}/7",
                times[0],
                times[1..].iter().sum::<f64>() / 7.
            );
        }
        Ok(())
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn observer_preparation_is_retained_across_rotation_but_not_zoom() {
        let Some(mut app) = app() else {
            return;
        };
        app.resolution = 512;
        let eye = selection::lonlat(138., 36.);
        app.camera
            .set_observer(eye, 3180., 0., 0.05, 15f64.to_radians(), [1150., 1340.]);
        app.wanted = vec![(13, 7228, 3207)];
        let first = app.preparation_plan();
        for yaw in [0.2, 1., 2., 3., 5., 6.] {
            app.camera
                .set_observer(eye, 3180., yaw, 0.05, 15f64.to_radians(), [1150., 1340.]);
            assert!(
                Arc::ptr_eq(&first, &app.preparation_plan()),
                "向きだけで曲面準備計画を再計算した"
            );
        }
        app.camera.fov_y *= 1.2;
        assert!(
            !Arc::ptr_eq(&first, &app.preparation_plan()),
            "画角変更が計画へ反映されない"
        );
    }
    #[test]
    fn zoom_budget_preserves_visible_grid_already_on_screen() {
        let field = shared_field::Field::default();
        let shown = (13, 7254, 3209);
        let new = (13, 7254, 3210);
        let outside = (13, 7255, 3209);
        let mut planned = [
            (shown, field, 128, 80., false),
            (new, field, 128, 320., false),
            (outside, field, 128, 640., false),
        ];
        let budget = 129 * 129 + 65 * 65 + 17 * 17;
        limit_preparation_samples(&mut planned, budget, |entry| {
            (entry.0 != outside, if entry.0 == shown { 128 } else { 0 }, 16)
        });
        assert_eq!(planned.map(|entry| entry.2), [128, 64, 16]);
    }

    #[test]
    fn offscreen_minimum_leaves_room_for_the_zoomed_view() {
        let field = shared_field::Field::default();
        let mut planned = vec![((13, 7254, 3209), field, 512, 2000., false)];
        planned.extend((0..5500).map(|i| ((13, i, 3209), field, 16, 8., false)));
        let budget = 1_800_000;
        limit_preparation_samples(&mut planned, budget, |entry| {
            let visible = entry.0.1 == 7254;
            (visible, 0, if visible { 16 } else { 8 })
        });
        assert_eq!(planned[0].2, 512);
        assert!(planned[1..].iter().any(|entry| entry.2 == 8));
        assert!(
            planned.iter().map(|entry| u64::from(entry.2 + 1).pow(2)).sum::<u64>() <= budget
        );
    }

    #[test]
    fn preparation_budget_preserves_visible_terrain_first() {
        let field = shared_field::Field::default();
        let near = (13, 0, 0);
        let mut planned = [(near, field, 64, 16., false), ((13, 0, 1), field, 64, 512., false)];
        limit_preparation_samples(&mut planned, 65 * 65 + 17 * 17, |entry| (entry.0 == near, 0, 16));
        assert_eq!(planned[0].2, 64);
        assert_eq!(planned[1].2, 16);
    }

    #[test]
    fn preparation_heap_keeps_the_exact_original_reduction_order() {
        for count in [1, 16, 80, 257] {
            let planned = (0..count)
                .map(|i| {
                    (
                        (13, i, 0),
                        shared_field::Field::default(),
                        16u32 << (i % 6),
                        ((i * 47) % 101) as f64,
                        false,
                    )
                })
                .collect::<Vec<_>>();
            for budget in [0, 10000, 100000, 1000000] {
                let mut reference = planned.clone();
                while reference
                    .iter()
                    .map(|p| u64::from(p.2 + 1).pow(2))
                    .sum::<u64>()
                    > budget
                {
                    let Some(index) = reference
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| p.2 > 16)
                        .min_by(|(_, a), (_, b)| (a.3 / a.2 as f64).total_cmp(&(b.3 / b.2 as f64)))
                        .map(|(i, _)| i)
                    else {
                        break;
                    };
                    reference[index].2 /= 2;
                }
                let mut actual = planned.clone();
                limit_preparation_samples(&mut actual, budget, |_| (false, 0, 16));
                assert_eq!(actual, reference, "count={count} budget={budget}");
            }
        }
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn exact_local_mesh_is_reused_when_reserved_samples_are_exhausted() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let key = (13, 7228, 3207);
        let packet = Packet::constant_plane(key, 1500.)?;
        let field = shared_field::Field {
            depth: 1,
            x: 0,
            y: 0,
        };
        let tile = app.renderer.upload_field(&packet, 16, field)?;
        app.local_gpu.insert((key, 16, field), tile.clone());
        let reused = app
            .cached_local(key, 16, field, 0)
            .expect("予約不足だけで完成済みメッシュを捨てた");
        assert!(Arc::ptr_eq(&tile, &reused));
        assert!(
            app.cached_local(key, 8, field, 0).is_none(),
            "予算不足なのに要求以上の面へ拡大した"
        );
        Ok(())
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn zoomed_photo_refines_lod_and_renders_only_visible_region() {
        let Some(app) = app() else { return };
        let mut terrain = TerrainView { app, label: String::new(), automatic_maximum: None };
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();
        let rect = egui::Rect::from_min_size(egui::pos2(100., 50.), egui::vec2(600., 400.));
        let image = egui::Rect::from_min_size(egui::pos2(-60., -100.), rect.size() * 2.);
        let clip = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 500.));
        terrain.set_observer_camera([0.8856, 0.3918], 250., 0.1, 0.2, 1., rect);
        let before = terrain.app.camera.clone();
        terrain.set_observer_camera([0.8856, 0.3918], 250., 0.1, 0.2, 1., image);
        let zoomed = terrain.app.camera.clone();
        assert!(!zoomed.same_preparation(&before));
        let key = (13, 7254, 3209);
        assert!(before.projected(key).1 > 0.);
        assert_eq!(zoomed.projected(key).1, 2. * before.projected(key).1);
        let output = ctx.run(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                terrain.show_on_photo(ui, &mut frame, image, clip);
            });
        });
        assert!(terrain.app.camera.same_preparation(&zoomed));
        assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Mesh(m)
            if m.texture_id == terrain.app.renderer.texture && m.calc_bounds() == clip && s.clip_rect == clip)));
    }

    #[test]
    #[cfg_attr(not(feature = "gpu-tests"), ignore = "実機 GPU で地形を準備する")]
    fn restarting_map_motion_does_not_coarsen_completed_mesh_density() {
        let Some(mut app) = app() else {
            return;
        };
        let ctx = egui::Context::default();
        app.path = "精細度を検査するfixture".into();
        app.camera.mesh_pixels = 0.6;
        app.embedded_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1200., 800.),
        ));
        app.queued = false;
        app.loading = true;
        app.settled = true;
        let mut frame = eframe::Frame::_new_kittest();
        for idle in [0, 500, 1500, 0, 1500, 0] {
            app.last_interaction = Instant::now() - Duration::from_millis(idle);
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: app.embedded_rect,
                    ..Default::default()
                },
                |ctx| eframe::App::update(&mut app, ctx, &mut frame),
            );
            assert_eq!(
                app.camera.mesh_pixels, 0.6,
                "操作の再開・停止だけで密度を粗く戻した idle={idle}"
            );
        }
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn preparation_plan_is_reused_until_the_camera_or_targets_change() {
        let Some(mut app) = app() else {
            return;
        };
        app.resolution = 0;
        app.wanted = vec![(13, 7220, 3200)];
        let first = app.preparation_plan();
        assert!(
            Arc::ptr_eq(&first, &app.preparation_plan()),
            "転送を小分けに進める間に同じ計画を作り直している"
        );
        app.camera.distance *= 2.;
        let moved = app.preparation_plan();
        assert!(!Arc::ptr_eq(&first, &moved));
        app.wanted.push((13, 7221, 3200));
        let changed = app.preparation_plan();
        assert!(!Arc::ptr_eq(&moved, &changed));
        app.camera.mesh_pixels *= 0.5;
        let refined = app.preparation_plan();
        assert!(!Arc::ptr_eq(&changed, &refined));
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn resident_evicted_after_request_is_requested_again_and_scene_recovers() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let old = Packet::constant_plane((13, 7220, 3200), 1500.)?;
        app.shown = vec![app.renderer.upload(&old, 1)?];
        let key = (13, 7221, 3200);
        app.wanted = vec![key];
        app.loading = false;
        app.queued = false;
        app.ready_since = Some(Instant::now());
        app.resolution = 0;
        assert!(!app.scene()?);
        assert!(app.queued && app.ready_since.is_none());
        assert_eq!(app.shown[0].key, old.key, "復帰まで直前の地形を維持");
        app.loading = true;
        app.queued = false;
        assert!(!app.scene()?);
        assert!(!app.queued, "取得中の要求を再送して中断させない");
        app.packets
            .insert(key, Arc::new(Packet::constant_plane(key, 1500.)?));
        let _ = app.renderer.state.device.poll(eframe::wgpu::Maintain::Wait);
        assert!(app.scene()?);
        assert_eq!(app.shown[0].key, key, "不足分の到着後に新しい地形へ進む");
        Ok(())
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn reordered_cached_fields_do_not_restart_the_transition() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let mut tiles = Vec::new();
        for key in [(13, 7220, 3200), (13, 7221, 3200)] {
            let packet = Arc::new(Packet::constant_plane(key, 1500.)?);
            let tile = app.renderer.upload(&packet, 32)?;
            app.packets.insert(key, packet);
            app.gpu.insert((key, 32), tile.clone());
            app.wanted.push(key);
            tiles.push(tile);
        }
        app.shown = tiles.iter().rev().cloned().collect();
        app.resolution = 0;
        app.transition = Instant::now() - Duration::from_secs(2);
        let before = app.transition;
        assert!(app.scene()?);
        assert!(app.previous.is_empty());
        assert_eq!(app.transition, before);
        assert!(Arc::ptr_eq(&app.shown[0], &tiles[1]));
        Ok(())
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn arrived_tiles_prepare_during_missing_data_and_active_transition() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let missing = (13, 7220, 3200);
        let arrived = (13, 7221, 3200);
        let old = app
            .renderer
            .upload(&Packet::constant_plane((13, 7219, 3200), 1500.)?, 1)?;
        app.shown = vec![old.clone()];
        app.previous = vec![old.clone()];
        app.local_background = vec![old.clone()];
        app.transition = Instant::now();
        app.loading = true;
        app.resolution = 0;
        app.wanted = vec![missing, arrived];
        app.packets
            .insert(arrived, Arc::new(Packet::constant_plane(arrived, 1500.)?));
        assert!(!app.scene()?);
        assert!(
            app.gpu.contains_key(&(arrived, 32)),
            "未着の先頭タイルや遷移完了を待っている"
        );
        assert!(Arc::ptr_eq(&app.shown[0], &old));
        assert!(
            Arc::ptr_eq(&app.local_background[0], &old),
            "準備途中で背景だけが切り替わった"
        );
        Ok(())
    }
    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn cached_fields_choose_the_smallest_sufficient_grid() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let key = (13, 7220, 3200);
        let field = shared_field::Field {
            depth: 1,
            x: 0,
            y: 0,
        };
        let packet = Packet::constant_plane(key, 1500.)?;
        let a = app.renderer.upload_field(&packet, 32, field)?;
        let b = app.renderer.upload_field(&packet, 64, field)?;
        app.local_gpu.insert((key, 32, field), a.clone());
        app.local_gpu.insert((key, 64, field), b.clone());
        assert!(Arc::ptr_eq(
            &app.cached_local(key, 16, field, 1000000).unwrap(),
            &a
        ));
        assert!(Arc::ptr_eq(
            &app.cached_local(key, 64, field, 1000000).unwrap(),
            &b
        ));
        Ok(())
    }
    #[test]
    #[cfg_attr(not(feature = "gpu-tests"), ignore = "実機GPUでの描画検査")]
    fn scenery_installs_visible_detail_while_offscreen_detail_is_pending() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let front = (13, 7220, 3197);
        let behind = (13, 7220, 3201);
        let [left, top, right, bottom] = shared_data::bounds((13, 7220, 3200));
        app.camera.set_observer(
            [(left + right) / 2., (top + bottom) / 2.], 1502., 0., 0., 0.8, [1200., 800.],
        );
        app.camera.auto = true;
        app.animate = false;
        app.loading = true;
        app.wanted = vec![behind, front];
        for key in [behind, front] {
            let packet = Arc::new(Packet::constant_plane(key, 1500.)?);
            app.shown.push(app.renderer.upload(&packet, 32)?);
            if key == front {
                app.packets.insert(key, packet);
            }
        }
        app.resolution = 64;
        let old_front = app.shown[1].clone();
        let old_behind = app.shown[0].clone();
        let plan = app.preparation_plan();
        assert_eq!(plan[0].0, front);
        for _ in 0..25 {
            assert!(!app.scene()?);
            let _ = app.renderer.state.device.poll(eframe::wgpu::Maintain::Wait);
            if !app.shown.iter().any(|tile| Arc::ptr_eq(tile, &old_front)) {
                break;
            }
        }
        assert!(app.shown.iter().any(|tile| Arc::ptr_eq(tile, &old_behind)));
        assert!(app.shown.iter().any(|tile| tile.key == front && !Arc::ptr_eq(tile, &old_front)));
        assert!(!app.shown.iter().any(|tile| Arc::ptr_eq(tile, &old_front)));
        Ok(())
    }

    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査"
    )]
    fn overview_shows_ready_lod_before_all_tiles_and_fields_are_prepared() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let parent = (12, 3610, 1600);
        let ready = (13, 7220, 3200);
        let missing = (13, 7221, 3200);
        let [left, top, right, bottom] = shared_data::bounds(ready);
        app.camera.center = [(left + right) / 2., (top + bottom) / 2.];
        app.camera.height = 1500.;
        app.camera.distance = 500.;
        app.camera.auto = true;
        app.camera.observer = false;
        app.animate = false;
        let old = app.renderer.upload(&Packet::constant_plane(parent, 1400.)?, 32)?;
        app.shown = vec![old.clone()];
        app.wanted = vec![missing, ready];
        app.loading = true;
        app.packets
            .insert(ready, Arc::new(Packet::constant_plane(ready, 1500.)?));

        assert!(app.camera.may_be_visible(shared_data::bounds(ready)));
        assert!(!app.scene()?);
        assert_eq!(app.shown[0].key, ready);
        assert!(app.shown[0].n > 32);
        assert!(Arc::ptr_eq(&app.local_background[0], &old));
        assert!(app.local_gpu.is_empty());
        Ok(())
    }

    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn observer_shows_ready_front_lod_while_another_tile_is_missing() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let parent = (12, 3610, 1600);
        let front = (13, 7220, 3200);
        let other = (13, 7220, 3201);
        let old = Packet::constant_plane(parent, 1400.)?;
        app.shown = vec![app.renderer.upload(&old, 32)?];
        let [left, top, right, bottom] = shared_data::bounds(other);
        app.camera.set_observer(
            [(left + right) / 2., (top + bottom) / 2.],
            1502.,
            0.,
            0.,
            0.8,
            [1200., 800.],
        );
        assert!(app.camera.may_be_visible(shared_data::bounds(front)));
        app.animate = false;
        app.wanted = vec![other, front];
        app.packets.insert(front, Arc::new(Packet::constant_plane(front, 1500.)?));
        app.refinement_pending = Some((Instant::now(), 1));

        assert!(!app.scene()?);
        assert_eq!(app.shown[0].key, front);
        assert_eq!(app.local_background[0].key, parent);
        assert!(app.local_gpu.is_empty());

        app.packets.insert(other, Arc::new(Packet::constant_plane(other, 1500.)?));
        assert!(app.scene()?);
        assert!(app.shown.iter().any(|tile| tile.key == front));
        assert!(app.shown.iter().any(|tile| tile.key == other));
        Ok(())
    }

    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn observer_shows_the_next_lod_before_refining_its_grid() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let parent = (12, 3610, 1600);
        let next = (13, 7220, 3200);
        let old = Packet::constant_plane(parent, 1400.)?;
        let new = Packet::constant_plane(next, 1500.)?;
        app.local_background = vec![app.renderer.upload(&old, 32)?];
        assert_eq!(app.displayed_levels(), vec![parent]);
        app.catalog.insert(next, 100);
        app.packets.insert(next, Arc::new(new));
        app.wanted = vec![next];
        app.camera.observer = true;
        app.camera.auto = true;
        app.refinement_pending = Some((Instant::now(), 1));

        assert!(app.scene()?);
        assert_eq!(app.displayed_levels(), vec![parent, next]);
        assert_eq!(app.shown[0].n, 32);
        assert!(app.local_gpu.is_empty(), "中間LODの表示が局所格子の準備を待っている");
        Ok(())
    }

    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn memory_pressure_keeps_background_needed_by_the_incomplete_scene() -> Result<()> {
        let Some(mut app) = app() else {
            return Ok(());
        };
        let field = shared_field::Field {
            depth: 1,
            x: 0,
            y: 0,
        };
        let key = (13, 7220, 3200);
        let whole_tile = (13, 7221, 3200);
        let other = (13, 7222, 3200);
        for (k, n) in [(key, 32), (whole_tile, 32), (other, 16)] {
            let mut tile = app.renderer.upload(&Packet::constant_plane(k, 1500.)?, n)?;
            Arc::get_mut(&mut tile).unwrap().bytes = 200 * 1024 * 1024;
            app.gpu.insert((k, n), tile);
            app.mesh_used
                .insert((k, n, shared_field::Field::default()), Instant::now());
        }
        let _ = app.renderer.state.device.poll(eframe::wgpu::Maintain::Wait);
        let preparing = preparing_meshes([
            (key, field, 128),
            (whole_tile, shared_field::Field::default(), 128),
        ]);
        app.trim_gpu_cache(&preparing);
        for needed in [key, whole_tile] {
            assert!(
                app.gpu.contains_key(&(needed, 32)),
                "準備途中の背景が毎回消されるとGPU準備が完了しない: {needed:?}"
            );
        }
        assert!(app.gpu.len() < 3, "未使用のメッシュは整理する");
        Ok(())
    }

    #[test]
    #[cfg_attr(
        not(feature = "gpu-tests"),
        ignore = "実機GPUでの描画検査。--features gpu-tests -- --test-threads=1で実行する"
    )]
    fn memory_pressure_evicts_oldest_unused_mesh_only() {
        let Some(mut app) = app() else {
            eprintln!("GPUがないためGPU試験を省略します");
            return;
        };
        let now = Instant::now();
        for i in 0..3 {
            let key = (13, 7220 + i, 3200);
            let mut tile = app
                .renderer
                .upload(&Packet::constant_plane(key, 1500.).unwrap(), 1)
                .unwrap();
            Arc::get_mut(&mut tile).unwrap().bytes = 200 * 1024 * 1024;
            app.gpu.insert((key, 1), tile);
            app.mesh_used.insert(
                (key, 1, shared_field::Field::default()),
                now - Duration::from_secs(30 - i as u64 * 10),
            );
        }
        let _ = app.renderer.state.device.poll(eframe::wgpu::Maintain::Wait);
        app.trim_gpu_cache(&HashSet::new());
        assert!(!app.gpu.contains_key(&((13, 7220, 3200), 1)));
        assert!(app.gpu.contains_key(&((13, 7221, 3200), 1)));
        assert!(app.gpu.contains_key(&((13, 7222, 3200), 1)));
    }
}

#[cfg(test)]
mod local_slope_gpu_tests;
