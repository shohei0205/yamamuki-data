use crate::shared_data::{ERRORS, Key, WORLD};
use glam::DVec3;
use std::collections::{BTreeSet, HashMap};

/// 従来の最小視野角 15 度に対し、投影倍率が 5 倍になる角度。
pub const OBSERVER_MIN_FOV_DEGREES: f64 = 3.01655599721239;

pub(crate) const MAX_FOOT_LOWERING_RADIUS_M: u32 = 500;
pub(crate) const MAX_FOOT_LOWERING_DEPTH_M: u32 = 500;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Camera {
    pub center: [f64; 2],
    pub height: f64,
    pub distance: f64,
    pub yaw: f64,
    pub pitch: f64,
    /// 写真に重ねる地形の時計回りの回転角（ラジアン）。
    #[serde(default)]
    pub roll: f64,
    #[serde(default)]
    pub cylindrical: bool,
    pub viewport: [f64; 2],
    pub maximum: u32,
    pub auto: bool,
    pub lod_quality: f64,
    /// SQLiteに記録した誤差を使う。旧スナップショットでは従来値を維持する。
    #[serde(default = "legacy_level_errors")]
    pub level_errors_m: [f64; 8],
    #[serde(default = "coarse_level_errors")]
    pub coarse_level_errors_m: [f64; 2],
    /// 描画・曲面評価の目標間隔。カメラ停止後に段階的に小さくする（論理px）。
    pub mesh_pixels: f64,
    pub fov_y: f64,
    /// 展望では読み込みと曲面評価を全方位で準備し、描画時だけ視野で絞る。
    pub observer: bool,
    #[serde(default = "default_foot_lowering_radius")]
    pub foot_lowering_radius_m: u32,
    #[serde(default = "default_foot_lowering_depth")]
    pub foot_lowering_depth_m: u32,
    #[serde(default)]
    pub surface_grid: bool,
    #[serde(default = "default_surface_grid_spacing")]
    pub surface_grid_spacing_m: u32,
    #[serde(default)]
    pub surface_grid_reference_y: Option<f64>,
    #[serde(default)]
    pub globe: bool,
    #[serde(default = "default_haze_strength")]
    pub haze_strength: f64,
    #[serde(default)]
    pub gpu_culling: bool,
    /// 可視判定・分割・接合計画もGPUに移す比較用の設定。
    #[serde(default)]
    pub gpu_planning: bool,
}
fn default_foot_lowering_radius() -> u32 {
    50
}
fn default_surface_grid_spacing() -> u32 {
    100
}
fn default_foot_lowering_depth() -> u32 {
    5
}
fn default_haze_strength() -> f64 {
    1.
}
fn coarse_level_errors() -> [f64; 2] {
    [1250., 625.]
}
fn legacy_level_errors() -> [f64; 8] {
    ERRORS
}
impl Default for Camera {
    fn default() -> Self {
        Self {
            center: lonlat(138.0, 36.0),
            height: 500.0,
            distance: 3600000.0,
            yaw: 0.0,
            pitch: 0.85,
            roll: 0.,
            cylindrical: false,
            viewport: [1200.0, 800.0],
            maximum: 13,
            auto: true,
            lod_quality: 2.0,
            level_errors_m: ERRORS,
            coarse_level_errors_m: coarse_level_errors(),
            mesh_pixels: 3.0,
            fov_y: std::f64::consts::FRAC_PI_4,
            observer: false,
            foot_lowering_radius_m: default_foot_lowering_radius(),
            foot_lowering_depth_m: default_foot_lowering_depth(),
            surface_grid: false,
            surface_grid_spacing_m: default_surface_grid_spacing(),
            surface_grid_reference_y: None,
            globe: false,
            haze_strength: 1.,
            gpu_culling: false,
            gpu_planning: false,
        }
    }
}
pub fn lonlat(lon: f64, lat: f64) -> [f64; 2] {
    [
        WORLD * (lon + 180.0) / 360.0,
        WORLD * (1.0 - lat.to_radians().tan().asinh() / std::f64::consts::PI) / 2.0,
    ]
}
impl Camera {
    /// 地図の操作を反映する。地形への追従や衝突回避で基準標高を補正しない。
    pub fn set_map_view(
        &mut self,
        center: [f64; 2],
        zoom: f64,
        yaw: f64,
        tilt: f64,
        viewport: [f64; 2],
    ) -> bool {
        let next = center.map(|v| v * WORLD);
        let scale = (std::f64::consts::PI * (1. - 2. * center[1]))
            .sinh()
            .atan()
            .cos();
        let distance = (WORLD / (256. * zoom.exp2()) * viewport[1] * scale
            / (2. * (std::f64::consts::PI / 8.).tan()))
        .min(200_000_000.);
        let pitch = (std::f64::consts::FRAC_PI_2 - tilt).clamp(0.05, 1.56);
        let changed = self.observer
            || self.fov_y != std::f64::consts::FRAC_PI_4
            || self.center != next
            || self.distance != distance
            || self.yaw != yaw
            || self.pitch != pitch
            || self.viewport != viewport;
        self.observer = false;
        self.roll = 0.;
        self.cylindrical = false;
        self.fov_y = std::f64::consts::FRAC_PI_4;
        self.center = next;
        self.viewport = viewport;
        self.distance = distance;
        self.yaw = yaw;
        self.pitch = pitch;
        changed
    }
    pub fn tan_half_fov(&self) -> f64 {
        (self.fov_y / 2.).tan()
    }
    pub fn eye(&self) -> [f64; 3] {
        let back = self.back();
        let scale = self.scale();
        [
            self.center[0] + back.x * self.distance / scale,
            self.center[1] + back.z * self.distance / scale,
            self.height + back.y * self.distance,
        ]
    }
    pub fn surface_eye(&self) -> [f64; 3] {
        if !self.globe {
            return self.eye();
        }
        let eye = self.back() * self.distance + DVec3::Y * self.height;
        let [x, y] = crate::globe::world(self.center, eye);
        let vertical = eye.y + crate::globe::RADIUS;
        let horizontal = eye.x.hypot(eye.z);
        // 球の半径を直接引くより、地表付近で精度を保ちやすい。
        let height = eye.y + horizontal.powi(2) / (vertical.hypot(horizontal) + vertical);
        [x, y, height]
    }
    pub fn set_observer(
        &mut self,
        world: [f64; 2],
        height: f64,
        yaw: f64,
        pitch: f64,
        fov: f64,
        viewport: [f64; 2],
    ) -> bool {
        let before = (
            self.observer,
            self.center,
            self.height,
            self.yaw,
            self.pitch,
            self.fov_y,
            self.viewport,
            self.distance,
        );
        self.observer = true;
        self.yaw = yaw;
        self.pitch = pitch.clamp(-1.5, 1.5);
        self.fov_y = fov.clamp(OBSERVER_MIN_FOV_DEGREES.to_radians(), 100f64.to_radians());
        self.distance = 1000.;
        self.viewport = viewport;
        self.center = world;
        let back = self.back();
        // Mercatorの縮尺変化を含めても、回転で視点のXYZが移動しないようにする。
        for _ in 0..4 {
            let scale = self.scale();
            self.center = [
                world[0] - back.x * self.distance / scale,
                world[1] - back.z * self.distance / scale,
            ];
        }
        self.height = height - back.y * self.distance;
        before
            != (
                self.observer,
                self.center,
                self.height,
                self.yaw,
                self.pitch,
                self.fov_y,
                self.viewport,
                self.distance,
            )
    }
    pub fn pan(&mut self, dx: f64, dy: f64) {
        let scale = self.distance * 0.8 / self.viewport[1];
        let (sin, cos) = self.yaw.sin_cos();
        let x = dx * scale;
        let y = -dy * scale;
        self.center[0] -= x * cos - y * sin;
        self.center[1] += x * sin + y * cos;
    }
    pub fn right(&self) -> DVec3 {
        let right = DVec3::new(self.yaw.cos(), 0., -self.yaw.sin());
        if self.roll == 0. { return right; }
        let (s, c) = self.roll.sin_cos();
        right * c + self.back().cross(right) * s
    }
    pub fn back(&self) -> DVec3 {
        DVec3::new(
            self.pitch.cos() * self.yaw.sin(),
            self.pitch.sin(),
            self.pitch.cos() * self.yaw.cos(),
        )
    }
    pub fn scale(&self) -> f64 {
        (std::f64::consts::PI * (1. - 2. * self.center[1] / WORLD))
            .sinh()
            .atan()
            .cos()
    }
    /// 遠景の上限は視点と日本の最高標高を余裕をもって含む地平線距離から求める。
    /// 俯瞰で広域を表示するときは、注視距離に応じて範囲を広げる。
    pub fn far_depth(&self) -> f64 {
        let radius = 6_371_000.;
        let eye_height = self.eye()[2].max(0.);
        let horizon = (2. * radius * eye_height + eye_height * eye_height).sqrt()
            + (2. * radius * 4500. + 4500f64.powi(2)).sqrt();
        (horizon * 1.15).max(self.distance * 8.).max(10000.)
    }
    pub fn visible_depth(&self, bounds: [f64; 4]) -> Option<f64> {
        self.visible_depth_impl(bounds, true)
    }
    /// 画像の描画可否だけなら、面の切断と最近距離の計算を省く保守的な判定で十分。
    pub fn may_be_visible(&self, bounds: [f64; 4]) -> bool {
        self.visible_depth_impl(bounds, false).is_some()
    }
    fn visible_depth_impl(&self, bounds: [f64; 4], need_depth: bool) -> Option<f64> {
        if self.cylindrical && self.observer {
            // 透視投影の視錐台では背面の山が消える。方角の範囲をタイルの外接円で判定する。
            let eye = self.eye();
            let x = (bounds[0] + bounds[2]) * 0.5 - eye[0];
            let z = (bounds[1] + bounds[3]) * 0.5 - eye[1];
            let radius = 0.5 * (bounds[2] - bounds[0]).hypot(bounds[3] - bounds[1]);
            let distance = x.hypot(z);
            let span = self.tan_half_fov() * (self.viewport[0] / self.viewport[1] + self.roll.sin().abs());
            if distance > radius {
                let angle = x.atan2(-z) + self.yaw;
                if angle.cos().clamp(-1., 1.).acos() > span + (radius / distance).asin() + 0.15 {
                    return None;
                }
            }
            return self.preparation_depth(bounds);
        }
        if self.globe && bounds[2] - bounds[0] > crate::globe::RADIUS * 0.5 {
            return Some(0.2);
        }
        let right = self.right();
        let back = self.back();
        let up = back.cross(right);
        let scale = self.scale();
        let tan = self.tan_half_fov();
        let aspect = self.viewport[0] / self.viewport[1];
        let near = (self.distance / 10000.).max(0.2);
        let mut minimum = f64::INFINITY;
        let curvature_pad = if self.globe {
            (bounds[2] - bounds[0]).powi(2) / crate::globe::RADIUS
        } else {
            0.
        };
        // 視錐台が粗い箱に収まると、箱の六面はすべて視錐台の外にある。
        // 面の交差だけでは不可視と誤判定するため、カメラを含む領域を先に残す。
        let eye = if self.globe {
            let local = back * self.distance + DVec3::Y * self.height;
            let world = crate::globe::world(self.center, local);
            [
                world[0],
                world[1],
                (local + DVec3::Y * crate::globe::RADIUS).length() - crate::globe::RADIUS,
            ]
        } else {
            self.eye()
        };
        if eye[0] >= bounds[0]
            && eye[0] <= bounds[2]
            && eye[1] >= bounds[1]
            && eye[1] <= bounds[3]
            && eye[2] >= -500. - curvature_pad
            && eye[2] <= 4500. + curvature_pad
        {
            return Some(near);
        }
        // 箱の中心ではなく面を切り、カメラを内包するタイルも評価する。
        let vertices: [[f64; 3]; 8] = std::array::from_fn(|i| {
            let d = if self.globe {
                crate::globe::local(
                    self.center,
                    [
                        bounds[if i & 1 == 0 { 0 } else { 2 }],
                        bounds[if i & 2 == 0 { 1 } else { 3 }],
                    ],
                    if i & 4 == 0 {
                        -500. - curvature_pad
                    } else {
                        4500. + curvature_pad
                    },
                ) - DVec3::Y * self.height
            } else {
                DVec3::new(
                    (bounds[if i & 1 == 0 { 0 } else { 2 }] - self.center[0]) * scale,
                    if i & 4 == 0 {
                        -500. - self.height
                    } else {
                        4500. - self.height
                    },
                    (bounds[if i & 2 == 0 { 1 } else { 3 }] - self.center[1]) * scale,
                )
            };
            [d.dot(right), d.dot(up), self.distance - d.dot(back)]
        });
        let planes: [[f64; 4]; 6] = [
            [0., 0., 1., -near],
            [0., 0., -1., self.far_depth()],
            [1., 0., tan * aspect * 1.15, 0.],
            [-1., 0., tan * aspect * 1.15, 0.],
            [0., 1., tan * 1.15, 0.],
            [0., -1., tan * 1.15, 0.],
        ];
        let mut crossing = [false; 6];
        for (i, plane) in planes.iter().enumerate() {
            let inside = vertices
                .iter()
                .filter(|p| plane[0] * p[0] + plane[1] * p[1] + plane[2] * p[2] + plane[3] >= 0.)
                .count();
            if inside == 0 {
                return None;
            }
            crossing[i] = inside != 8;
        }
        if !crossing.iter().any(|v| *v) {
            return Some(
                vertices
                    .iter()
                    .map(|v| v[2])
                    .fold(f64::INFINITY, f64::min)
                    .max(near),
            );
        }
        if !need_depth {
            return Some(near);
        }
        if !crossing.iter().any(|v| *v) {
            return Some(
                vertices
                    .iter()
                    .map(|v| v[2])
                    .fold(f64::INFINITY, f64::min)
                    .max(near),
            );
        }
        for face in [
            [0, 1, 3, 2],
            [4, 6, 7, 5],
            [0, 4, 5, 1],
            [2, 3, 7, 6],
            [0, 2, 6, 4],
            [1, 5, 7, 3],
        ] {
            let mut polygon = face.iter().map(|&i| vertices[i]).collect::<Vec<_>>();
            for (plane_index, plane) in planes.iter().enumerate() {
                if !crossing[plane_index] {
                    continue;
                }
                let mut out = Vec::new();
                for i in 0..polygon.len() {
                    let a = polygon[i];
                    let b = polygon[(i + 1) % polygon.len()];
                    let d = |p: [f64; 3]| {
                        plane[0] * p[0] + plane[1] * p[1] + plane[2] * p[2] + plane[3]
                    };
                    let da = d(a);
                    let db = d(b);
                    if da >= 0. {
                        out.push(a);
                    }
                    if (da >= 0.) != (db >= 0.) {
                        let t = da / (da - db);
                        out.push(std::array::from_fn(|j| a[j] + t * (b[j] - a[j])));
                    }
                }
                polygon = out;
                if polygon.is_empty() {
                    break;
                }
            }
            for p in polygon {
                minimum = minimum.min(p[2]);
            }
        }
        minimum.is_finite().then_some(minimum.max(near))
    }
    pub(crate) fn same_preparation(&self, other: &Self) -> bool {
        self.same_observer_lod_settings(other)
            && self.fov_y == other.fov_y
            && self.mesh_pixels == other.mesh_pixels
    }

