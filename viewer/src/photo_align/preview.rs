//! 照合に使う線を、写真と景色モードのそれぞれの座標で重ねる。
use super::{Camera, Observer, detect, photos};
use eframe::egui::{self, Color32, Pos2, Rect};
use std::{
    path::Path,
    sync::{Arc, OnceLock, mpsc},
};
use yamamuki_terrain_view::TerrainView;

const PHOTO: Color32 = Color32::from_rgb(0, 241, 255);
const TERRAIN: Color32 = Color32::from_rgb(255, 174, 41);

pub(super) struct Trace {
    pub points: Vec<[f64; 2]>,
    pub pixel: bool,
    pub inner: Vec<detect::Line>,
    column: f64,
    width: usize,
}
impl Trace {
    pub fn aspect(&self) -> f64 {
        self.width as f64 * self.column / 2.
    }

    pub fn enough(&self) -> bool {
        self.points.len() * 2 >= self.width
            || (self.points.len() * 4 >= self.width
                && self.inner.iter().map(Vec::len).sum::<usize>() * 2 >= self.width)
    }
}

#[derive(Clone, Default)]
pub(super) struct Photo {
    cache: Arc<OnceLock<Result<Trace, String>>>,
}

impl Photo {
    pub fn extract(&self, path: &Path) -> anyhow::Result<&Trace> {
        self.cache
            .get_or_init(|| {
                let (image, panorama, pixel) = photos::alignment_image(path.to_owned())
                    .ok_or_else(|| "写真を読み込めません".to_string())?;
                let (mut points, inner) = detect::extract(&image).map_err(|e| e.to_string())?;
                if panorama && let Some(line) = detect::panorama_horizon(&image) {
                    points = line;
                }
                Ok(Trace {
                    pixel,
                    points,
                    inner,
                    column: 2. / image.height() as f64,
                    width: image.width(),
                })
            })
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}

type Eye = ([f64; 2], f64);
type Profile = (Option<Eye>, Vec<f64>, Vec<Vec<f64>>);
pub struct Preview {
    pub(super) photo: Photo,
    enabled: bool,
    show_photo: bool,
    show_terrain: bool,
    eye: Option<Eye>,
    angles: Vec<f64>,
    pending: Option<mpsc::Receiver<Profile>>,
    layers: Vec<Vec<f64>>,
    show_inner: bool,
}

impl Default for Preview {
    fn default() -> Self {
        Self {
            photo: Photo::default(),
            enabled: false,
            show_photo: true,
            show_terrain: true,
            eye: None,
            angles: Vec::new(),
            pending: None,
            layers: Vec::new(),
            show_inner: true,
        }
    }
}

impl Preview {
    pub fn controls(
        &mut self,
        ui: &mut egui::Ui,
        source: &Path,
        observer: &Observer,
        terrain: Option<&TerrainView>,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.enabled, "稜線を確認");
            if !self.enabled {
                return;
            }
            for (show, color, name) in [
                (&mut self.show_photo, PHOTO, "写真の稜線"),
                (&mut self.show_terrain, TERRAIN, "地形の稜線"),
            ] {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(22., 12.), egui::Sense::hover());
                stroke(
                    ui.painter(),
                    vec![rect.left_center(), rect.right_center()],
                    color,
                );
                ui.checkbox(show, name);
            }
            ui.checkbox(&mut self.show_inner, "手前の尾根も表示");
            let eye = terrain.map(|_| (observer.world, observer.height()));
            if ui
                .add_enabled(self.pending.is_none(), egui::Button::new("再抽出"))
                .clicked()
            {
                self.photo.cache = Default::default();
                self.eye = None;
                self.angles.clear();
            }
            if let Some(rx) = &self.pending {
                match rx.try_recv() {
                    Ok((at, angles, layers)) => {
                        self.layers = layers;
                        self.pending = None;
                        self.eye = at;
                        self.angles = angles;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
            }
            if eye != self.eye {
                self.angles.clear();
                self.eye = None;
            }
            if self.pending.is_none()
                && (self.photo.cache.get().is_none() || (self.show_terrain && self.eye != eye))
            {
                let (tx, rx) = mpsc::channel();
                self.pending = Some(rx);
                let ctx = ui.ctx().clone();
                let photo = self.photo.clone();
                let source = source.to_owned();
                let data = terrain
                    .filter(|_| self.show_terrain)
                    .map(|t| t.photo_terrain(observer.world, observer.height()));
                std::thread::spawn(move || {
                    let _ = photo.extract(&source);
                    let at = if data.is_some() { eye } else { None };
                    let (angles, _, layers) = data.map(|d| d.layers()).unwrap_or_default();
                    let _ = tx.send((at, angles, layers));
                    ctx.request_repaint();
                });
            }
            if self.pending.is_some() {
                ui.spinner();
            }
            if self.show_photo
                && let Some(Err(error)) = self.photo.cache.get()
            {
                ui.label(error);
            }
            if self.show_photo
                && let Some(Ok(trace)) = self.photo.cache.get()
                && !trace.enough()
            {
                ui.label("写真から抽出できた部分だけを表示しています。");
            }
            if self.show_terrain {
                if terrain.is_none() {
                    ui.label("地形を開くと地形の稜線も表示できます。");
                } else if self.pending.is_none() && !self.angles.iter().any(|v| v.is_finite()) {
                    ui.label("地形を読み込んでから「再抽出」を押してください。");
                }
            }
        });
    }

    pub fn paint(&self, painter: &egui::Painter, rect: Rect, observer: &Observer, roll: f32) {
        if !self.enabled {
            return;
        }
        let painter = painter.with_clip_rect(rect);
        if self.show_terrain
            && self.eye == Some((observer.world, observer.height()))
            && !self.angles.is_empty()
        {
            let camera = Camera::read(observer, roll);
            let mut path = Vec::new();
            for i in 0..=self.angles.len() {
                let angle = i as f64 * super::TAU / self.angles.len() as f64;
                let el = self.angles[i % self.angles.len()];
                if let Some(p) =
                    project(camera, rect, angle, el).filter(|&p| rect.expand(30.).contains(p))
                {
                    if camera.panorama_aspect > 0. && path.last().is_some_and(|q: &Pos2| q.distance(p) > rect.width() * 0.5) {
                        stroke(&painter, std::mem::take(&mut path), TERRAIN);
                    }
                    path.push(p);
                } else if !path.is_empty() {
                    stroke(&painter, std::mem::take(&mut path), TERRAIN);
                }
            }
            stroke(&painter, path, TERRAIN);
            if self.show_inner {
                let n = self.layers.len();
                for (i, column) in self.layers.iter().enumerate() {
                    let a = i as f64 * super::TAU / n as f64;
                    for &el in column {
                        let Some(p) =
                            project(camera, rect, a, el).filter(|&p| rect.expand(10.).contains(p))
                        else {
                            continue;
                        };
                        let Some(&next) = self.layers[(i + 1) % n]
                            .iter()
                            .min_by(|v, w| (*v - el).abs().total_cmp(&(*w - el).abs()))
                        else {
                            continue;
                        };
                        if (next - el).abs() < 0.004
                            && let Some(q) = project(camera, rect, a + super::TAU / n as f64, next)
                        {
                            if camera.panorama_aspect == 0. || p.distance(q) < rect.width() * 0.5 {
                                painter.line_segment([p, q], (2.4, TERRAIN));
                            }
                        }
                    }
                }
            }
        }
        if self.show_photo
            && let Some(Ok(trace)) = self.photo.cache.get()
        {
            for line in
                std::iter::once(&trace.points).chain(trace.inner.iter().filter(|_| self.show_inner))
            {
                let mut path = Vec::new();
                let mut prev = None::<f64>;
                for &[x, y] in line {
                    if prev.is_some_and(|a| (a - x).abs() > trace.column * 1.5) {
                        stroke(&painter, std::mem::take(&mut path), PHOTO);
                    }
                    path.push(
                        rect.center() + egui::vec2(x as f32, -y as f32) * (rect.height() / 2.),
                    );
                    prev = Some(x);
                }
                stroke(&painter, path, PHOTO);
            }
        }
    }
}

