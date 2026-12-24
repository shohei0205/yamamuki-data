//! 写真の表示倍率と、撮影時のカメラの向き・画角を別々に扱う。
use crate::{Observer, photos::Overlay};
use eframe::egui::{self, Pos2, Rect, Vec2};
use std::{collections::HashMap, path::PathBuf};

pub const KEY: &str = "photo_alignments_v1";
pub const REVIEW_KEY: &str = "photo_reviews_v1";
pub const ALGORITHM: &str = "ridge-5";

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Automatic {
    pub version: String,
    pub value: Calibration,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Reference {
    pub original: Option<Automatic>,
    pub manual: Calibration,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Review {
    pub location: crate::photos::Location,
    pub latest: Option<Automatic>,
    pub reference: Option<Reference>,
}

// 従来の表示設定は同じ形式で読み書きし、評価用の記録は別のキーで保存する。
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct History {
    current: HashMap<PathBuf, Calibration>,
    #[serde(skip)]
    pub reviews: HashMap<PathBuf, Review>,
}

impl std::ops::Deref for History {
    type Target = HashMap<PathBuf, Calibration>;
    fn deref(&self) -> &Self::Target {
        &self.current
    }
}

impl std::ops::DerefMut for History {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.current
    }
}

impl History {
    fn review(&mut self, path: &PathBuf, location: crate::photos::Location) -> &mut Review {
        let review = self.reviews.entry(path.clone()).or_default();
        if review.location != location {
            *review = Review {
                location,
                ..Default::default()
            };
        }
        review
    }
    pub fn manual_active(&self, path: &PathBuf, location: crate::photos::Location) -> bool {
        self.reviews.get(path)
            .filter(|r| r.location == location)
            .and_then(|r| r.reference.as_ref())
            .is_some_and(|r| self.get(path) == Some(&r.manual))
    }

    pub fn automatic(
        &mut self,
        path: PathBuf,
        value: Calibration,
        location: crate::photos::Location,
    ) {
        self.save_result(&path, value, location);
        if !self.manual_active(&path, location) {
            self.current.insert(path, value);
        }
    }

    fn save_result(&mut self, path: &PathBuf, value: Calibration, location: crate::photos::Location) {
        self.review(path, location).latest = Some(Automatic {
            version: ALGORITHM.into(),
            value,
        });
    }
}

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Calibration {
    pub coordinates: [f64; 2],
    pub exif: Option<[f64; 2]>,
    pub offset: [f64; 2],
    pub height: f64,
    pub yaw: f64,
    pub pitch: f64,
    pub fov: f64,
    pub roll: f32,
    // 旧版では調整済みの写真だけを保存していた。
    #[serde(default = "legacy_aligned")]
    pub aligned: bool,
}

fn legacy_aligned() -> bool {
    true
}

impl Calibration {
    pub fn position(&self, exif: Option<[f64; 2]>) -> Option<[f64; 2]> {
        (self.exif == exif).then_some(self.coordinates)
    }

    fn read(photo: &Overlay, eye: &Observer) -> Self {
        Self {
            coordinates: photo.coordinates,
            exif: photo.exif_coordinates,
            offset: photo.offset,
            height: eye.height(),
            yaw: eye.yaw,
            pitch: eye.pitch,
            fov: eye.fov,
            roll: photo.roll,
            aligned: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
enum Comparison {
    Split,
    Edges,
    Difference,
    Blend,
}

pub const BLEND_KEY: &str = "photo_blend_v1";

// 写真に固有の位置合わせやドラッグの途中経過は保存しない。
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct BlendSettings {
    comparison: Option<Comparison>,
    opacity: Option<u8>,
    divider: f32,
    swapped: bool,
}

impl Default for BlendSettings {
    fn default() -> Self {
        Self { comparison: None, opacity: None, divider: 0.5, swapped: false }
    }
}

impl BlendSettings {
    pub fn load(storage: Option<&dyn eframe::Storage>) -> Self {
        let mut saved: Self = storage.and_then(|s| eframe::get_value(s, BLEND_KEY)).unwrap_or_default();
        saved.opacity = saved.opacity.map(|v| v.min(100));
        if !saved.divider.is_finite() || !(0.01..=0.99).contains(&saved.divider) {
            saved.divider = 0.5;
        }
        saved
    }
}

struct Session {
    eye: Observer,
    value: Calibration,
    current: Option<Calibration>,
    review: Option<Review>,
    opacity: Option<u8>,
    names: bool,
}

enum Action {
    Start,
    Finish,
    Cancel,
    Revert,
    RestoreManual,
    UseAutomatic,
}

pub struct View {
    session: Option<Session>,
    pipeline: Option<crate::photo_compare::Pipeline>,
    pub blend: BlendSettings,
    photo_only: bool,
    terrain_ready: bool,
    dragging_divider: bool,
    pub editing: bool,
    zoom: f32,
    // 全体表示の幅・高さを単位とした中心の移動量。
    shift: Vec2,
    last: Option<Calibration>,
    position_pending: bool,
    applied: Option<(bool, Calibration)>,
    before_review: Option<Review>,
    before_current: Option<Calibration>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            blend: Default::default(),
            photo_only: false,
            terrain_ready: false,
            dragging_divider: false,
            session: None,
            pipeline: None,
            editing: false,
            zoom: 1.,
            shift: Vec2::ZERO,
            last: None,
            position_pending: true,
            applied: None,
            before_review: None,
            before_current: None,
        }
    }
}

impl View {
    pub fn opacity(&self) -> u8 {
        if self.photo_only { return 100; }
        self.blend.opacity
            .unwrap_or(if self.editing || self.comparison() != Comparison::Blend {
                50
            } else {
                100
            })
    }

    pub fn show_photo_only(&mut self) {
        self.photo_only = true;
    }

    fn comparison(&self) -> Comparison {
        if !self.terrain_ready {
            return Comparison::Blend;
        }
        self.blend.comparison.unwrap_or(if self.editing {
            Comparison::Split
        } else {
            Comparison::Blend
        })
    }

    pub fn comparison_callback(
        &mut self,
        state: Option<&eframe::egui_wgpu::RenderState>,
        rect: Rect,
        visible: Rect,
        photo: egui::TextureId,
        terrain: Option<egui::TextureId>,
    ) -> Option<egui::PaintCallback> {
        let edges = match self.comparison() {
            Comparison::Edges => true,
            Comparison::Difference => false,
            _ => return None,
        };
        let state = state?;
        let opacity = self.opacity();
        crate::photo_compare::draw(
            &mut self.pipeline,
            state,
            rect,
            visible,
            photo,
            terrain?,
            edges,
            opacity,
        )
    }

    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        names: &mut bool,
        terrain_ready: bool,
        can_revert: bool,
        can_restore_manual: bool,
        can_use_auto: bool,
    ) -> Option<Action> {
        let mut action = None;
        self.terrain_ready = terrain_ready;
        if terrain_ready { self.photo_only = false; }
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(if self.editing {
                    "位置合わせを終了"
                } else {
                    "位置合わせ"
                })
                .clicked()
            {
                action = Some(if self.editing {
                    Action::Finish
                } else {
                    Action::Start
                });
            }
            if self.editing
                && ui
                    .button("キャンセル")
                    .on_hover_text("位置合わせを始める前の状態に戻します")
                    .clicked()
            {
                action = Some(Action::Cancel);
            }
            if self.editing
                && can_use_auto
                && ui.button("自動結果を使う")
                    .on_hover_text("最後に成功した自動結果に切り替えます。手動設定は残ります")
                    .clicked()
            {
                action = Some(Action::UseAutomatic);
            }
            if self.editing
                && can_revert
                && ui
                    .button("手直しを取り消す")
                    .on_hover_text("手動設定を削除し、手直し前の自動結果に戻します")
                    .clicked()
            {
                action = Some(Action::Revert);
            }
            if self.editing
                && can_restore_manual
                && ui.button("前回の手動調整に戻す")
                    .on_hover_text("この写真で最後に手動調整した撮影地点、標高、向き、画角に戻します")
                    .clicked()
            {
                action = Some(Action::RestoreManual);
            }
            ui.checkbox(names, "山名を表示");
            if terrain_ready {
                for (mode, name) in [
                    (Comparison::Split, "左右比較"),
                    (Comparison::Edges, "輪郭比較"),
                    (Comparison::Difference, "差の絶対値"),
                    (Comparison::Blend, "重ね合わせ"),
                ] {
                    if ui
                        .selectable_label(self.comparison() == mode, name)
                        .clicked()
                    {
                        self.blend.comparison = Some(mode);
                    }
                }
                match self.comparison() {
                    Comparison::Split => {
                        if ui.button("写真と地形を入れ替え").clicked() {
                            self.blend.swapped = !self.blend.swapped;
                        }
                        ui.label("境界線を左右にドラッグ");
                    }
                    Comparison::Edges => {
                        ui.label("写真に地形の輪郭を水色で表示");
                    }
                    Comparison::Difference => {
                        ui.label("明るさの差が大きいほど白く表示");
                    }
                    Comparison::Blend => {}
                }
            }
            if self.comparison() != Comparison::Split {
                let mut opacity = self.opacity();
                if ui
                    .add(
                        egui::Slider::new(&mut opacity, 0..=100)
                            .text("写真の濃さ")
                            .suffix("%"),
                    )
                    .changed()
                {
                    self.photo_only = false;
                    self.blend.opacity = Some(opacity);
                }
            }
            if !self.editing {
                ui.label(format!("{:.0}%", self.zoom * 100.));
                if ui.button("全体表示").clicked() {
                    self.zoom = 1.;
                    self.shift = Vec2::ZERO;
                }
                ui.label("ホイールで拡大・縮小　左ドラッグで移動");
            }
        });
        action
    }

    // 境界をつかんだときだけ左ドラッグを使い、右ドラッグは常に位置合わせに渡す。
    pub fn move_divider(&mut self, response: &egui::Response, rect: Rect) -> bool {
        if self.comparison() != Comparison::Split || !rect.is_positive() {
            self.dragging_divider = false;
            return false;
        }
        let x = rect.left() + rect.width() * self.blend.divider;
        let near = |p: Pos2| rect.contains(p) && (p.x - x).abs() <= 10.;
        let (pressed, down, origin, pos) = response.ctx.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.press_origin(),
                i.pointer.interact_pos(),
            )
        });
        if pressed {
            self.dragging_divider =
                response.is_pointer_button_down_on() && origin.is_some_and(near);
        }
        let captured = self.dragging_divider;
        if captured && let Some(p) = pos {
            self.blend.divider = ((p.x - rect.left()) / rect.width()).clamp(0.01, 0.99);
        }
        if !down {
            self.dragging_divider = false;
        }
        if captured || response.hover_pos().is_some_and(near) {
            response
                .ctx
                .set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        captured
    }

    // 写真の一部だけを描く場合も、テクスチャ座標は元写真全体を基準にする。
    fn mesh(&self, texture: egui::TextureId, rect: Rect, visible: Rect) -> egui::Mesh {
        let mut mesh = egui::Mesh::with_texture(texture);
        if !rect.is_positive() {
            return mesh;
        }
        let mut patch = |area: Rect, color| {
            let uv = |p: Pos2| ((p - rect.min) / rect.size()).to_pos2();
            mesh.add_rect_with_uv(area, Rect::from_min_max(uv(area.min), uv(area.max)), color);
        };
        match self.comparison() {
            // GPU に写真を転送するまでのフレームでは通常の合成で表示する。
            Comparison::Edges | Comparison::Difference | Comparison::Blend => patch(
                rect,
                egui::Color32::WHITE.gamma_multiply(f32::from(self.opacity()) / 100.),
            ),
            Comparison::Split => {
                let mut area = visible;
                let x = visible.left() + visible.width() * self.blend.divider;
                if self.blend.swapped {
                    area.min.x = x;
                } else {
                    area.max.x = x;
                }
                patch(area, egui::Color32::WHITE);
            }
        }
        mesh
    }

    pub fn paint(&self, painter: &egui::Painter, texture: egui::TextureId, rect: Rect) {
        let visible = painter.clip_rect().intersect(rect);
        if !visible.is_positive() {
            return;
        }
        painter.add(self.mesh(texture, rect, visible));
        let rect = visible;
        if self.comparison() == Comparison::Split && rect.is_positive() {
            let x = rect.left() + rect.width() * self.blend.divider;
            let white = egui::Color32::WHITE;
            let dark = egui::Color32::from_black_alpha(180);
            painter.vline(x, rect.y_range(), (3., dark));
            painter.vline(x, rect.y_range(), (1., white));
            let p = egui::pos2(x, rect.top() + rect.height() * 0.82);
            painter.circle(p, 12., dark, (1., white));
            for sign in [-1_f32, 1.] {
                let arrow = |dx, dy| p + egui::vec2(sign * dx, dy);
                painter.add(egui::Shape::line(
                    vec![arrow(3., -4.), arrow(7., 0.), arrow(3., 4.)],
                    (1.5, white),
                ));
            }
        }
    }

    pub fn navigate(
        &mut self,
        canvas: Rect,
        frame: Rect,
        pointer: Option<Pos2>,
        scroll: f32,
        drag: Vec2,
    ) {
        if self.editing || !frame.is_positive() {
            return;
        }
        self.shift += drag / frame.size();
        if scroll != 0.
            && let Some(p) =
                pointer.filter(|p| canvas.contains(*p) && self.image(frame).contains(*p))
        {
            let zoom = (self.zoom * (scroll * 0.003).exp()).clamp(1., 16.);
            let anchor = (p - frame.center()) / frame.size();
            self.shift = anchor + (self.shift - anchor) * (zoom / self.zoom);
            self.zoom = zoom;
        }
        // 写真が表示領域より小さい軸は中央に固定し、大きい軸だけ端まで動かせる。
        let limit = ((Vec2::splat(self.zoom) - canvas.size() / frame.size()) * 0.5).max(Vec2::ZERO);
        self.shift = self.shift.clamp(-limit, limit);
    }

    // 移動後の両端の差から求めると、端数で LOD が切り替わってしまう。
    pub fn image_size(&self, frame: Rect) -> Vec2 {
        frame.size() * if self.editing { 1. } else { self.zoom }
    }

    pub fn image(&self, frame: Rect) -> Rect {
        if self.editing {
            return frame;
        }
        Rect::from_center_size(
            frame.center() + self.shift * frame.size(),
            self.image_size(frame),
        )
    }
}