    pub(crate) fn can_extend_observer_lod(&self, previous: &Self) -> bool {
        self.auto && self.fov_y <= previous.fov_y && self.same_observer_lod_settings(previous)
    }

    fn same_observer_lod_settings(&self, other: &Self) -> bool {
        self.observer
            && other.observer
            && self
                .eye()
                .iter()
                .zip(other.eye())
                .all(|(a, b)| (*a - b).abs() < 0.01)
            && self.viewport == other.viewport
            && self.maximum == other.maximum
            && self.auto == other.auto
            && self.lod_quality == other.lod_quality
    }
    pub(crate) fn preparation_scale(&self) -> f64 {
        if self.observer {
            (std::f64::consts::PI * (1. - 2. * self.eye()[1] / WORLD))
                .sinh()
                .atan()
                .cos()
        } else {
            self.scale()
        }
    }
    pub(crate) fn preparation_depth(&self, bounds: [f64; 4]) -> Option<f64> {
        if !self.observer {
            return self.visible_depth(bounds);
        }
        let eye = self.eye();
        let scale = (std::f64::consts::PI * (1. - 2. * eye[1] / WORLD))
            .sinh()
            .atan()
            .cos();
        let dx = (eye[0] - eye[0].clamp(bounds[0], bounds[2])) * scale;
        let dy = (eye[1] - eye[1].clamp(bounds[1], bounds[3])) * scale;
        let dz = eye[2] - eye[2].clamp(0., 4500.);
        let distance = (dx * dx + dy * dy + dz * dz).sqrt();
        (distance <= self.far_depth()).then_some(distance.max(0.2))
    }
    pub fn level_error(&self, z: u32) -> f64 {
        match z {
            0..=4 => self.coarse_level_errors_m[0],
            5 => self.coarse_level_errors_m[1],
            _ => self.level_errors_m[(z.clamp(6, 13) - 6) as usize],
        }
    }
    pub(crate) fn projected(&self, key: Key) -> (bool, f64) {
        let depth = self.preparation_depth(crate::shared_data::bounds(key));
        (
            depth.is_some(),
            self.level_error(key.0) * self.viewport[1]
                / (2. * self.tan_half_fov() * depth.unwrap_or(f64::INFINITY)),
        )
    }
}
/// 詳細待ちの代替用に、同じ場所の収録済み祖先を細かい順で返す。
pub(crate) fn fallback_ancestors(catalog: &HashMap<Key, usize>, keys: &[Key]) -> Vec<Key> {
    let levels = catalog.keys().map(|k| k.0).collect::<BTreeSet<_>>();
    let mut found = BTreeSet::new();
    for &(z, x, y) in keys {
        for &parent in levels.range(..z) {
            let shift = z - parent;
            let key = (parent, x >> shift, y >> shift);
            if catalog.contains_key(&key) {
                found.insert(key);
            }
        }
    }
    let mut result = found.into_iter().collect::<Vec<_>>();
    result.sort_by(|a, b| b.0.cmp(&a.0).then(a.cmp(b)));
    result
}