fn stroke(painter: &egui::Painter, path: Vec<Pos2>, color: Color32) {
    if path.len() < 2 {
        return;
    }
    let width = if color == TERRAIN { 4. } else { 2. };
    painter.add(egui::Shape::line(
        path.clone(),
        (width + 1.5, Color32::from_black_alpha(170)),
    ));
    painter.add(egui::Shape::line(path, (width, color)));
}

pub(super) fn project(camera: Camera, rect: Rect, bearing: f64, elevation: f64) -> Option<Pos2> {
    if !bearing.is_finite() || !elevation.is_finite() { return None; }
    let (right, forward) = (bearing - camera.heading).sin_cos();
    if camera.panorama_aspect > 0. {
        let scale = f64::from(rect.height()) / (2. * (camera.fov / 2.).tan());
        return Some(rect.center() + egui::emath::Rot2::from_angle(-camera.roll as f32)
            * egui::vec2((right.atan2(forward) * scale) as f32,
                (-(elevation.tan() + camera.pitch.tan()) * scale) as f32));
    }
    let (s, c) = camera.pitch.sin_cos();
    let up = elevation.tan();
    let depth = forward * c - up * s;
    if !depth.is_finite() || depth <= 0.001 {
        return None;
    }
    let scale = f64::from(rect.height()) / (2. * (camera.fov / 2.).tan() * depth);
    Some(
        rect.center()
            + egui::emath::Rot2::from_angle(-camera.roll as f32)
                * egui::vec2(
                    (scale * right) as f32,
                    (-scale * (forward * s + up * c)) as f32,
                ),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "YAMAMUKI_RIDGE_PHOTO に山の写真が必要"]
    fn reads_photo_and_reuses_trace() -> anyhow::Result<()> {
        let path = std::path::PathBuf::from(std::env::var_os("YAMAMUKI_RIDGE_PHOTO").unwrap());
        let preview = Preview::default();
        let trace = preview.photo.extract(&path)?;
        assert!(trace.enough() && !trace.inner.is_empty());
        eprintln!(
            "空との境界 {} 点、手前の尾根 {} 区間",
            trace.points.len(),
            trace.inner.len()
        );
        assert!(std::ptr::eq(trace, preview.photo.clone().extract(&path)?));
        Ok(())
    }

    use super::*;

    #[test]
    fn preview_toggles_each_line_and_preserves_gaps() -> anyhow::Result<()> {
        let ctx = egui::Context::default();
        let mut viewer = crate::Viewer::new(&ctx, crate::map::client()?, None);
        viewer.enter_observer_at([0.5; 2], 0., true, Some(0.));
        let observer = viewer.observer.unwrap();
        let mut preview = Preview {
            enabled: true,
            eye: Some((observer.world, observer.height())),
            angles: vec![0.; 720],
            ..Default::default()
        };
        let _ = preview.photo.cache.set(Ok(Trace {
            pixel: false,
            points: vec![[0.4, 0.1], [0.3, 0.2], [-0.3, 0.2], [-0.4, 0.1]],
            inner: vec![],
            column: 0.1,
            width: 20,
        }));
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(800., 600.));
        for (enabled, show_photo, show_terrain) in [
            (true, true, true),
            (true, false, true),
            (true, true, false),
            (false, true, true),
        ] {
            preview.enabled = enabled;
            preview.show_photo = show_photo;
            preview.show_terrain = show_terrain;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(rect),
                    ..Default::default()
                },
                |ctx| {
                    preview.paint(
                        &ctx.layer_painter(egui::LayerId::background()),
                        rect,
                        &observer,
                        0.,
                    );
                },
            );
            let count = |color: Color32| {
                output.shapes.iter().filter(|s|matches!(&s.shape,egui::Shape::Path(p) if p.stroke.color==egui::epaint::ColorMode::Solid(color))).count()
            };
            assert_eq!(count(PHOTO), if enabled && show_photo { 2 } else { 0 });
            assert_eq!(count(TERRAIN) > 0, enabled && show_terrain);
        }
        Ok(())
    }

    #[test]
    fn panorama_rays_agree_with_preview_across_north() {
        let rect = Rect::from_min_size(Pos2::ZERO, egui::vec2(1600., 400.));
        let camera = Camera { panorama_aspect: 4., heading: 6.2, pitch: 0.08, roll: -0.04, fov: 1.1 };
        for x in [-3.8, -1., 0., 2., 3.8] {
            let (a, e) = camera.ray([x, 0.1]);
            let expected = rect.center() + egui::vec2(200. * x as f32, -20.);
            assert!(project(camera, rect, a.rem_euclid(std::f64::consts::TAU), e).unwrap().distance(expected) < 0.001);
        }
    }

    #[test]
    fn preview_agrees_with_alignment_for_tilted_photo() {
        let camera = Camera {
            panorama_aspect: 0.,
            heading: 6.2,
            pitch: -0.12,
            fov: 0.82,
            roll: 0.08,
        };
        let rect = Rect::from_min_size(egui::pos2(35., 80.), egui::vec2(800., 600.));
        let (a, e) = camera.ray([0.6, 0.2]);
        let expected = rect.center() + egui::vec2(180., -60.);
        assert!(project(camera, rect, a, e).unwrap().distance(expected) < 0.001);
        assert!(project(camera, rect, a + std::f64::consts::PI, e).is_none());
        assert!(project(camera, rect, a, f64::NAN).is_none());
    }
}
