//! 写真上の空と山の境界を地形の全周稜線に合わせる。
use crate::{Observer, photos};
use anyhow::{Result, ensure};
use eframe::egui;
use std::{f64::consts::TAU, sync::mpsc};
use yamamuki_terrain_view::TerrainView;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Camera {
    heading: f64,
    pitch: f64,
    roll: f64,
    fov: f64,
    panorama_aspect: f64,
}

// 円筒の周長を超えない範囲で、既存の縦画角に換算して保存する。
pub fn max_fov(aspect: f64) -> f64 {
    if aspect > 0. {
        (2. * (std::f64::consts::PI / aspect).atan()).min(100f64.to_radians())
            .max(crate::OBSERVER_MIN_FOV_DEGREES.to_radians())
    } else {
        100f64.to_radians()
    }
}

impl Camera {
    fn read(observer: &Observer, rotation: f32) -> Self {
        Self {
            heading: -observer.yaw,
            pitch: observer.pitch,
            // 照合時は写真の点を地形の座標へ逆回転する。
            roll: -f64::from(rotation).to_radians(),
            fov: observer.fov,
            panorama_aspect: observer.panorama_aspect,
        }
    }
    fn apply(self, observer: &mut Observer, rotation: &mut f32) {
        observer.yaw = -self.heading;
        observer.pitch = self.pitch;
        observer.fov = self.fov;
        *rotation = -self.roll.to_degrees() as f32;
    }
    // 画像の点からカメラの回転を逆算し、真北からの方角と仰角を得る。
    fn ray(self, [x, y]: [f64; 2]) -> (f64, f64) {
        let t = (self.fov / 2.).tan();
        let (s, c) = self.roll.sin_cos();
        let right = (x * c + y * s) * t;
        let up = (y * c - x * s) * t;
        if self.panorama_aspect > 0. {
            return (self.heading + right, (up - self.pitch.tan()).atan());
        }
        let (s, c) = self.pitch.sin_cos();
        let forward = c + up * s;
        (
            self.heading + right.atan2(forward),
            (up * c - s).atan2(forward.hypot(right)),
        )
    }
}