pub(crate) fn ancestor(a: Key, b: Key) -> bool {
    a.0 <= b.0 && (b.1 >> (b.0 - a.0)) == a.1 && (b.2 >> (b.0 - a.0)) == a.2
}

/// 同じ場所の目標と表示中レベルの差。背景の粗いタイルより詳細な表示を優先する。
pub(crate) fn level_gap(target: &[Key], displayed: &[Key]) -> u32 {
    target
        .iter()
        .map(|&goal| {
            displayed
                .iter()
                .filter(|&&key| ancestor(key, goal) || ancestor(goal, key))
                .map(|key| key.0)
                .max()
                .map(|z| z.abs_diff(goal.0))
                .unwrap_or(goal.0)
        })
        .max()
        .unwrap_or(0)
}

/// 大きな差は目標の一段手前まで追従し、最後の一段を分けて表示する。
pub(crate) fn progressive_selection(
    catalog: &HashMap<Key, usize>,
    target: &[Key],
    displayed: &[Key],
) -> Vec<Key> {
    let mut selected = BTreeSet::new();
    for &goal in target {
        // ズームアウトは中間レベルの準備を待たない。
        if displayed.iter().any(|&key| ancestor(goal, key)) {
            selected.insert(goal);
            continue;
        }
        let current = displayed
            .iter()
            .filter(|&&key| ancestor(key, goal))
            .map(|k| k.0)
            .max();
        let step = if let Some(current) = current {
            let advance = goal.0.saturating_sub(current).saturating_sub(1).max(1);
            let limit = (current + advance).min(goal.0);
            (current + 1..=limit)
                .rev()
                .map(|z| (z, goal.1 >> (goal.0 - z), goal.2 >> (goal.0 - z)))
                .find(|key| catalog.contains_key(key))
                .unwrap_or(goal)
        } else {
            // まだ地形を表示していない領域は、収録済みの最粗レベルから始める。
            (0..=goal.0)
                .map(|z| (z, goal.1 >> (goal.0 - z), goal.2 >> (goal.0 - z)))
                .find(|key| catalog.contains_key(key))
                .unwrap_or(goal)
        };
        selected.insert(step);
    }
    // 新しく画面に入る領域との境で親子が重複しないようにする。
    selected
        .iter()
        .filter(|&&key| {
            !selected
                .iter()
                .any(|&other| other != key && ancestor(other, key))
        })
        .copied()
        .collect()
}