impl Overlay {
    fn start_edit(&mut self, eye: &Observer, history: &History) {
        self.view.session = Some(Session {
            eye: eye.clone(),
            value: Calibration::read(self, eye),
            current: history.get(&self.source).copied(),
            review: history.reviews.get(&self.source).cloned(),
            names: self.names,
            opacity: self.view.blend.opacity,
        });
        self.view.editing = true;
    }

    fn cancel_edit(&mut self, eye: &mut Observer, history: &mut History) {
        let Some(old) = self.view.session.take() else {
            return;
        };
        self.alignment = Default::default();
        self.view.editing = false;
        self.view.applied = None;
        self.view.last = Some(old.value);
        self.view.position_pending = false;
        self.view.blend.opacity = old.opacity;
        self.names = old.names;
        self.roll = old.value.roll;
        self.offset = old.value.offset;
        *eye = old.eye;
        if let Some(current) = old.current {
            history.insert(self.source.clone(), current);
        } else {
            history.remove(&self.source);
        }
        if let Some(review) = old.review {
            history.reviews.insert(self.source.clone(), review);
        } else {
            history.reviews.remove(&self.source);
        }
    }

    fn previous_auto(&self, history: &History) -> Option<Calibration> {
        let review = history.reviews.get(&self.source)?;
        let reference = review.reference.as_ref()?;
        let auto = reference.original.as_ref()?.value;
        (review.location == self.location
            && auto.coordinates == self.coordinates
            && history.get(&self.source) == Some(&reference.manual)
            && auto != reference.manual)
            .then_some(auto)
    }