pub mod evaluate;
mod position;
mod preview;
use position::{Pose, Range, Terrain};
pub use preview::Preview;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct Job {
    rx: mpsc::Receiver<Result<Vec<Pose>>>,
    cancel: Arc<AtomicBool>,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub struct Alignment {
    job: Option<Job>,
    candidates: Vec<Pose>,
    before: Option<Pose>,
    message: String,
    eye: Option<([f64; 2], f64)>,
    range: Range,
}

impl Alignment {
    pub fn cancel_pending(&mut self) {
        if self.job.is_some() {
            self.reset();
        }
    }

    fn reset(&mut self) {
        *self = Self {
            range: self.range,
            ..Default::default()
        };
    }

    fn apply(
        &mut self,
        index: Option<usize>,
        observer: &mut Observer,
        overlay: &mut photos::Overlay,
    ) {
        let Some(before) = self.before else {
            return;
        };
        let pose = index.map_or(before, |i| self.candidates[i]);
        if overlay.offset != pose.offset || observer.height() != pose.height {
            overlay.set_eye(observer, pose.offset, pose.height);
        }
        pose.camera.apply(observer, &mut overlay.roll);
        overlay.applied_candidate(observer, index.is_some());
        self.eye = Some((observer.world, observer.height()));
        self.message = match index {
            None => "照合前に戻しました。".into(),
            Some(i) => format!(
                "候補 {}　東 {:+.0} m　北 {:+.0} m　標高 {:+.0} m　稜線のずれ（外れ値の影響を抑えた値）{:.2}%",
                i + 1,
                pose.offset[0] - before.offset[0],
                pose.offset[1] - before.offset[1],
                pose.height - before.height,
                pose.error * 100.
            ),
        };
    }

    fn receive(
        &mut self,
        list: Vec<Pose>,
        observer: &mut Observer,
        overlay: &mut photos::Overlay,
        history: &mut crate::photo_view::History,
    ) {
        self.candidates = list;
        if history.manual_active(&overlay.source, overlay.location) {
            let best = self.candidates[0];
            let current = history[&overlay.source];
            let value = crate::photo_view::Calibration {
                offset: best.offset,
                height: best.height,
                yaw: -best.camera.heading,
                pitch: best.camera.pitch,
                fov: best.camera.fov,
                roll: -best.camera.roll.to_degrees() as f32,
                ..current
            };
            history.automatic(overlay.source.clone(), value, overlay.location);
            self.message = if current == value {
                "自動結果は手動設定と同じです。"
            } else {
                "手動設定を表示中です。「自動結果を使う」か候補を選んでください。"
            }.into();
        } else if self
            .before
            .is_some_and(|p| p.camera == Camera::read(observer, overlay.roll))
        {
            self.apply(Some(0), observer, overlay);
        } else {
            self.message = "稜線を見比べて候補を選んでください。".into();
        }
    }

    pub fn controls(
        &mut self,
        ui: &mut egui::Ui,
        terrain: Option<&TerrainView>,
        observer: &mut Observer,
        overlay: &mut photos::Overlay,
        history: &mut crate::photo_view::History,
    ) {
        let eye = (observer.world, observer.height());
        if self.eye.is_some_and(|old| old != eye) || terrain.is_none() {
            self.reset();
        }
        if let Some(job) = &self.job {
            match job.rx.try_recv() {
                Ok(result) => {
                    self.job = None;
                    match result {
                        Ok(list) => {
                            self.receive(list, observer, overlay, history);
                        }
                        Err(e) => self.message = e.to_string(),
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.job = None;
                    self.message = "照合を中断しました".into();
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        ui.horizontal_wrapped(|ui| {
            if self.job.is_some() {
                ui.spinner();
                ui.label("写真と地形の稜線を照合中…");
                if ui.button("中止").clicked() {
                    self.reset();
                }
                return;
            }
            if terrain.is_some() {
                ui.checkbox(&mut self.range.enabled, "撮影地点と標高も自動補正");
                if self.range.enabled {
                    ui.label("東西・南北 ±");
                    ui.add(
                        egui::DragValue::new(&mut self.range.horizontal)
                            .range(0..=100)
                            .suffix(" m"),
                    );
                    ui.label("標高 ±");
                    ui.add(
                        egui::DragValue::new(&mut self.range.vertical)
                            .range(0..=200)
                            .suffix(" m"),
                    );
                }
            }
            if ui
                .add_enabled(terrain.is_some(), egui::Button::new("自動位置合わせ"))
                .on_disabled_hover_text("地形を開いて表示してください")
                .clicked()
                && let Some(terrain) = terrain
            {
                overlay.begin_alignment(history);
                let data = terrain.photo_terrain(eye.0, eye.1);
                let before = Pose {
                    camera: Camera::read(observer, overlay.roll),
                    offset: overlay.offset,
                    height: eye.1,
                    error: 0.,
                    peak_loss: 0.,
                    detail: 0.,
                };
                let path = overlay.source.clone();
                let photo = overlay.preview.photo.clone();
                let heading=overlay.recorded_heading;
                let fov=overlay.recorded_fov;
                let origin = overlay.world;
                let range = self.range;
                let ctx = ui.ctx().clone();
                let (tx, rx) = mpsc::channel();
                let cancel = Arc::new(AtomicBool::new(false));
                self.reset();
                self.job = Some(Job {
                    rx,
                    cancel: cancel.clone(),
                });
                self.before = Some(before);
                self.eye = Some(eye);
                std::thread::spawn(move || {
                    let result = (|| {
                        let trace = photo.extract(&path)?;
                        ensure!(trace.enough(), "自動照合に必要な長さの稜線がありません。「稜線を確認」で抽出結果を確認してください。");
                        match_photo(trace,&data,origin,before,range,(heading,fov),&||cancel.load(Ordering::Relaxed))
                    })();
                    let _ = tx.send(result);
                    ctx.request_repaint();
                });
            }
            for i in 0..self.candidates.len() {
                let heading = self.candidates[i]
                    .camera
                    .heading
                    .to_degrees()
                    .rem_euclid(360.);
                if ui
                    .button(format!("候補 {}　{heading:.1}°　標高 {:.0} m", i + 1, self.candidates[i].height))
                    .clicked()
                {
                    self.apply(Some(i), observer, overlay);
                }
            }
            if !self.candidates.is_empty() && ui.button("照合前に戻す").clicked() {
                self.apply(None, observer, overlay);
            }
            if !self.message.is_empty() {
                ui.label(&self.message);
            }
        });
    }
}

mod detect;
mod foreground;

pub fn vertical_fov(mm: u16, aspect: f64) -> f64 {
    2. * (36f64.hypot(24.) / (2. * f64::from(mm) * aspect.hypot(1.))).atan()
}

pub struct BatchPhoto {
    pub path: std::path::PathBuf,
    pub coordinates: [f64; 2],
    pub exif: Option<[f64; 2]>,
    pub altitude: Option<f64>,
    pub heading: Option<f64>,
    pub focal: Option<u16>,
    pub panorama: bool,
}

impl BatchPhoto {
    pub fn align(
        &self,
        terrain: &mut yamamuki_terrain_view::PhotoTerrain,
        stop: &AtomicBool,
    ) -> Result<crate::photo_view::Calibration> {
        Ok(self.align_candidates(terrain, stop)?[0])
    }

    fn align_candidates(
        &self,
        terrain: &mut yamamuki_terrain_view::PhotoTerrain,
        stop: &AtomicBool,
    ) -> Result<Vec<crate::photo_view::Calibration>> {
        let photo = preview::Photo::default();
        let trace = photo.extract(&self.path)?;
        ensure!(trace.enough(), "照合できる稜線が足りません");
        let [lat, lon] = self.coordinates;
        let world = crate::points::project(lat, lon);
        let (data, height) = terrain.load(
            world,
            self.altitude,
            crate::DEFAULT_OBSERVER_EYE_OFFSET,
            stop,
        )?;
        let fov = self.focal.map(|mm| vertical_fov(mm, trace.aspect()));
        let before = Pose {
            camera: Camera {
                panorama_aspect: if self.panorama { trace.aspect() } else { 0. },
                heading: self.heading.unwrap_or(0.),
                pitch: 0.,
                roll: 0.,
                fov: crate::DEFAULT_OBSERVER_FOV,
            },
            height,
            offset: [0.; 2],
            error: 0.,
            peak_loss: 0.,
            detail: 0.,
        };
        let poses = match_photo(
            trace,
            &data,
            world,
            before,
            Range::default(),
            (self.heading, fov),
            &|| stop.load(Ordering::Relaxed),
        )?;
        ensure!(!poses.is_empty(), "照合候補がありません");
        Ok(poses.into_iter().map(|best| crate::photo_view::Calibration {
            coordinates: self.coordinates,
            exif: self.exif,
            offset: best.offset,
            height: best.height,
            yaw: -best.camera.heading,
            pitch: best.camera.pitch,
            fov: best.camera.fov,
            roll: -best.camera.roll.to_degrees() as f32,
            aligned: true,
        }).collect())
    }
}

// 高さがたまたま近いだけの別の山並みを区別する。写真の高さの 0.1% を
// 目安に、両端の位置とその間の高低差がそろっている区間を数える。
fn detail_support(points: &[[f64; 2]], line: &[f64], c: Camera) -> f64 {
    let scale = 2. * (c.fov / 2.).tan();
    let residuals: Vec<_> = points.iter().map(|&p| {
        let (a, el) = c.ray(p);
        (sample(line, a) - el) / scale
    }).collect();
    let weight = |r: f64| 1. / (1. + (r / 0.001).powi(2));
    let mut sum = 0.;
    let mut count = 0;
    for step in [points.len() / 64, points.len() / 24] {
        if step == 0 { continue; }
        for i in step..points.len() {
            let (a, b) = (residuals[i - step], residuals[i]);
            count += 1;
            if a.is_finite() && b.is_finite() {
                sum += (weight(a) * weight(b) * weight(a - b)).cbrt();
            }
        }
    }
    sum / count.max(1) as f64
}

fn ground_start(height: f64, ground: Option<f64>, range: Range) -> Option<f64> {
    if !range.enabled || range.vertical == 0 {
        return None;
    }
    let delta = (ground? + crate::DEFAULT_OBSERVER_EYE_OFFSET - height)
        .clamp(-f64::from(range.vertical), f64::from(range.vertical));
    (delta.abs() >= 5.).then_some(height + delta)
}

// 左右の斜面より高い部分を重視する。木の先端など 1 点の誤検出で
// 決まらないよう重みは最大 7 倍、ずれは写真の高さの 0.2% で損失の半分とする。
fn peak_score(points: &[[f64; 2]], line: &[f64], c: Camera) -> f64 {
    let mut loss = 0.;
    let mut total = 0.;
    let t = (c.fov / 2.).tan();
    let span = (points.len() / 28).max(1);
    for (i, &p) in points
        .iter()
        .enumerate()
        .step_by((points.len() / 240).max(1))
    {
        let (angle, el) = c.ray(p);
        let d = sample(line, angle) - el;
        let left = points[i.saturating_sub(span)];
        let right = points[(i + span).min(points.len() - 1)];
        let prominence = (p[1] - 0.5 * (left[1] + right[1])).max(0.);
        let weight = 1. + (prominence * 280.).min(6.);
        let r = d / (2. * t);
        loss += weight
            * if r.is_finite() {
                r * r / (r * r + 0.002f64.powi(2))
            } else {
                1.
            };
        total += weight;
    }
    if total > 0. { loss / total } else { 1. }
}
// 標高が変わると、似た山並みでも画角、上下、回転の最適な組み合わせが変わる。
// 地表付近で見つけた方角から、元の視点標高でもう一度山頂を合わせる。
fn refit_peaks(points: &[[f64; 2]], sky: &[f64], c: Camera) -> (f64, Camera) {
    let mut best = (f64::INFINITY, c);
    for f in -3..=3 {
        let base = Camera {
            fov: (c.fov * (1. + f as f64 * 0.025)).clamp(
                crate::OBSERVER_MIN_FOV_DEGREES.to_radians(),
                max_fov(c.panorama_aspect),
            ),
            ..c
        };
        let (_, mut cam) = fit(points, sky, base, 2);
        let mut score = peak_score(points, sky, cam);
        for step in [0.012, 0.006, 0.003, 0.0015, 0.00075, 0.000375] {
            let old = cam;
            for i in -1..=1 {
                for j in -1..=1 {
                    for k in -1..=1 {
                        let next = Camera {
                            heading: old.heading + i as f64 * step * old.fov,
                            pitch: (old.pitch + j as f64 * step * old.fov * 0.5).clamp(-1.45, 1.45),
                            roll: (old.roll + k as f64 * step).clamp(-0.35, 0.35),
                            ..old
                        };
                        let v = peak_score(points, sky, next);
                        if v < score {
                            score = v;
                            cam = next;
                        }
                    }
                }
            }
        }
        if score < best.0 {
            best = (score, cam);
        }
    }
    best
}

fn match_photo(
    trace: &preview::Trace,
    data: &yamamuki_terrain_view::TerrainSkyline,
    origin: [f64; 2],
    before: Pose,
    range: Range,
    hints: (Option<f64>, Option<f64>),
    cancelled: &impl Fn() -> bool,
) -> Result<Vec<Pose>> {
    ensure!(!cancelled(), "照合を中止しました");
    let points = &trace.points;
    let ((line, distances, layers), heights) = data.alignment_layers();
    let evidence = Evidence {
        photo: &trace.inner,
        terrain: &layers,
        heading: hints.0,
        fov: hints.1,
    };
    let world = photos::adjusted_world(origin, before.offset);
    let foreground = |layers: &[Vec<f64>], height| {
        foreground::candidate(
            &trace.inner,
            trace.aspect(),
            layers,
            hints.1.unwrap_or(before.camera.fov),
            Pose { height, ..before },
            cancelled,
        )
    };
    let mut ridge = foreground(&layers, before.height);
    let mut poses = Vec::new();
    // 視点が高すぎると、手前の山頂が空との境界から消える。
    // 元の方角候補に絞り込む前に、地表付近でも全方位を独立に照合する。
    if let Some(height) = ground_start(before.height, data.ground(world), range) {
        ensure!(!cancelled(), "照合を中止しました");
        let (sky, _, near) = data.layers_at(world, height);
        if let Some(found) = foreground(&near, height)
            && ridge.as_ref().is_none_or(|r| found.0 > r.0)
        {
            ridge = Some(found);
        }
        let alt = Evidence {
            terrain: &near,
            ..evidence
        };
        if let Ok(cameras) = search(points, &sky, before.camera, &alt) {
            for camera in cameras {
                let error = alt.combined(fit(points, &sky, camera, 0).0, camera, &near, 240);
                poses.push(Pose {
                    camera,
                    height,
                    error,
                    peak_loss: peak_score(points, &sky, camera),
                    detail: detail_support(points, &sky, camera),
                    ..before
                });
                ensure!(!cancelled(), "照合を中止しました");
                let (peak_loss, camera) = refit_peaks(points, &line, camera);
                let error =
                    evidence.combined(fit(points, &line, camera, 0).0, camera, &layers, 240);
                if error.is_finite() && error <= 0.016 {
                    poses.push(Pose {
                        camera,
                        error,
                        peak_loss,
                        detail: detail_support(points, &line, camera),
                        ..before
                    });
                }
            }
        }
    }
    ensure!(!cancelled(), "照合を中止しました");
    let cameras = match search(points, &line, before.camera, &evidence) {
        Ok(cameras) => cameras,
        Err(e) if poses.is_empty() && ridge.is_none() => return Err(e),
        Err(_) => Vec::new(),
    };
    let mut terrain = Terrain {
        data,
        origin,
        line: &line,
        distances: &distances,
        range,
        ground: Default::default(),
    };
    let mut starts = Vec::new();
    let first = poses.len();
    for camera in cameras {
        ensure!(!cancelled(), "照合を中止しました");
        let error = evidence.combined(fit(points, &line, camera, 0).0, camera, &layers, 240);
        let start = Pose {
            camera,
            error,
            peak_loss: peak_score(points, &line, camera),
            detail: detail_support(points, &line, camera),
            ..before
        };
        starts.push(start);
        poses.push(terrain.adjust(points, &evidence, start, cancelled));
    }
    if let Some(heights) = heights
        && !starts.is_empty()
    {
        terrain.adjust_height(
            points,
            &evidence,
            &starts,
            &mut poses[first..],
            |dz| heights.at(dz),
            cancelled,
        );
    }
    // 山頂の一致度と全体のずれを併用し、標高を大きく動かすにはより強い一致を求める。
    let rank = |p: &Pose| {
        let shift = (p.height - before.height).abs();
        // 地表の高さで別の山並みが見つかった場合だけ、高さの取り違えに注意する。
        // 同じ山並みの中での標高の微調整には従来の小さな補正を使う。
        let height_cost = if first > 0 {
            0.004 * (shift / 50.).powi(2).min(1.)
        } else {
            0.0004 * (shift / 100.).powi(2)
        };
        p.error + evidence.prior(p.camera) + 0.03 * p.peak_loss + height_cost
    };
    poses.sort_by(|a, b| rank(a).total_cmp(&rank(b)));
    // 空との境界にある山頂がよく合うときは、その方角を優先する。
    if let Some((_, candidate)) = ridge {
        let index = usize::from(poses.first().is_some_and(|p| {
            p.peak_loss <= 0.60
                || (evidence.heading.is_some()
                    && evidence.prior(candidate.camera) > evidence.prior(p.camera) + 0.004)
        }));
        poses.insert(index, candidate);
    }
    poses.dedup_by(|a, b| {
        (a.camera.heading - b.camera.heading).cos() > 0.99995
            && (a.camera.pitch - b.camera.pitch).abs() < 0.005
            && (a.camera.fov - b.camera.fov).abs() < 0.01
            && (a.height - b.height).abs() < 2.
    });
    keep_directions(&mut poses, evidence.heading, |p| p.camera);
    // 細部まで連続して重なる区間が多いときだけ、別方向の候補を繰り上げる。
    if let Some(top) = poses.first() {
        let score = |p: &Pose| rank(p) - 0.08 * p.detail;
        if let Some((i, _)) = poses.iter().enumerate()
            .filter(|(_, p)| p.detail >= 0.35 && p.detail > top.detail + 0.04
                && (p.camera.heading - top.camera.heading).cos() < 0.9
                && score(p) < score(top))
            .min_by(|a, b| score(a.1).total_cmp(&score(b.1)))
        {
            poses[..=i].rotate_right(1);
        }
    }
    Ok(poses)
}

fn quadrant(heading: f64, base: f64) -> usize {
    ((heading - base) / (TAU / 4.) + 0.5).floor().rem_euclid(4.) as usize
}

// 得点順の先頭を保ち、異なる向きの候補を先に残す。空いた枠は次点で埋める。
fn keep_directions<T>(items: &mut Vec<T>, base: Option<f64>, camera: impl Fn(&T) -> Camera) {
    let Some(base) = base else {
        items.truncate(3);
        return;
    };
    let mut seen = [false; 4];
    let mut rest = Vec::new();
    let mut best = Vec::new();
    for item in items.drain(..) {
        let index = quadrant(camera(&item).heading, base);
        if !seen[index] {
            seen[index] = true;
            best.push(item);
            if best.len() == 4 {
                break;
            }
        } else if rest.len() < 3 {
            rest.push(item);
        }
    }
    best.extend(rest.into_iter().take(4 - best.len()));
    *items = best;
}

#[derive(Default)]
struct Evidence<'a> {
    photo: &'a [detect::Line],
    terrain: &'a [Vec<f64>],
    heading: Option<f64>,
    fov: Option<f64>,
}

impl Evidence<'_> {
    // 方角と焦点距離には誤差があるので、探索の範囲は狭めない。
    fn prior(&self, c: Camera) -> f64 {
        // 機種や縦横によらず、撮影方角から 90° ごとに同じ重みで評価する。
        let yaw = self.heading.map_or(0., |a| {
            let (sin, cos) = (a - c.heading).sin_cos();
            let similarity = sin.abs().max(cos.abs());
            let scale = if c.panorama_aspect > 0. { 0.45 } else { 0.35 };
            // 小さな磁気の乱れには寛容にし、どの向きからも遠い候補は慎重に選ぶ。
            0.014 * ((1. - similarity) / (scale * scale)).min(1.).powi(2)
        });
        let zoom = self
            .fov
            .map_or(0., |a| ((a / c.fov).ln().abs() * 0.009).min(0.016));
        let tilt = if self.heading.is_some() {
            (c.roll.abs() * 0.05).min(0.007)
        } else {
            0.
        };
        yaw + zoom + tilt
    }

    // 手前の稜線は雲や木で途切れる。対応する地形がない点の影響には上限を設ける。
    fn inner_error(&self, c: Camera, terrain: &[Vec<f64>], budget: usize) -> Option<f64> {
        if self.photo.is_empty() || terrain.is_empty() {
            return None;
        }
        let n = terrain.len();
        let mut sum = 0.;
        let mut count = 0;
        let scale = 2. * (c.fov / 2.).tan();
        // 線が少ない場合は均等に割り当て、多い場合は全体から間引く。
        let per_line = budget.div_ceil(self.photo.len().min(4)).max(4);
        let step = if self.photo.len() <= 4 {
            1
        } else {
            (self.photo.iter().map(Vec::len).sum::<usize>() / budget).max(1)
        };
        for path in self.photo {
            // 長い誤検出が多数の短い尾根を圧倒しないよう、線ごとの寄与を制限する。
            let stride = step.max(path.len().div_ceil(per_line));
            for &point in path.iter().step_by(stride) {
                let (bearing, el) = c.ray(point);
                let i = ((bearing / TAU).rem_euclid(1.) * n as f64).round() as usize % n;
                let mut best = 0.013f64;
                for &h in &terrain[i] {
                    best = best.min((el - h).abs() / scale);
                }
                sum += best;
                count += 1;
            }
        }
        (count > 0).then(|| sum / count as f64)
    }

    fn combined(&self, sky: f64, c: Camera, terrain: &[Vec<f64>], budget: usize) -> f64 {
        match self.inner_error(c, terrain, budget) {
            None => sky,
            Some(inner) => 0.65 * sky + 0.35 * inner,
        }
    }

    fn refine(
        &self,
        points: &[[f64; 2]],
        line: &[f64],
        terrain: &[Vec<f64>],
        mut camera: Camera,
    ) -> (f64, Camera) {
        let error = |c| self.combined(fit(points, line, c, 0).0, c, terrain, 240);
        let mut best = error(camera);
        if !self.photo.is_empty() {
            for step in [0.008, 0.004, 0.002, 0.001, 0.0005] {
                for axis in 0..4 {
                    let base = camera;
                    for sign in [-1., 1.] {
                        let mut c = base;
                        let shift = sign * step;
                        match axis {
                            0 => c.heading += shift * c.fov,
                            1 => c.pitch = (c.pitch + shift * c.fov).clamp(-1.45, 1.45),
                            2 => c.roll = (c.roll + shift).clamp(-0.35, 0.35),
                            _ => {
                                c.fov = (c.fov * (1. + shift)).clamp(
                                    crate::OBSERVER_MIN_FOV_DEGREES.to_radians(),
                                    max_fov(c.panorama_aspect),
                                )
                            }
                        }
                        let score = error(c);
                        if score < best {
                            best = score;
                            camera = c;
                        }
                    }
                }
            }
        }
        (best, camera)
    }
}

fn sample(line: &[f64], angle: f64) -> f64 {
    let x = (angle / TAU).rem_euclid(1.) * line.len() as f64;
    let i = x as usize % line.len();
    let a = line[i];
    let b = line[(i + 1) % line.len()];
    a + (b - a) * x.fract()
}

// 左右に分散した点で傾きの中央値を求める。画面の端に木がまとまって
// 写っていても、最初の回転補正がそちらへ引っ張られにくい。
fn initial_tilt(points: &[[f64; 2]], line: &[f64], camera: Camera, t: f64) -> (f64, f64) {
    const N: usize = 11;
    fn median(xs: &mut [f64]) -> f64 {
        *xs.select_nth_unstable_by(xs.len() / 2, f64::total_cmp).1
    }
    let mut samples = [[0.; 2]; N];
    let mut n = 0;
    for i in 0..N {
        let p = points[(2 * i + 1) * points.len() / (2 * N)];
        let (a, e) = camera.ray(p);
        let d = sample(line, a) - e;
        if d.is_finite() {
            samples[n] = [p[0] * t, d];
            n += 1;
        }
    }
    if n < 3 {
        return (0., 0.);
    }
    let mut slopes = [0.; N];
    let mut buf = [0.; N];
    for (i, &[x, y]) in samples[..n].iter().enumerate() {
        let mut k = 0;
        for &[u, v] in &samples[..n] {
            if (x - u).abs() > 1e-8 {
                buf[k] = (y - v) / (x - u);
                k += 1;
            }
        }
        if k > 0 {
            slopes[i] = median(&mut buf[..k]);
        }
    }
    let slope = median(&mut slopes[..n]);
    for (i, &[x, y]) in samples[..n].iter().enumerate() {
        buf[i] = y - slope * x;
    }
    (median(&mut buf[..n]), slope)
}

// 写真の高さを 1 としてずれを測る。大きく外れた点にも一定の不一致を
// 計上し、一部分だけ合う候補が有利にならないようにする。
fn fit(points: &[[f64; 2]], line: &[f64], mut camera: Camera, iterations: usize) -> (f64, Camera) {
    let t = (camera.fov / 2.).tan();
    if points.is_empty() || line.is_empty() {
        return (f64::INFINITY, camera);
    }
    if iterations > 0 {
        let (offset, slope) = initial_tilt(points, line, camera, t);
        camera.pitch = (camera.pitch - offset).clamp(-1.45, 1.45);
        camera.roll = (camera.roll - slope).clamp(-0.35, 0.35);
    }
    for remaining in (0..iterations.max(1)).rev() {
        let final_pass = remaining == 0;
        let (mut n, mut sw, mut sx, mut sy, mut xx, mut xy, mut error) =
            (0, 0., 0., 0., 0., 0., 0.);
        let mut close = 0;
        for &p in points {
            let (angle, el) = camera.ray(p);
            let d = sample(line, angle) - el;
            if !d.is_finite() {
                continue;
            }
            n += 1;
            let r = d / (2. * t);
            if final_pass {
                error += r.abs().min(0.024);
                close += usize::from(r.abs() <= 0.015);
            } else {
                let weight = 1. / (1. + (r / 0.012).powi(2));
                let x = p[0] * t;
                sw += weight;
                sx += weight * x;
                sy += weight * d;
                xx += weight * x * x;
                xy += weight * x * d;
            }
        }
        let coverage = n as f64 / points.len() as f64;
        if coverage < 0.85 {
            return (f64::INFINITY, camera);
        }
        if final_pass {
            // わずかな部分だけで一致した候補は最終採点で除外する。
            if iterations == 0 && close * 2 < points.len() {
                return (f64::INFINITY, camera);
            }
            return (error / n as f64 + 0.04 * (1. - coverage), camera);
        }
        let slope = (xy - sx * sy / sw) / (xx - sx * sx / sw).max(1e-10);
        camera.pitch = (camera.pitch - (sy - slope * sx) / sw).clamp(-1.45, 1.45);
        camera.roll = (camera.roll - slope).clamp(-0.35, 0.35);
    }
    unreachable!()
}

// 片側の木などに引っ張られて地形が傾く場合に備え、水平のまま上下を合わせる。
// 各点が示す上下のずれの中央値を使い、仰角の変化に伴う方角のずれも再計算する。
fn level_seeds(coarse: &[[f64; 2]], line: &[f64], evidence: &Evidence<'_>) -> Vec<Camera> {
    let (Some(a), Some(fov)) = (evidence.heading, evidence.fov) else {
        return Vec::new();
    };
    let mut level = Vec::new();
    let min = crate::OBSERVER_MIN_FOV_DEGREES.to_radians();
    let max = max_fov(0.);
    let mut offsets = Vec::with_capacity(coarse.len());
    for axis in [0., TAU / 4., -TAU / 4., TAU / 2.] {
        for degrees in -30..=30 {
            for scale in [0.9, 1., 1.1] {
                let mut c = Camera {
                    heading: a + axis + f64::from(degrees).to_radians(),
                    fov: (fov * scale).clamp(min, max),
                    pitch: 0.,
                    roll: 0.,
                    panorama_aspect: 0.,
                };
                for _ in 0..2 {
                    offsets.clear();
                    for &p in coarse {
                        let (angle, el) = c.ray(p);
                        let delta = el - sample(line, angle);
                        if delta.is_finite() {
                            offsets.push(delta);
                        }
                    }
                    if offsets.is_empty() {
                        break;
                    }
                    let mid = offsets.len() / 2;
                    c.pitch = (c.pitch + *offsets.select_nth_unstable_by(mid, f64::total_cmp).1)
                        .clamp(-1.45, 1.45);
                }
                let error = fit(coarse, line, c, 0).0;
                if error.is_finite() {
                    level.push((error + evidence.prior(c), c));
                }
            }
        }
    }
    level.sort_by(|a, b| a.0.total_cmp(&b.0));
    level.into_iter().take(12).map(|(_, camera)| camera).collect()
}

fn search(
    points: &[[f64; 2]],
    line: &[f64],
    initial: Camera,
    evidence: &Evidence<'_>,
) -> Result<Vec<Camera>> {
    let coarse: Vec<_> = points
        .iter()
        .step_by((points.len() / 48).max(1))
        .copied()
        .collect();
    let mean = coarse.iter().map(|p| p[1]).sum::<f64>() / coarse.len() as f64;
    let center = coarse.iter().map(|p| p[0]).sum::<f64>() / coarse.len() as f64;
    let slope = coarse
        .iter()
        .map(|p| (p[1] - mean) * (p[0] - center))
        .sum::<f64>()
        / coarse.iter().map(|p| (p[0] - center).powi(2)).sum::<f64>();
    let variation = (coarse
        .iter()
        .map(|p| (p[1] - mean - slope * (p[0] - center)).powi(2))
        .sum::<f64>()
        / coarse.len() as f64)
        .sqrt()
        / 2.;
    ensure!(
        variation > 0.004,
        "稜線の起伏が小さいため、手動で合わせてください"
    );
    let mut seeds = Vec::new();
    let min = crate::OBSERVER_MIN_FOV_DEGREES.to_radians();
    let aspect = initial.panorama_aspect;
    let max = max_fov(aspect);
    // パノラマでは狭い画角の地形の一部分が偶然一致しやすい。
    let min = if aspect > 0. { min.max(2. * (60f64.to_radians() / (2. * aspect)).atan()).min(max) } else { min };
    let steps = if aspect > 0. { 120 } else { 30 };
    for fov in (0..=steps)
        .map(|i| if aspect > 0. {
            (2. * ((60. + 2.5 * i as f64).to_radians() / (2. * aspect)).atan()).clamp(min, max)
        } else { (min * 1.125f64.powi(i)).min(max) })
        .chain([initial.fov.clamp(min, max), max])
        .chain(evidence.fov.map(|a| a.clamp(min, max)))
    {
        // 90° ずつずらしたときも同じ刻みで候補を比較できるようにする。
        let count = (TAU / (fov / 36.)).ceil().clamp(360., 2400.) as usize;
        let count = if evidence.heading.is_some() { count.next_multiple_of(4) } else { count };
        for i in 0..count {
            let heading = initial.heading + TAU * i as f64 / count as f64;
            let (score, camera) = fit(
                &coarse,
                line,
                Camera {
                    panorama_aspect: aspect,
                    heading,
                    fov,
                    pitch: 0.,
                    roll: 0.,
                },
                2,
            );
            if score.is_finite() {
                let error = evidence.combined(score, camera, evidence.terrain, 32);
                seeds.push((error + evidence.prior(camera), camera, error));
            }
        }
    }
    ensure!(
        !seeds.is_empty(),
        "地形の読み込みを待つか、撮影地点の周辺を含む地形を開いてください"
    );
    seeds.sort_by(|a, b| a.0.total_cmp(&b.0));
    // 一方向の候補だけで精密照合の枠が埋まらないようにする。
    // 残りの枠には、方角が誤っていても稜線だけで上位に来る候補を入れる。
    let mut selected = Vec::new();
    if let Some(a) = evidence.heading {
        let mut counts = [0; 4];
        seeds.retain(|&(_, c, _)| {
            let count = &mut counts[quadrant(c.heading, a)];
            if *count >= 10 {
                return true;
            }
            *count += 1;
            selected.push(c);
            false
        });
        seeds.sort_by(|a, b| a.2.total_cmp(&b.2));
    }
    selected.extend(seeds.into_iter().take(60 - selected.len()).map(|s| s.1));
    let mut refined = Vec::new();
    for seed in selected {
        let best = position::refine_camera(
            points,
            line,
            seed,
            &[0.04, 0.02, 0.01, 0.005, 0.0025, 0.00125],
        );
        let (error, camera) = evidence.refine(points, line, evidence.terrain, best.1);
        refined.push((error + evidence.prior(camera), camera));
    }
    // 通常の照合で方角と傾きに無理のない候補があれば、山の形を優先する。
    let reliable = refined.iter().any(|&(rank, c)| {
        let prior = evidence.prior(c);
        prior < 0.012 && c.roll.abs() < 0.10 && rank - prior <= (variation * 0.85).min(0.016)
    });
    if aspect == 0. && !reliable {
        for seed in level_seeds(&coarse, line, evidence) {
            let (error, camera) = evidence.refine(points, line, evidence.terrain, seed);
            refined.push((error + evidence.prior(camera), camera));
        }
    }
    refined.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut result = Vec::<Camera>::new();
    for (rank, camera) in refined {
        let score = rank - evidence.prior(camera);
        // 起伏が小さくても方角と画角がそろい、稜線のずれが小さければ残す。
        let supported = !reliable
            && evidence.heading.is_some()
            && evidence.fov.is_some()
            && evidence.prior(camera) < 0.004
            && score < 0.012;
        if !score.is_finite() || score > 0.016 || (!supported && score > variation * 0.85) {
            continue;
        }
        if result.iter().any(|c| {
            (c.heading - camera.heading).cos() > 0.9998
                && (c.fov - camera.fov).abs() < 0.05 * camera.fov
        }) {
            continue;
        }
        result.push(camera);
    }
    keep_directions(&mut result, evidence.heading, |c| *c);
    ensure!(
        !result.is_empty(),
        "一致する稜線が見つかりません。撮影地点と標高を確認してください"
    );
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_and_restore_keep_camera_and_position_together() -> Result<()> {
        let ctx = egui::Context::default();
        let mut viewer = crate::Viewer::new(&ctx, crate::map::client()?, None);
        let origin = crate::points::project(35., 138.);
        viewer.enter_observer_at(origin, 0., true, None);
        let obs = viewer.observer.as_mut().unwrap();
        let mut overlay = photos::test_overlay(&ctx, origin);
        let before = Pose {
            camera: Camera::read(obs, 0.),
            offset: [0.; 2],
            height: obs.height(),
            error: 0.,
            peak_loss: 0.,
            detail: 0.,
        };
        let corrected = Pose {
            camera: Camera {
                heading: 1.,
                roll: 0.03,
                ..before.camera
            },
            offset: [18., -10.],
            height: 55.,
            error: 0.003,
            peak_loss: 0.,
            detail: 0.,
        };
        let mut alignment = Alignment {
            before: Some(before),
            candidates: vec![corrected],
            ..Default::default()
        };
        let mut history = crate::photo_view::History::default();
        overlay.restore(obs, &history);
        overlay.view.editing = true;
        overlay.begin_alignment(&history);
        alignment.apply(Some(0), obs, &mut overlay);
        overlay.remember(obs, &mut history);
        assert!(history.reviews[&overlay.source].reference.is_none());
        assert_eq!(obs.world, photos::adjusted_world(origin, [18., -10.]));
        assert_eq!(obs.world, overlay.camera_world());
        assert_eq!(obs.height(), 55.);
        assert_eq!(obs.yaw, -1.);
        alignment.apply(None, obs, &mut overlay);
        overlay.remember(obs, &mut history);
        assert!(history.reviews.is_empty());
        assert_eq!(obs.world, origin);
        assert_eq!(obs.height(), before.height);
        assert_eq!(Camera::read(obs, overlay.roll), before.camera);

        // 手動設定があれば、照合完了だけでは視点も保存した表示値も変えない。
        obs.yaw = 0.5;
        overlay.remember(obs, &mut history);
        let manual = history[&overlay.source];
        overlay.begin_alignment(&history);
        alignment.before = Some(Pose { camera: Camera::read(obs, overlay.roll), ..before });
        alignment.receive(vec![corrected], obs, &mut overlay, &mut history);
        overlay.remember(obs, &mut history);
        assert_eq!(obs.yaw, 0.5);
        assert_eq!(obs.world, origin);
        assert!(history[&overlay.source] == manual);
        let latest = history.reviews[&overlay.source].latest.as_ref().unwrap().value;
        assert_eq!(latest.offset, corrected.offset);
        assert_eq!(latest.height, corrected.height);
        alignment.apply(Some(0), obs, &mut overlay);
        overlay.remember(obs, &mut history);
        assert!(history[&overlay.source] == latest);
        assert!(history.reviews[&overlay.source].reference.as_ref().unwrap().manual == manual);
        Ok(())
    }

    #[test]
    fn manual_correction_survives_automatic_retry_and_restart() -> Result<()> {
        use crate::photo_view::History;
        let ctx = egui::Context::default();
        let mut viewer = crate::Viewer::new(&ctx, crate::map::client()?, None);
        let origin = crate::points::project(35., 138.);
        viewer.enter_observer_at(origin, 0., true, None);
        let obs = viewer.observer.as_mut().unwrap();
        let mut overlay = photos::test_overlay(&ctx, origin);
        let mut history = History::default();
        overlay.restore(obs, &history);
        overlay.view.editing = true;
        obs.yaw = 1.;
        overlay.applied_candidate(obs, true);
        overlay.remember(obs, &mut history);
        obs.yaw = 1.1;
        overlay.remember(obs, &mut history);
        obs.yaw = 1.2;
        overlay.remember(obs, &mut history);
        let path = overlay.source.clone();
        let mut retry = history[&path];
        retry.yaw = 1.3;
        history.automatic(path.clone(), retry, overlay.location);
        let mut reopened: History = ron::from_str(&ron::to_string(&history)?)?;
        reopened.reviews = ron::from_str(&ron::to_string(&history.reviews)?)?;
        let reference = reopened.reviews[&path].reference.as_ref().unwrap();
        assert_eq!(reference.manual.yaw, 1.2);
        assert_eq!(reference.original.as_ref().unwrap().value.yaw, 1.);
        assert_eq!(reopened[&path].yaw, 1.2);
        assert_eq!(
            reopened.reviews[&path].latest.as_ref().unwrap().value.yaw,
            1.3
        );
        Ok(())
    }

    #[test]
    fn detail_support_rewards_matching_slopes_and_ignores_missing_data() {
        let camera = Camera { heading: 0., pitch: 0., fov: 1., roll: 0., panorama_aspect: 0. };
        let points: Vec<_> = (-100..=100).map(|x| [x as f64 / 100., 0.]).collect();
        let exact = vec![0.; 720];
        let ripples: Vec<_> = (0..720).map(|i| 0.002 * (i as f64 * 0.5).sin()).collect();
        assert!(detail_support(&points, &exact, camera) > 0.99);
        assert!(detail_support(&points, &ripples, camera) < 0.65);
        assert_eq!(detail_support(&points, &[f64::NAN; 720], camera), 0.);
    }

    #[test]
    fn foreground_breaks_a_tie_between_identical_horizons() {
        let camera = Camera {
            panorama_aspect: 0.,
            heading: 0.,
            pitch: 0.,
            roll: 0.,
            fov: 0.8,
        };
        let inner = vec![
            (0..80)
                .map(|i| [i as f64 / 100. - 0.4, -0.04])
                .collect::<Vec<_>>(),
        ];
        let mut terrain = vec![vec![]; 7200];
        for &p in &inner[0] {
            let (a, e) = camera.ray(p);
            terrain[((a / TAU).rem_euclid(1.) * 7200.).round() as usize % 7200].push(e);
        }
        let evidence = Evidence {
            photo: &inner,
            terrain: &terrain,
            ..Default::default()
        };
        let other = Camera {
            heading: std::f64::consts::PI,
            ..camera
        };
        assert!(
            evidence.combined(0.002, camera, &terrain, 80)
                < evidence.combined(0.002, other, &terrain, 80)
        );
    }

    #[test]
    fn rejects_a_match_supported_by_only_a_small_section() {
        let camera = Camera {
            panorama_aspect: 0.,
            heading: 0.,
            pitch: 0.,
            roll: 0.,
            fov: 1.,
        };
        let points: Vec<_> = (0..100)
            .map(|i| [i as f64 / 50. - 1., if i < 35 { 0. } else { 0.2 }])
            .collect();
        assert!(fit(&points, &[0.; 360], camera, 0).0.is_infinite());
    }

    #[test]
    fn a_long_false_foreground_line_does_not_outvote_several_ridges() {
        let camera = Camera {
            panorama_aspect: 0.,
            heading: 0.,
            pitch: 0.,
            roll: 0.,
            fov: 1.,
        };
        let mut terrain = vec![vec![]; 7200];
        let mut paths = Vec::new();
        for (j, y) in [-0.1, -0.2, -0.3, -0.5].into_iter().enumerate() {
            let len = if j == 3 { 900 } else { 100 };
            let mut path = Vec::new();
            for i in 0..len {
                let p = [i as f64 / 500. - 0.9, y];
                let (a, e) = camera.ray(p);
                let offset = if j == 3 { 3600 } else { 0 };
                let bin = (((a / TAU).rem_euclid(1.) * 7200.).round() as usize + offset) % 7200;
                terrain[bin].push(e);
                path.push(p);
            }
            paths.push(path);
        }
        let ev = Evidence {
            photo: &paths,
            terrain: &terrain,
            ..Default::default()
        };
        let other = Camera {
            heading: TAU / 2.,
            ..camera
        };
        assert!(
            ev.combined(0.002, camera, &terrain, 240) < ev.combined(0.002, other, &terrain, 240)
        );
    }

    #[test]
    fn alternative_height_respects_manual_limits() {
        let mut range = Range::default();
        assert_eq!(ground_start(266., Some(219.), range), Some(221.));
        assert_eq!(ground_start(220., Some(219.), range), None);
        assert_eq!(ground_start(266., None, range), None);
        range.vertical = 20;
        assert_eq!(ground_start(266., Some(219.), range), Some(246.));
        range.vertical = 0;
        assert_eq!(ground_start(266., Some(219.), range), None);
        range.enabled = false;
        range.vertical = 100;
        assert_eq!(ground_start(266., Some(219.), range), None);
    }

    #[test]
    fn strong_terrain_match_can_override_a_wrong_compass_bearing() {
        let evidence = Evidence {
            heading: Some(250f64.to_radians()),
            ..Default::default()
        };
        let recorded = Camera {
            panorama_aspect: 0.,
            heading: evidence.heading.unwrap(),
            pitch: 0.,
            roll: 0.,
            fov: 1.6,
        };
        let north = Camera {
            heading: 356f64.to_radians(),
            ..recorded
        };
        assert!(evidence.prior(recorded) < evidence.prior(north));
        assert!(0.003 + evidence.prior(north) < 0.005 + evidence.prior(recorded));
    }

    #[test]
    fn level_fit_ignores_obstructions_on_one_side() {
        let evidence = Evidence {
            heading: Some(270f64.to_radians()),
            fov: Some(1.),
            ..Default::default()
        };
        let points: Vec<_> = (-20..=20)
            .map(|i| [i as f64 / 20., if i < -10 { 0.7 } else { 0.2 }])
            .collect();
        let line = vec![0.; 360];
        let best = level_seeds(&points, &line, &evidence)[0];
        assert!((best.pitch - (0.2 * 0.5f64.tan()).atan()).abs() < 0.005);
        assert_eq!(best.roll, 0.);
        assert!(level_seeds(&points, &line, &Evidence::default()).is_empty());
        assert!(level_seeds(&points, &[f64::NAN; 360], &evidence).is_empty());
    }

    #[test]
    fn keeps_best_match_for_each_direction_before_similar_alternatives() {
        let mut cameras: Vec<_> = [359., 1., 2., 3., 92., 179., 269.]
            .into_iter()
            .map(|angle: f64| Camera {
                heading: angle.to_radians(),
                pitch: 0.,
                roll: 0.,
                fov: 1.,
                panorama_aspect: 0.,
            })
            .collect();
        let original = cameras.clone();
        keep_directions(&mut cameras, Some(0.), |c| *c);
        assert_eq!(cameras, [original[0], original[4], original[5], original[6]]);
        let mut no_heading = original.clone();
        keep_directions(&mut no_heading, None, |c| *c);
        assert_eq!(no_heading, original[..3]);
        let mut same = original[..4].to_vec();
        keep_directions(&mut same, Some(0.), |c| *c);
        assert_eq!(same, original[..4]);
    }

    #[test]
    fn four_heading_hints_have_equal_weight_across_north() {
        let evidence = Evidence {
            heading: Some(358f64.to_radians()),
            ..Default::default()
        };
        for aspect in [0., 4.] {
            let score = |degrees: f64| evidence.prior(Camera {
                panorama_aspect: aspect,
                heading: degrees.to_radians(),
                pitch: 0.,
                roll: 0.,
                fov: 1.,
            });
            for angle in [-2., 88., 178., 268.] {
                assert!(score(angle) < 1e-12);
                assert!((score(angle + 6.) - score(4.)).abs() < 1e-12);
                assert!(score(angle + 6.) < score(angle + 45.));
            }
        }
    }

    #[test]
    fn mismatch_at_a_peak_costs_more_than_on_a_flat_section() {
        let camera = Camera {
            panorama_aspect: 0.,
            heading: 0.,
            pitch: 0.,
            roll: 0.,
            fov: 1.,
        };
        let mut points: Vec<_> = (-100..=100).map(|i| [i as f64 / 100., 0.]).collect();
        points[100][1] = 0.04;
        let mut line = vec![0.; 7200];
        let missing_peak = peak_score(&points, &line, camera);
        line[0] = camera.ray(points[100]).1;
        assert!(peak_score(&points, &line, camera) < 1e-8);
        // 同じ角度だけ平らな区間の 1 点をずらす。
        let i = (camera.ray(points[160]).0 / TAU * 7200.).floor() as usize;
        line[i] = line[0];
        line[i + 1] = line[0];
        let flat = peak_score(&points, &line, camera);
        assert!(flat > 0. && missing_peak > flat);
        assert_eq!(peak_score(&points, &[f64::NAN; 360], camera), 1.);
    }

    #[test]
    fn blank_sky_has_no_ridge() {
        assert!(detect::extract(&egui::ColorImage::new([200, 120], egui::Color32::WHITE)).is_err());
    }

    #[test]
    fn cylindrical_search_recovers_horizontal_field_across_north() -> Result<()> {
        let line: Vec<_> = (0..7200).map(|i| {
            let a = TAU * i as f64 / 7200.;
            0.04 * (a * 5.).sin() + 0.025 * (a * 13.).cos() + 0.009 * (a * 31.).sin()
        }).collect();
        let width = 213f64.to_radians();
        let heading = 350f64.to_radians();
        let points: Vec<_> = (0..600).map(|i| {
            let u = (i as f64 + 0.5) / 600. - 0.5;
            let e = sample(&line, heading + u * width);
            [u * 8., (e.tan() + 0.06) * 8. / width]
        }).collect();
        let initial = Camera { heading: 1., pitch: 0., roll: 0., fov: 0.6, panorama_aspect: 4. };
        let best = search(&points, &line, initial, &Evidence::default())?[0];
        assert!((best.heading - heading).cos() > 0.99995, "{best:?}");
        assert!((8. * (best.fov / 2.).tan() - width).abs() < 0.02, "{best:?}");
        Ok(())
    }

    #[test]
    fn synthetic_photo_recovers_heading_pitch_roll_and_zoom() -> Result<()> {
        let line: Vec<_> = (0..7200)
            .map(|i| {
                let a = i as f64 * TAU / 7200.;
                0.075
                    + 0.035 * (a * 11.).sin()
                    + 0.02 * (a * 17.).cos()
                    + 0.012 * (a * 43.).cos()
                    + 0.008 * (a * 71.).sin()
            })
            .collect();
        let truth = Camera {
            panorama_aspect: 0.,
            heading: 6.19,
            pitch: -0.11,
            roll: 0.045,
            fov: 0.61,
        };
        let mut photo = egui::ColorImage::new([320, 200], egui::Color32::WHITE);
        for y in 0..200 {
            for x in 0..320 {
                let (a, e) = truth.ray([(x as f64 - 159.5) / 100., (99.5 - y as f64) / 100.]);
                if e < sample(&line, a) {
                    photo[(x, y)] = egui::Color32::from_gray(60);
                }
            }
        }
        let points = detect::extract(&photo)?.0;
        let initial = Camera {
            panorama_aspect: 0.,
            heading: 1.,
            pitch: 0.,
            roll: 0.,
            fov: 0.9,
        };
        assert!(
            search(
                &points,
                &vec![f64::NAN; line.len()],
                initial,
                &Evidence::default()
            )
            .is_err()
        );
        let best = search(&points, &line, initial, &Evidence::default())?[0];
        assert!((best.heading - truth.heading).cos() > 0.99995, "{best:?}");
        assert!((best.fov - truth.fov).abs() < 0.015, "{best:?}");
        assert!((best.pitch - truth.pitch).abs() < 0.015, "{best:?}");
        assert!((best.roll - truth.roll).abs() < 0.02, "{best:?}");
        // Exif の方角がどの向きにずれても、同じ稜線を見つけられることを確かめる。
        for offset in [0., TAU / 4., -TAU / 4., TAU / 2.] {
            let heading = truth.heading + offset + 0.03;
            let evidence = Evidence {
                heading: Some(heading),
                fov: Some(truth.fov),
                ..Default::default()
            };
            let best = search(&points, &line, Camera { heading, ..initial }, &evidence)?[0];
            assert!((best.heading - truth.heading).cos() > 0.99995, "{offset}: {best:?}");
            assert!((best.pitch - truth.pitch).abs() < 0.015, "{offset}: {best:?}");
        }
        // 別の標高で見つけた方角を出発点にして、上下・回転・画角も合わせ直す。
        let seed = Camera {
            panorama_aspect: 0.,
            heading: truth.heading + 0.008,
            pitch: 0.12,
            roll: -0.11,
            fov: truth.fov / 1.05,
        };
        let (loss, refitted) = refit_peaks(&points, &line, seed);
        assert!(loss < peak_score(&points, &line, seed));
        assert!(
            (refitted.heading - truth.heading).abs() < 0.015,
            "{refitted:?}"
        );
        assert!((refitted.pitch - truth.pitch).abs() < 0.015, "{refitted:?}");
        assert!((refitted.fov - truth.fov).abs() < 0.02, "{refitted:?}");
        // 左端、中央、右端のそれぞれ約 2 割を枝や雲の輪郭で置き換える。
        for center in [-1.28, 0., 1.28] {
            let mut noisy = points.clone();
            for p in &mut noisy {
                if (p[0] - center).abs() < 0.32 {
                    p[1] += 0.24 + 0.04 * (30. * p[0]).sin();
                }
            }
            let recovered = search(&noisy, &line, initial, &Evidence::default())?[0];
            assert!(
                (recovered.heading - truth.heading).cos() > 0.9998,
                "{recovered:?}"
            );
            assert!((recovered.fov - truth.fov).abs() < 0.03, "{recovered:?}");
            assert!((recovered.roll - truth.roll).abs() < 0.025, "{recovered:?}");
        }
        Ok(())
    }
}