#[cfg(test)]
pub fn select(catalog: &HashMap<Key, usize>, camera: &Camera) -> Vec<Key> {
    select_with_coverage(catalog, camera, &[], |_, _| true)
}

pub(crate) fn select_with_coverage(
    catalog: &HashMap<Key, usize>,
    camera: &Camera,
    previous: &[Key],
    can_refine: impl Fn(Key, u32) -> bool,
) -> Vec<Key> {
    let levels = catalog.keys().map(|k| k.0).collect::<BTreeSet<_>>();
    let Some(&minimum) = levels.first() else {
        return Vec::new();
    };
    let start = if camera.auto {
        minimum
    } else {
        levels
            .range(..=camera.maximum)
            .next_back()
            .copied()
            .unwrap_or(minimum)
    };
    let face_budget = if camera.observer { 750_000 } else { 250_000 };
    let tile_budget = if camera.observer { 256 } else { 96 };
    let mut selected: BTreeSet<_> = if previous.is_empty() {
        catalog
            .keys()
            .filter(|k| k.0 == start && camera.projected(**k).0)
            .copied()
            .collect()
    } else {
        previous.iter().copied().collect()
    };
    if camera.auto {
        let mut faces: usize = selected.iter().map(|k| catalog[k]).sum();
        let mut blocked = BTreeSet::new();
        loop {
            let best = selected
                .iter()
                .filter(|k| k.0 < camera.maximum && !blocked.contains(*k))
                .map(|k| (*k, camera.projected(*k).1))
                .max_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
            let Some((key, error)) = best else { break };
            if error <= 3.0 / camera.lod_quality.clamp(0.5, 4.0) {
                break;
            }
            let next = levels
                .range((
                    std::ops::Bound::Excluded(key.0),
                    std::ops::Bound::Included(camera.maximum),
                ))
                .next()
                .copied();
            let children = if let Some(z) = next.filter(|&z| can_refine(key, z)) {
                if z == key.0 + 1 {
                    (0..2)
                        .flat_map(|y| (0..2).map(move |x| (z, key.1 * 2 + x, key.2 * 2 + y)))
                        .filter(|k| catalog.contains_key(k) && camera.projected(*k).0)
                        .collect::<Vec<_>>()
                } else {
                    let shift = z - key.0;
                    catalog
                        .keys()
                        .filter(|k| {
                            k.0 == z
                                && (k.1 >> shift) == key.1
                                && (k.2 >> shift) == key.2
                                && camera.projected(**k).0
                        })
                        .copied()
                        .collect()
                }
            } else {
                Vec::new()
            };
            let cost: usize = children.iter().map(|k| catalog[k]).sum();
            if children.is_empty()
                || faces - catalog[&key] + cost > face_budget
                || selected.len() - 1 + children.len() > tile_budget
            {
                blocked.insert(key);
                continue;
            }
            faces = faces - catalog[&key] + cost;
            selected.remove(&key);
            selected.extend(children);
        }
        balance_neighbors(
            &mut selected,
            catalog,
            camera,
            face_budget,
            tile_budget,
            &can_refine,
        );
    }
    selected.into_iter().collect()
}