    fn latest_auto(&self, history: &History) -> Option<Calibration> {
        let auto = history.reviews.get(&self.source)?.latest.as_ref()?.value;
        (history.manual_active(&self.source, self.location)
            && auto.position(self.exif_coordinates) == Some(self.coordinates)
            && history.get(&self.source) != Some(&auto))
            .then_some(auto)
    }

    fn previous_manual(&self, history: &History) -> Option<Calibration> {
        let review = history.reviews.get(&self.source)?;
        let manual = review.reference.as_ref()?.manual;
        let latest = review.latest.as_ref()?.value;
        (review.location == self.location
            && manual.position(self.exif_coordinates) == Some(self.coordinates)
            && latest.coordinates == self.coordinates
            && history.get(&self.source) == Some(&latest)
            && manual != latest)
            .then_some(manual)
    }

    fn revert_manual(&mut self, eye: &mut Observer, history: &mut History, auto: Calibration) {
        let review = history.reviews.get_mut(&self.source).unwrap();
        review.latest = review.reference.take().and_then(|r| r.original);
        self.apply_saved(eye, history, auto);
    }

    // 保存済みの値を選び直すだけなので、新しい手動調整として記録しない。
    fn apply_saved(&mut self, eye: &mut Observer, history: &mut History, value: Calibration) {
        self.alignment = Default::default();
        history.insert(self.source.clone(), value);
        self.view.applied = None;
        self.view.last = None;
        self.restore(eye, history);
    }