fn adjacent(a: Key, b: Key) -> bool {
    let sa = 1i64 << (14 - a.0);
    let sb = 1i64 << (14 - b.0);
    let (ax, ay) = (a.1 as i64 * sa, a.2 as i64 * sa);
    let (bx, by) = (b.1 as i64 * sb, b.2 as i64 * sb);
    ((ax + sa == bx || bx + sb == ax) && ay.max(by) < (ay + sa).min(by + sb))
        || ((ay + sa == by || by + sb == ay) && ax.max(bx) < (ax + sa).min(bx + sb))
}
// 細かい側を粗くしない。予算があれば隣接する粗い側を詳細化する。
fn balance_neighbors(
    selected: &mut BTreeSet<Key>,
    catalog: &HashMap<Key, usize>,
    camera: &Camera,
    budget: usize,
    tile_budget: usize,
    can_refine: &impl Fn(Key, u32) -> bool,
) {
    loop {
        let keys: Vec<_> = selected.iter().copied().collect();
        let mut coarse = BTreeSet::new();
        for (i, &a) in keys.iter().enumerate() {
            for &b in &keys[i + 1..] {
                if a.0.abs_diff(b.0) > 2 && adjacent(a, b) {
                    coarse.insert(if a.0 < b.0 { a } else { b });
                }
            }
        }
        let faces: usize = selected.iter().map(|k| catalog[k]).sum();
        let mut changed = false;
        for key in coarse {
            if !can_refine(key, key.0 + 1) {
                continue;
            }
            let children: Vec<_> = (0..2)
                .flat_map(|y| (0..2).map(move |x| (key.0 + 1, key.1 * 2 + x, key.2 * 2 + y)))
                .filter(|k| catalog.contains_key(k) && camera.projected(*k).0)
                .collect();
            let cost: usize = children.iter().map(|k| catalog[k]).sum();
            if children.is_empty()
                || faces - catalog[&key] + cost > budget
                || selected.len() - 1 + children.len() > tile_budget
            {
                continue;
            }
            selected.remove(&key);
            selected.extend(children);
            changed = true;
            break;
        }
        if !changed {
            break;
        }
    }
}
#[cfg(test)]
pub fn level_at(keys: &[Key], center: [f64; 2]) -> Option<u32> {
    keys.iter()
        .filter(|&&(z, x, y)| {
            let span = WORLD / 2f64.powi(z as i32);
            center[0] >= x as f64 * span
                && center[0] < (x + 1) as f64 * span
                && center[1] >= y as f64 * span
                && center[1] < (y + 1) as f64 * span
        })
        .map(|k| k.0)
        .max()
}
#[cfg(test)]
pub fn stale_zoom_would_coarsen(
    current: &Camera,
    requested: &Camera,
    previous: &[Key],
    incoming: &[Key],
    previous_divisions: u32,
    incoming_divisions: u32,
) -> bool {
    if requested.distance <= current.distance * 1.02 {
        return false;
    }
    match (
        level_at(previous, current.center),
        level_at(incoming, current.center),
    ) {
        (Some(old), Some(new)) => {
            new < old || (new == old && incoming_divisions < previous_divisions)
        }
        (Some(_), None) => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn material_visibility_never_rejects_a_visible_terrain_box() {
        let mut camera = Camera::default();
        camera.center = lonlat(138.7, 35.3);
        camera.globe = true;
        camera.distance = 10000.;
        for yaw in [0., 1., 2., 3., 4.] {
            camera.yaw = yaw;
            for y in -8..=8 {
                for x in -8..=8 {
                    let left = camera.center[0] + x as f64 * 5000.;
                    let top = camera.center[1] + y as f64 * 5000.;
                    let bounds = [left, top, left + 5000., top + 5000.];
                    if camera.visible_depth(bounds).is_some() {
                        assert!(camera.may_be_visible(bounds));
                    }
                }
            }
        }
    }
    use super::*;
    #[test]
    fn observer_zoom_in_keeps_previous_detail_when_the_budget_is_full() {
        let world = lonlat(138.727, 35.36);
        let side = WORLD / 1024.;
        let x = (world[0] / side) as i32;
        let y = (world[1] / side) as i32;
        let root = (10, x, y);
        let children = [(11, x * 2, y * 2), (11, x * 2 + 1, y * 2)];
        let catalog = HashMap::from([
            (root, 1),
            (children[0], 375_000),
            (children[1], 375_000),
            ((12, x * 4, y * 4), 375_001),
        ]);
        let mut wide = Camera::default();
        wide.set_observer(world, 1502., 0., 0., 0.8, [1200., 800.]);
        let mut narrow = wide.clone();
        narrow.set_observer(world, 1502., 0., 0., 0., [1200., 800.]);
        assert!(narrow.can_extend_observer_lod(&wide));
        assert!(!wide.can_extend_observer_lod(&narrow));
        let ratio = (15f64.to_radians() / 2.).tan() / (narrow.fov_y / 2.).tan();
        assert!((ratio - 5.).abs() < 1e-12);
        assert_eq!(
            select_with_coverage(&catalog, &narrow, &children, |_, _| true),
            children
        );
    }

    #[test]
    fn photo_zoom_selects_finer_tiles_and_zoom_out_restores_parent() {
        let world = lonlat(138.727, 35.36);
        let side = WORLD / 1024.;
        let x = (world[0] / side) as i32 + 2;
        let y = (world[1] / side) as i32;
        let parent = (10, x, y);
        let mut catalog = HashMap::from([(parent, 1)]);
        for dx in 0..2 {
            for dy in 0..2 {
                catalog.insert((11, x * 2 + dx, y * 2 + dy), 1);
            }
        }
        let mut camera = Camera::default();
        camera.set_observer(world, 300., 0., 0., 1., [1200., 800.]);
        // 全体表示では許容誤差の 75%、2 倍で 150% になる地形。
        let error = camera.projected(parent).1;
        camera.level_errors_m[4] *= 0.75 * 3. / camera.lod_quality / error;
        assert_eq!(select(&catalog, &camera), [parent]);
        camera.set_observer(world, 300., 0., 0., 1., [2400., 1600.]);
        let detail = select(&catalog, &camera);
        assert_eq!(detail.len(), 4);
        assert!(detail.iter().all(|key| key.0 == 11));
        camera.set_observer(world, 300., 0., 0., 1., [1200., 800.]);
        assert_eq!(select(&catalog, &camera), [parent]);
    }

    #[test]
    fn observer_refines_more_tiles_within_its_lod_budget() {
        let world = lonlat(138.727, 35.36);
        let side = WORLD / 1024.;
        let root_x = (world[0] / side) as i32;
        let root_y = (world[1] / side) as i32;
        let mut camera = Camera::default();
        camera.set_observer(world, 1502., 0., 0., 0.8, [1200., 800.]);
        camera.maximum = 11;
        camera.level_errors_m = [10_000.; 8];
        let catalog = |child_faces| {
            let mut tiles = HashMap::new();
            for y in root_y - 4..root_y + 4 {
                for x in root_x - 4..root_x + 4 {
                    tiles.insert((10, x, y), 1);
                    for dy in 0..2 {
                        for dx in 0..2 {
                            tiles.insert((11, x * 2 + dx, y * 2 + dy), child_faces);
                        }
                    }
                }
            }
            tiles
        };
        let selected = select(&catalog(1), &camera);
        assert_eq!(selected.len(), 256);
        assert!(selected.iter().all(|key| key.0 == 11));

        let face_limited = catalog(3_000);
        let selected = select(&face_limited, &camera);
        let faces: usize = selected.iter().map(|key| face_limited[key]).sum();
        assert!((738_001..=750_000).contains(&faces));
    }

    #[test]
    fn observer_prepares_all_directions_without_changing_draw_culling() {
        let world = lonlat(138.727, 35.36);
        let side = WORLD / 64.;
        let root = (6, (world[0] / side) as i32, (world[1] / side) as i32);
        let catalog = (6..=9)
            .flat_map(|z| {
                let k = 1 << (z - 6);
                (0..k).flat_map(move |y| {
                    (0..k).map(move |x| ((z, root.1 * k + x, root.2 * k + y), 1))
                })
            })
            .collect::<HashMap<_, _>>();
        let mut camera = Camera::default();
        camera.set_observer(world, 1502., 0., 0., 0.8, [1200., 800.]);
        let expected = select(&catalog, &camera);
        assert!(!expected.is_empty());
        let behind = [
            world[0] - 1000.,
            world[1] + 20000.,
            world[0] + 1000.,
            world[1] + 22000.,
        ];
        assert!(camera.visible_depth(behind).is_none());
        assert!(camera.preparation_depth(behind).is_some());
        for yaw in [1., 2., 3., 4., 5., 6.] {
            let before = camera.clone();
            camera.set_observer(world, 1502., yaw, 0.3, 0.8, [1200., 800.]);
            assert!(before.same_preparation(&camera), "回転で準備し直している");
            assert_eq!(
                expected,
                select(&catalog, &camera),
                "方角で準備対象が変わる"
            );
        }
        let beyond = camera.far_depth() + 100000.;
        assert!(
            camera
                .preparation_depth([
                    world[0] + beyond,
                    world[1] + beyond,
                    world[0] + beyond + 100.,
                    world[1] + beyond + 100.
                ])
                .is_none()
        );
    }
    #[test]
    fn quality_slider_refines_auto_lod_but_does_not_change_fixed_level() {
        let mut camera = Camera::default();
        camera.center = lonlat(138.727, 35.36);
        camera.height = 0.;
        camera.distance = 100000.;
        camera.pitch = 1.56;
        let key = |z| {
            let span = WORLD / 2f64.powi(z as i32);
            (
                z,
                (camera.center[0] / span).floor() as i32,
                (camera.center[1] / span).floor() as i32,
            )
        };
        let catalog: HashMap<_, _> = (6..=14).map(|z| (key(z), 10)).collect();
        camera.lod_quality = 1.;
        let previous = select(&catalog, &camera);
        camera.lod_quality = 2.;
        let standard = select(&catalog, &camera);
        camera.lod_quality = 4.;
        let finest = select(&catalog, &camera);
        assert!(standard[0].0 > previous[0].0);
        assert!(finest[0].0 > standard[0].0);
        camera.auto = false;
        camera.maximum = 12;
        camera.lod_quality = 0.5;
        let fixed = select(&catalog, &camera);
        camera.lod_quality = 4.;
        assert_eq!(fixed, select(&catalog, &camera));
        assert_eq!(fixed[0].0, 12);
    }
    #[test]
    fn neighbor_budget_never_collapses_detailed_tiles() {
        let coarse = (6, 0, 0);
        let fine = (14, 256, 0);
        let mut camera = Camera::default();
        camera.center = [WORLD / 64., WORLD / 32768.];
        camera.distance = 12000.;
        camera.pitch = 1.56;
        let mut catalog = HashMap::from([(coarse, 50), (fine, 50), ((7, 1, 0), 1000)]);
        let mut selected = BTreeSet::from([coarse, fine]);
        balance_neighbors(&mut selected, &catalog, &camera, 100, 96, &|_, _| true);
        assert!(selected.contains(&fine));
        assert!(selected.contains(&coarse));
        for z in 7..=12 {
            catalog.insert((z, (1 << (z - 6)) - 1, 0), 50);
        }
        balance_neighbors(&mut selected, &catalog, &camera, 250000, 96, &|_, _| true);
        assert!(selected.contains(&fine));
        assert!(selected.contains(&(12, 63, 0)));
        assert!(selected.iter().map(|k| catalog[k]).sum::<usize>() <= 250000);
    }
    #[test]
    fn stale_wide_view_cannot_replace_current_detail_while_zooming_in() {
        let mut current = Camera::default();
        current.center = lonlat(138.727, 35.36);
        current.distance = 1000.;
        let tile = |z| {
            let s = WORLD / 2f64.powi(z);
            (
                z as u32,
                (current.center[0] / s).floor() as i32,
                (current.center[1] / s).floor() as i32,
            )
        };
        let mut requested = current.clone();
        requested.distance = 4000.;
        assert!(stale_zoom_would_coarsen(
            &current,
            &requested,
            &[tile(14)],
            &[tile(11)],
            4,
            4
        ));
        assert!(stale_zoom_would_coarsen(
            &current,
            &requested,
            &[tile(14)],
            &[tile(14)],
            4,
            2
        ));
        assert!(!stale_zoom_would_coarsen(
            &current,
            &requested,
            &[tile(12)],
            &[tile(14)],
            4,
            2
        ));
        assert!(!stale_zoom_would_coarsen(
            &current,
            &current,
            &[tile(14)],
            &[tile(11)],
            4,
            4
        ));
    }
    #[test]
    fn dragged_ground_follows_pointer_at_all_headings() {
        for yaw in [0., 0.5, 1.57, 3.14, 4.71] {
            for (dx, dy) in [(10., 0.), (0., 10.)] {
                let mut c = Camera::default();
                c.yaw = yaw;
                let before = c.center;
                c.pan(dx, dy);
                let ground = DVec3::new(before[0] - c.center[0], 0., before[1] - c.center[1]);
                let right = DVec3::new(yaw.cos(), 0., -yaw.sin());
                let up = c.back().cross(right);
                if dx > 0. {
                    assert!(ground.dot(right) > 0.);
                    assert!(ground.dot(up).abs() < 1e-7);
                }
                if dy > 0. {
                    assert!(-ground.dot(up) > 0.);
                    assert!(ground.dot(right).abs() < 1e-7);
                }
            }
        }
    }
    #[test]
    fn projection_origin() {
        let p = lonlat(0.0, 0.0);
        assert!((p[0] - WORLD / 2.0).abs() < 1e-8);
        assert!((p[1] - WORLD / 2.0).abs() < 1e-8);
    }
    #[test]
    fn no_parent_overlap() {
        let c = Camera::default();
        let mut map = HashMap::new();
        for z in 6..=8 {
            for y in 20 * (1 << (z - 6))..22 * (1 << (z - 6)) {
                for x in 55 * (1 << (z - 6))..57 * (1 << (z - 6)) {
                    map.insert((z, x, y), 1000);
                }
            }
        }
        let selected = select(&map, &c);
        for a in &selected {
            for b in &selected {
                assert!(a.0 >= b.0 || a.1 != b.1 >> (b.0 - a.0) || a.2 != b.2 >> (b.0 - a.0));
            }
        }
    }
}

#[cfg(test)]
mod map_camera_tests {
    use super::*;
    #[test]
    fn fallback_uses_available_ancestors_without_changing_target_lod() {
        let catalog = [
            (4, 0, 0),
            (6, 1, 1),
            (9, 8, 8),
            (12, 64, 64),
            (13, 128, 128),
        ]
        .into_iter()
        .map(|key| (key, 100))
        .collect();
        let wanted = vec![(13, 128, 128), (13, 129, 128)];
        assert_eq!(
            fallback_ancestors(&catalog, &wanted),
            vec![(12, 64, 64), (9, 8, 8), (6, 1, 1), (4, 0, 0)]
        );
        assert_eq!(wanted, vec![(13, 128, 128), (13, 129, 128)]);
    }
    #[test]
    fn close_globe_camera_keeps_finest_available_terrain() {
        let center = [35636784.46139589, 15713884.009933315];
        let mut camera = Camera {
            center,
            height: 500.,
            distance: 842.0419797972355,
            yaw: 0.17279961705207825,
            pitch: 1.2593323151257376,
            viewport: [2686., 1562.8125],
            maximum: 13,
            auto: true,
            lod_quality: 2.,
            globe: true,
            ..Camera::default()
        };
        let key = |z: u32| {
            (
                z,
                (center[0] / WORLD * 2f64.powi(z as i32)) as i32,
                (center[1] / WORLD * 2f64.powi(z as i32)) as i32,
            )
        };
        for minimum in [4, 6, 9] {
            let catalog: HashMap<_, _> = (minimum..=13).map(|z| (key(z), 100)).collect();
            for maximum in [9, 12, 13, 20] {
                camera.maximum = maximum;
                let finest = key(maximum.min(13));
                for distance in [4000., 2000., 1000., 842.0419797972355, 500., 200.] {
                    camera.distance = distance;
                    let keys = select(&catalog, &camera);
                    assert!(
                        keys.contains(&finest),
                        "地形が消える: min={minimum} max={maximum} distance={distance} {keys:?}"
                    );
                    assert!(keys.iter().all(|k| k.0 <= maximum.min(13)));
                }
            }
        }
    }
    #[test]
    fn coarse_levels_have_distinct_errors_and_legacy_snapshots_are_readable() {
        let mut camera = Camera::default();
        assert_eq!(camera.level_error(4), 1250.);
        assert_eq!(camera.level_error(5), 625.);
        for z in [4, 5] {
            let side = WORLD / 2f64.powi(z as i32);
            let key = (
                z,
                (camera.center[0] / side) as i32,
                (camera.center[1] / side) as i32,
            );
            let before = camera.projected(key).1;
            camera.coarse_level_errors_m[(z - 4) as usize] *= 0.5;
            assert!((camera.projected(key).1 / before - 0.5).abs() < 1e-12);
        }
        let mut value = serde_json::to_value(&camera).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .remove("coarse_level_errors_m");
        let restored: Camera = serde_json::from_value(value).unwrap();
        assert_eq!(restored.coarse_level_errors_m, [1250., 625.]);
    }
    #[test]
    fn lod_uses_dataset_error_and_old_snapshots_keep_previous_values() {
        let mut camera = Camera::default();
        let side = WORLD / 64.;
        let key = (
            6,
            (camera.center[0] / side) as i32,
            (camera.center[1] / side) as i32,
        );
        let before = camera.projected(key).1;
        assert!(before.is_finite() && before > 0.);
        camera.level_errors_m[0] *= 0.625;
        assert!((camera.projected(key).1 / before - 0.625).abs() < 1e-12);
        let mut value = serde_json::to_value(&camera).unwrap();
        value.as_object_mut().unwrap().remove("level_errors_m");
        let restored: Camera = serde_json::from_value(value).unwrap();
        assert_eq!(restored.level_errors_m, ERRORS);
    }
    #[test]
    fn dragging_and_zooming_never_raise_the_camera_to_terrain() {
        let mut camera = Camera {
            height: 100.,
            ..Default::default()
        };
        for (lon, lat) in [(138.7, 35.3), (138.7274, 35.3606), (137.647, 36.342)] {
            let center = lonlat(lon, lat).map(|v| v / WORLD);
            for zoom in [12., 18., 24.] {
                camera.set_map_view(center, zoom, 0., 1.2, [900., 600.]);
                assert_eq!(camera.height, 100.);
            }
        }
        assert!(camera.distance < 100.);
    }
}

#[cfg(test)]
mod culling_benchmarks {
    use super::*;
    #[test]
    fn observer_culls_far_distance_but_keeps_nearby_mountains() {
        let mut camera = Camera::default();
        camera.set_observer(lonlat(137.638, 36.249), 1502., 0., 0., 0.8, [1920., 1080.]);
        let eye = camera.eye();
        let scale = camera.scale();
        let ahead = |distance: f64| {
            let x = eye[0];
            let y = eye[1] - distance / scale;
            [x - 1000., y - 1000., x + 1000., y + 1000.]
        };
        assert!(camera.far_depth() > 350000. && camera.far_depth() < 500000.);
        assert!(camera.visible_depth(ahead(50000.)).is_some());
        assert!(camera.visible_depth(ahead(300000.)).is_some());
        assert!(
            camera
                .visible_depth(ahead(camera.far_depth() + 20000.))
                .is_none()
        );
        let behind = [
            eye[0] - 1000.,
            eye[1] + 10000.,
            eye[0] + 1000.,
            eye[1] + 12000.,
        ];
        assert!(camera.visible_depth(behind).is_none());
        // 上空から全国を見る操作では、景色モードの距離に固定しない。
        camera.set_map_view(
            lonlat(138., 36.).map(|v| v / WORLD),
            5.,
            0.,
            0.8,
            [1920., 1080.],
        );
        assert!(camera.far_depth() > 1_000_000.);
    }
    #[test]
    #[ignore = "視錐台判定のCPU時間を実測する"]
    fn benchmark_visible_depth() {
        let mut camera = Camera::default();
        camera.set_observer(lonlat(137.638, 36.249), 1502., 0., 0., 0.8, [1920., 1080.]);
        let eye = camera.eye();
        let boxes = (0..20000)
            .map(|i| {
                let x = eye[0] + ((i % 200) as f64 - 100.) * 4000.;
                let y = eye[1] - ((i / 200) as f64 - 25.) * 10000.;
                [x, y, x + 2000., y + 2000.]
            })
            .collect::<Vec<_>>();
        let start = std::time::Instant::now();
        let mut visible = 0;
        for _ in 0..5 {
            for b in &boxes {
                if std::hint::black_box(&camera)
                    .visible_depth(std::hint::black_box(*b))
                    .is_some()
                {
                    visible += 1;
                }
            }
        }
        eprintln!(
            "視錐台判定100000回: {:.2} ms / 可視 {}",
            start.elapsed().as_secs_f64() * 1000.,
            visible
        );
    }
}

#[cfg(test)]
mod subset_tests {
    use super::*;
    #[test]
    fn starts_at_available_level_and_crosses_missing_levels() {
        let mut c = Camera::default();
        c.center = lonlat(138.7274, 35.3606);
        c.distance = 1000.;
        c.pitch = 1.56;
        c.maximum = 13;
        let key = |z| {
            let s = WORLD / 2f64.powi(z as i32);
            (z, (c.center[0] / s) as i32, (c.center[1] / s) as i32)
        };
        let catalog = HashMap::from([(key(9), 1), (key(13), 1)]);
        let high = key(13);
        assert_eq!(select(&catalog, &c), vec![high]);
        let catalog = HashMap::from([(high, 1)]);
        assert_eq!(select(&catalog, &c), vec![high]);
    }
}

#[cfg(test)]
mod progressive_tests {
    use super::*;
    fn path() -> (HashMap<Key, usize>, Key) {
        let fine = (13, 7228, 3207);
        let catalog = (6..=13)
            .map(|z| ((z, fine.1 >> (13 - z), fine.2 >> (13 - z)), 5))
            .collect();
        (catalog, fine)
    }
    #[test]
    fn large_zoom_in_catches_up_then_displays_the_final_level() {
        let (catalog, fine) = path();
        let mut displayed = Vec::new();
        for z in [6, 12, 13] {
            let next = progressive_selection(&catalog, &[fine], &displayed);
            assert_eq!(next, vec![(z, fine.1 >> (13 - z), fine.2 >> (13 - z))]);
            displayed = next;
        }
        assert_eq!(
            progressive_selection(&catalog, &[fine], &displayed),
            vec![fine]
        );
    }
    #[test]
    fn catchup_advance_is_gap_minus_one_with_a_minimum_of_one() {
        let (catalog, fine) = path();
        let key = |z| (z, fine.1 >> (13 - z), fine.2 >> (13 - z));
        for (target, expected) in [
            (7, 7),
            (8, 7),
            (9, 8),
            (10, 9),
            (11, 10),
            (12, 11),
            (13, 12),
        ] {
            assert_eq!(
                progressive_selection(&catalog, &[key(target)], &[key(6)]),
                vec![key(expected)]
            );
        }
        let mut missing = catalog;
        missing.remove(&key(12));
        assert_eq!(
            progressive_selection(&missing, &[fine], &[key(6)]),
            vec![key(11)]
        );
        assert_eq!(
            progressive_selection(&missing, &[fine], &[key(11)]),
            vec![fine]
        );
    }
    #[test]
    fn level_gap_uses_the_visible_detail_and_absolute_zoom_difference() {
        let (_, fine) = path();
        let key = |z| (z, fine.1 >> (13 - z), fine.2 >> (13 - z));
        assert_eq!(level_gap(&[fine], &[key(6), key(11)]), 2);
        assert_eq!(level_gap(&[fine], &[key(6), key(12)]), 1);
        assert_eq!(level_gap(&[key(11)], &[fine]), 2);
        assert_eq!(level_gap(&[key(11)], &[key(6), fine]), 2);
        assert_eq!(level_gap(&[key(6)], &[key(6), fine]), 7);
        assert_eq!(level_gap(&[fine], &[fine]), 0);
    }
    #[test]
    fn catchup_uses_the_closest_available_level_below_target() {
        let (mut catalog, fine) = path();
        catalog.retain(|k, _| [6, 9, 11, 13].contains(&k.0));
        let mut displayed = Vec::new();
        for z in [6, 11, 13] {
            displayed = progressive_selection(&catalog, &[fine], &displayed);
            assert_eq!(displayed[0].0, z);
        }
    }
    #[test]
    fn zoom_out_and_target_changes_do_not_wait_for_finer_levels() {
        let (catalog, fine) = path();
        let coarse = (6, fine.1 >> 7, fine.2 >> 7);
        assert_eq!(
            progressive_selection(&catalog, &[coarse], &[fine]),
            vec![coarse]
        );
        let medium = (9, fine.1 >> 4, fine.2 >> 4);
        assert_eq!(
            progressive_selection(&catalog, &[medium], &[fine]),
            vec![medium]
        );
        assert_eq!(progressive_selection(&catalog, &[fine], &[medium])[0].0, 12);
    }
    #[test]
    fn nearby_branches_refine_without_overlapping_parent_and_child() {
        let (mut catalog, fine) = path();
        let other = (13, fine.1 ^ 16, fine.2);
        for z in 6..=13 {
            catalog.insert((z, other.1 >> (13 - z), other.2 >> (13 - z)), 5);
        }
        let mut displayed = Vec::new();
        for _ in 0..8 {
            displayed = progressive_selection(&catalog, &[fine, other], &displayed);
            for &a in &displayed {
                for &b in &displayed {
                    assert!(a == b || !ancestor(a, b));
                }
            }
        }
        assert_eq!(displayed.iter().map(|k| k.0).min(), Some(13));
    }
}