    pub fn comparison_controls(
        &mut self,
        ui: &mut egui::Ui,
        eye: &mut Observer,
        history: &mut History,
        terrain_ready: bool,
    ) {
        let previous = self.previous_auto(history);
        let manual = self.previous_manual(history);
        let latest = self.latest_auto(history);
        match self
            .view
            .controls(ui, &mut self.names, terrain_ready, previous.is_some(), manual.is_some(), latest.is_some())
        {
            Some(Action::Start) => self.start_edit(eye, history),
            Some(Action::Finish) => {
                self.view.editing = false;
                self.view.session = None;
            }
            Some(Action::Cancel) => self.cancel_edit(eye, history),
            Some(Action::UseAutomatic) => {
                if let Some(value) = latest {
                    self.apply_saved(eye, history, value);
                }
            }
            Some(Action::RestoreManual) => {
                if let Some(value) = manual {
                    self.apply_saved(eye, history, value);
                }
            }
            Some(Action::Revert) => {
                if let Some(auto) = previous {
                    self.revert_manual(eye, history, auto);
                }
            }
            None => {}
        }
    }

    pub fn restore(&mut self, eye: &mut Observer, history: &History) {
        if self.view.last.is_some() {
            return;
        }
        if let Some(c) = history
            .get(&self.source)
            .filter(|c| c.position(self.exif_coordinates) == Some(self.coordinates))
        {
            self.set_eye(eye, c.offset, c.height);
            eye.yaw = c.yaw;
            eye.pitch = c.pitch;
            eye.fov = c.fov;
            self.roll = c.roll;
        }
        self.view.last = Some(Calibration::read(self, eye));
    }

    pub fn applied_candidate(&mut self, eye: &Observer, automatic: bool) {
        self.view.applied = Some((automatic, Calibration::read(self, eye)));
    }

    pub fn begin_alignment(&mut self, history: &History) {
        self.view.before_review = history.reviews.get(&self.source).cloned();
        self.view.before_current = history.get(&self.source).copied();
    }

    pub fn remember(&mut self, eye: &Observer, history: &mut History) {
        if self.view.last.is_none() || eye.world != self.camera_world() {
            return;
        }
        // 座標の手入力だけでも、次回の撮影地点として残す。
        let previous = history
            .get(&self.source)
            .and_then(|old| old.position(self.exif_coordinates))
            .or(self.exif_coordinates);
        // 入力した撮影地点は初回だけ登録し、キャンセル後に履歴を作り直さない。
        let new_position =
            std::mem::take(&mut self.view.position_pending) && previous != Some(self.coordinates);
        let value = Calibration::read(self, eye);
        // 候補の適用と「照合前に戻す」は手動の修正に数えない。
        if let Some((automatic, applied)) = self.view.applied.take() {
            let saved = Calibration {
                aligned: true,
                ..applied
            };
            if automatic {
                // 候補ボタンで明示的に選んだ場合は手動設定を残して表示を切り替える。
                history.save_result(&self.source, saved, self.location);
                history.insert(self.source.clone(), saved);
            } else {
                if let Some(old) = self.view.before_current {
                    history.insert(self.source.clone(), old);
                } else {
                    history.remove(&self.source);
                }
                if let Some(old) = &self.view.before_review {
                    history.reviews.insert(self.source.clone(), old.clone());
                } else {
                    history.reviews.remove(&self.source);
                }
            }
            self.view.last = Some(applied);
        }
        let aligned = self.view.editing && self.view.last != Some(value);
        if aligned {
            // 再照合後も手動のまま編集した場合、未採用の自動結果を手直し元にしない。
            let continuing = history.manual_active(&self.source, self.location);
            let review = history.review(&self.source, self.location);
            let original = if continuing {
                review.reference.as_ref().and_then(|r| r.original.clone())
            } else {
                review.latest.clone()
            };
            review.reference = Some(Reference {
                original: original.filter(|a| a.value.coordinates == value.coordinates),
                manual: Calibration {
                    aligned: true,
                    ..value
                },
            });
        }
        if new_position || aligned {
            history.insert(self.source.clone(), Calibration { aligned, ..value });
            self.view.last = Some(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restores_last_manual_after_retries_and_restart() -> anyhow::Result<()> {
        let ctx = egui::Context::default();
        let mut viewer = crate::Viewer::new(&ctx, crate::map::client()?, None);
        let world = crate::points::project(35., 138.);
        viewer.enter_observer_at(world, 0., true, None);
        let eye = viewer.observer.as_mut().unwrap();
        let mut photo = crate::photos::test_overlay(&ctx, world);
        let path = photo.source.clone();
        let mut history = History::default();
        photo.restore(eye, &history);
        photo.start_edit(eye, &history);
        assert!(photo.previous_manual(&history).is_none());
        photo.set_eye(eye, [21., -40.], 521.);
        photo.roll = 3.;
        eye.yaw = 0.3;
        eye.pitch = 0.7;
        eye.fov = 1.;
        photo.remember(eye, &mut history);
        let manual = history[&path];
        photo.begin_alignment(&history);
        eye.yaw = 1.;
        photo.applied_candidate(eye, true);
        photo.remember(eye, &mut history);
        assert!(photo.previous_manual(&history) == Some(manual));
        photo.apply_saved(eye, &mut history, manual);
        let retry = Calibration {
            yaw: 2., pitch: 0., roll: 0., fov: 0.6, offset: [0.; 2], height: 600., ..manual
        };
        history.automatic(path.clone(), retry, photo.location);
        let mut saved: History = ron::from_str(&ron::to_string(&history)?)?;
        saved.reviews = ron::from_str(&ron::to_string(&history.reviews)?)?;
        let mut reopened = crate::photos::test_overlay(&ctx, world);
        reopened.restore(eye, &saved);
        reopened.start_edit(eye, &saved);
        assert!(saved[&path] == manual);
        assert!(reopened.latest_auto(&saved) == Some(retry));
        reopened.apply_saved(eye, &mut saved, retry);
        reopened.remember(eye, &mut saved);
        assert!(saved[&path] == retry && reopened.latest_auto(&saved).is_none());
        reopened.start_edit(eye, &saved);
        let previous = reopened.previous_manual(&saved).unwrap();
        reopened.apply_saved(eye, &mut saved, previous);
        reopened.remember(eye, &mut saved);
        assert!(saved[&path] == manual);
        assert!(Calibration::read(&reopened, eye) == Calibration { aligned: false, ..manual });
        assert!(reopened.previous_manual(&saved).is_none());
        assert!(saved.reviews[&path].reference.as_ref().unwrap().original.is_none());
        reopened.cancel_edit(eye, &mut saved);
        assert!(saved[&path] == retry && reopened.previous_manual(&saved) == Some(manual));
        reopened.coordinates[0] += 1.;
        assert!(reopened.previous_manual(&saved).is_none());
        Ok(())
    }

    #[test]
    fn cancellation_restores_camera_and_reviews_and_can_undo_a_revert() -> anyhow::Result<()> {
        let ctx = egui::Context::default();
        let mut viewer = crate::Viewer::new(&ctx, crate::map::client()?, None);
        let world = crate::points::project(35., 138.);
        viewer.enter_observer_at(world, 0., true, None);
        let eye = viewer.observer.as_mut().unwrap();
        let mut photo = crate::photos::test_overlay(&ctx, world);
        let path = photo.source.clone();
        let mut history = History::default();
        photo.restore(eye, &history);
        let before = Calibration::read(&photo, eye);
        photo.start_edit(eye, &history);
        photo.set_eye(eye, [20., -40.], 521.);
        photo.roll = 3.;
        eye.yaw = 0.3;
        eye.pitch = 0.7;
        eye.fov = 1.;
        photo.remember(eye, &mut history);
        assert!(history.reviews[&path].reference.is_some());
        photo.cancel_edit(eye, &mut history);
        photo.remember(eye, &mut history);
        assert!(Calibration::read(&photo, eye) == before);
        assert!(!photo.view.editing && history.is_empty() && history.reviews.is_empty());

        let auto = Calibration {
            aligned: true,
            ..before
        };
        history.automatic(path.clone(), auto, photo.location);
        photo.start_edit(eye, &history);
        eye.yaw = 1.2;
        photo.remember(eye, &mut history);
        let manual = history[&path];
        let mut reopened = crate::photos::test_overlay(&ctx, world);
        reopened.restore(eye, &history);
        reopened.start_edit(eye, &history);
        let original = reopened.previous_auto(&history).unwrap();
        reopened.revert_manual(eye, &mut history, original);
        reopened.remember(eye, &mut history);
        assert!(history[&path] == auto && history.reviews[&path].reference.is_none());
        assert_eq!(eye.yaw, auto.yaw);
        reopened.cancel_edit(eye, &mut history);
        reopened.remember(eye, &mut history);
        assert!(history[&path] == manual && reopened.previous_auto(&history) == Some(auto));
        assert_eq!(eye.yaw, manual.yaw);
        Ok(())
    }

    #[test]
    fn comparison_preserves_photo_coordinates_and_covers_complementary_regions() {
        let rect = Rect::from_min_size(egui::pos2(21., 34.), egui::vec2(523., 315.));
        let mut view = View {
            editing: true,
            terrain_ready: true,
            blend: BlendSettings { divider: 0.3, ..Default::default() },
            ..Default::default()
        };
        let id = egui::TextureId::default();
        let mut area = 0.;
        for swapped in [false, true] {
            view.blend.swapped = swapped;
            let mesh = view.mesh(id, rect, rect);
            for v in &mesh.vertices {
                assert_eq!(v.color, egui::Color32::WHITE);
                assert!(rect.contains(v.pos));
                assert!((rect.min + v.uv.to_vec2() * rect.size()).distance(v.pos) < 0.001);
            }
            for patch in mesh.vertices.chunks_exact(4) {
                let r = Rect::from_points(&patch.iter().map(|v| v.pos).collect::<Vec<_>>());
                area += r.area();
                let fraction = if swapped { 0.7 } else { 0.3 };
                assert!((r.width() / rect.width() - fraction).abs() < 0.001);
            }
        }
        assert!((area - rect.area()).abs() < 0.1);
        view.terrain_ready = false;
        assert_eq!(view.mesh(id, rect, rect).vertices[0].color.a(), 128);
        view.terrain_ready = true;
        view.editing = false;
        assert_eq!(view.mesh(id, rect, rect).vertices.len(), 4);
    }

    #[test]
    fn switching_photos_keeps_comparison_settings_but_starts_a_fresh_view() {
        for mode in [Comparison::Edges, Comparison::Difference, Comparison::Blend, Comparison::Split] {
            let previous = View {
                blend: BlendSettings {
                    comparison: Some(mode),
                    opacity: Some(63),
                    divider: 0.32,
                    swapped: true,
                },
                editing: true,
                dragging_divider: true,
                zoom: 3.,
                ..Default::default()
            };
            let mut next = View::default();
            next.blend = previous.blend;
            assert!(!next.editing && !next.dragging_divider);
            assert_eq!(next.zoom, 1.);
            assert!(next.comparison() == Comparison::Blend);
            next.terrain_ready = true;
            for editing in [false, true, false] {
                next.editing = editing;
                assert!(next.comparison() == mode);
                assert_eq!(next.opacity(), 63);
                assert_eq!(next.blend.divider, 0.32);
                assert!(next.blend.swapped);
            }
        }
    }

    #[test]
    fn comparison_selection_survives_edit_mode_and_split_tracks_visible_area() {
        let mut view = View {
            terrain_ready: true,
            ..Default::default()
        };
        assert!(view.comparison() == Comparison::Blend);
        for mode in [
            Comparison::Edges,
            Comparison::Difference,
            Comparison::Blend,
            Comparison::Split,
        ] {
            view.blend.comparison = Some(mode);
            for editing in [false, true, false] {
                view.editing = editing;
                assert!(view.comparison() == mode);
            }
        }
        let image = Rect::from_min_size(egui::pos2(-100., -20.), egui::vec2(800., 400.));
        let visible = Rect::from_min_size(Pos2::ZERO, egui::vec2(400., 300.));
        let mesh = view.mesh(egui::TextureId::default(), image, visible);
        let right = mesh
            .vertices
            .iter()
            .max_by(|a, b| a.pos.x.total_cmp(&b.pos.x))
            .unwrap();
        assert_eq!(right.pos.x, 200.);
        assert_eq!(right.uv.x, 0.375);
        assert!(mesh.vertices.iter().all(|v| visible.contains(v.pos)));
    }

    #[test]
    fn divider_drag_changes_only_the_split_position() {
        let ctx = egui::Context::default();
        let mut view = View {
            editing: true,
            terrain_ready: true,
            ..Default::default()
        };
        let mut frame = |events| {
            let _ = ctx.run(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let (rect, response) = ui.allocate_exact_size(
                            egui::vec2(500., 300.),
                            egui::Sense::click_and_drag(),
                        );
                        view.move_divider(&response, rect);
                    });
                },
            );
        };
        let pos = egui::pos2(258., 158.);
        frame(vec![egui::Event::PointerMoved(pos)]);
        frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        }]);
        frame(vec![egui::Event::PointerMoved(pos + egui::vec2(100., 50.))]);
        assert!((view.blend.divider - 0.7).abs() < 0.01);
        assert!(view.dragging_divider);
        assert_eq!(view.zoom, 1.);
    }

    #[test]
    fn comparison_slider_is_available_in_both_modes() {
        let ctx = egui::Context::default();
        for comparison in [Comparison::Edges, Comparison::Difference] {
            let mut view = View {
                blend: BlendSettings { comparison: Some(comparison), ..Default::default() },
                terrain_ready: true,
                ..Default::default()
            };
            assert_eq!(view.opacity(), 50);
            view.blend.opacity = Some(72);
            for editing in [false, true] {
                view.editing = editing;
                let output = ctx.run(Default::default(), |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let mut names = true;
                        view.controls(ui, &mut names, true, false, false, false);
                    });
                });
                assert!(output.shapes.iter().any(
                    |s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "写真の濃さ")
                ));
                assert_eq!(view.opacity(), 72);
            }
        }
    }

    #[test]
    fn photo_opacity_follows_slider_across_modes() {
        let mut view = View::default();
        assert_eq!(view.opacity(), 100);
        view.editing = true;
        assert_eq!(view.opacity(), 50);
        view.blend.opacity = Some(27);
        view.editing = false;
        assert_eq!(view.opacity(), 27);
        view.show_photo_only();
        assert_eq!(view.opacity(), 100);
        assert_eq!(view.blend.opacity, Some(27));
        let _ = egui::Context::default().run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                view.controls(ui, &mut true, true, false, false, false);
            });
        });
        assert_eq!(view.opacity(), 27);
    }

    #[test]
    fn zoom_uses_margins_and_stops_panning_at_canvas_edges() {
        let canvas = Rect::from_min_size(egui::pos2(10., 20.), egui::vec2(800., 600.));
        for size in [egui::vec2(800., 300.), egui::vec2(300., 600.)] {
            let frame = Rect::from_center_size(canvas.center(), size);
            let mut view = View::default();
            view.navigate(canvas, frame, Some(frame.center()), 400., Vec2::ZERO);
            let image = view.image(frame);
            assert!(image.contains_rect(canvas));
            let margin = canvas.min + egui::vec2(20., 20.);
            assert!(!frame.contains(margin));
            view.navigate(canvas, frame, Some(margin), 100., Vec2::ZERO);
            assert!(view.image(frame).width() > image.width());
            for direction in [-1., 1.] {
                view.navigate(canvas, frame, None, 0., Vec2::splat(direction * 10000.));
                let moved = view.image(frame);
                let edge = if direction > 0. {
                    moved.min - canvas.min
                } else {
                    moved.max - canvas.max
                };
                assert!(edge.length() < 0.001);
            }
            view.navigate(canvas, frame, Some(canvas.center()), -2000., Vec2::ZERO);
            assert_eq!(view.image(frame), frame);
        }
    }

    #[test]
    fn zoom_preserves_anchor_and_survives_edit_mode() {
        let mut view = View::default();
        let frame = Rect::from_min_size(egui::pos2(20., 60.), egui::vec2(800., 400.));
        let p = egui::pos2(220., 360.);
        let uv = (p - frame.min) / frame.size();
        view.navigate(frame, frame, Some(p), 250., Vec2::ZERO);
        let enlarged = view.image(frame);
        assert!(enlarged.width() > frame.width());
        assert!((enlarged.min + enlarged.size() * uv).distance(p) < 0.001);
        view.navigate(frame, frame, None, 0., Vec2::splat(5000.));
        let moved = view.image(frame);
        assert_ne!(moved, enlarged);
        assert!(moved.min.distance(frame.min) < 0.001);
        view.editing = true;
        view.navigate(frame, frame, Some(p), -1000., Vec2::splat(-50.));
        assert_eq!(view.image(frame), frame);
        view.editing = false;
        assert_eq!(view.image(frame), moved);
        view.navigate(frame, frame, Some(p), -1000., Vec2::ZERO);
        assert_eq!(view.image(frame), frame);
    }
}
