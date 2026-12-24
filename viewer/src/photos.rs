use eframe::egui;
use image::{DynamicImage, ImageDecoder, ImageReader};
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
};

mod panorama;

pub const EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp"];

pub fn recognizes(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            EXTENSIONS
                .iter()
                .any(|kind| extension.eq_ignore_ascii_case(kind))
        })
}

#[derive(Clone, Copy, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Location {
    coordinates: Option<[f64; 2]>,
    altitude: Option<f64>,
    direction: Option<f64>,
    direction_magnetic: bool,
    focal_35mm: Option<u16>,
    #[serde(default)]
    pub(crate) panorama: bool,
}

impl Location {
    fn coordinates_text(&self) -> String {
        self.coordinates.map_or_else(
            || "—".into(),
            |[latitude, longitude]| format!("{latitude:.6}, {longitude:.6}"),
        )
    }

    fn altitude_text(&self) -> String {
        self.altitude
            .map_or_else(|| "—".into(), |height| format!("{height:.1} m"))
    }

    fn direction_text(&self) -> String {
        self.direction.map_or_else(
            || "—".into(),
            |degrees| {
                let north = if self.direction_magnetic { "磁北" } else { "真北" };
                format!("{degrees:.1}°（{north}）")
            },
        )
    }

    fn true_direction(&self) -> Option<f64> {
        let direction = self.direction?;
        if !self.direction_magnetic {
            return Some(direction);
        }
        let [latitude, longitude] = self.coordinates?;
        let declination = west_declination(latitude, longitude)?;
        Some((direction - declination).rem_euclid(360.))
    }
}

// 国土地理院の磁気図 2020.0 年値。日本周辺の近似式で、西偏を正とする。
fn west_declination(latitude: f64, longitude: f64) -> Option<f64> {
    if !(20. ..=50.).contains(&latitude) || !(120. ..=154.).contains(&longitude) {
        return None;
    }
    let lat = latitude - 37.;
    let lon = longitude - 138.;
    let minutes = 15.822 + 18.462 * lat - 7.726 * lon + 0.007 * lat * lat
        - 0.007 * lat * lon
        - 0.655 * lon * lon;
    Some(8. + minutes / 60.)
}

fn arrow_points(origin: [f64; 2], direction: f64, length: f64) -> [[f64; 2]; 3] {
    let (east, north) = direction.to_radians().sin_cos();
    [(1., 0.), (0.72, -0.15), (0.72, 0.15)].map(|(forward, side)| {
        [
            (origin[0] + length * (forward * east + side * north)).rem_euclid(1.),
            (origin[1] + length * (-forward * north + side * east)).clamp(0., 1.),
        ]
    })
}

fn gps(bytes: &[u8]) -> Option<Location> {
    read_exif(bytes).map(|(location, _)| location)
}

fn read_exif(bytes: &[u8]) -> Option<(Location, bool)> {
    let bytes = bytes.strip_prefix(b"Exif\0\0").unwrap_or(bytes);
    let little = match bytes.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |offset: usize| {
        let raw = bytes.get(offset..offset.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(raw)
        } else {
            u16::from_be_bytes(raw)
        })
    };
    let u32_at = |offset: usize| {
        let raw = bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(raw)
        } else {
            u32::from_be_bytes(raw)
        })
    };
    let entry = |directory: usize, tag, kind, count| {
        let count_entries = usize::from(u16_at(directory)?);
        let start = directory.checked_add(2)?;
        bytes.get(start..start.checked_add(count_entries * 12)?)?;
        (0..count_entries)
            .map(|index| start + index * 12)
            .find_map(|offset| {
                (u16_at(offset)? == tag
                    && u16_at(offset + 2)? == kind
                    && u32_at(offset + 4)? == count)
                    .then_some(offset + 8)
            })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd = u32_at(4)? as usize;
    // 機種名は IFD0 の Model だけを参照する。画像の説明やファイル名では判定しない。
    let model = || -> Option<&[u8]> {
        let start = ifd.checked_add(2)?;
        let end = start.checked_add(usize::from(u16_at(ifd)?) * 12)?;
        bytes.get(start..end)?;
        for at in (start..end).step_by(12) {
            if u16_at(at)? == 0x0110 && u16_at(at + 2)? == 2 {
                let len = u32_at(at + 4)? as usize;
                let offset = u32_at(at + 8)? as usize;
                return bytes.get(offset..offset.checked_add(len)?);
            }
        }
        None
    };
    let pixel = model().is_some_and(|name| name.starts_with(b"Pixel "));
    let focal_35mm = entry(ifd, 0x8769, 4, 1).and_then(u32_at)
        .and_then(|exif| entry(exif as usize, 0xa405, 3, 1))
        .and_then(u16_at).filter(|&mm| mm > 0);
    let Some(directory) = entry(ifd, 0x8825, 4, 1).and_then(u32_at) else {
        return (pixel || focal_35mm.is_some()).then_some((Location { focal_35mm, ..Default::default() }, pixel));
    };
    let directory = directory as usize;
    let value_offset = |tag, count| Some(u32_at(entry(directory, tag, 5, count)?)? as usize);
    let rational = |offset: usize| {
        let numerator = u32_at(offset)?;
        let denominator = u32_at(offset.checked_add(4)?)?;
        (denominator != 0).then(|| f64::from(numerator) / f64::from(denominator))
    };
    let coordinate = |tag, positive, negative, maximum| {
        let offset = value_offset(tag + 1, 3)?;
        let degrees = rational(offset)?;
        let minutes = rational(offset.checked_add(8)?)?;
        let seconds = rational(offset.checked_add(16)?)?;
        let value = degrees + minutes / 60. + seconds / 3600.;
        if value > maximum || minutes >= 60. || seconds >= 60. {
            return None;
        }
        let reference = *bytes.get(entry(directory, tag, 2, 2)?)?;
        match reference {
            reference if reference == positive => Some(value),
            reference if reference == negative => Some(-value),
            _ => None,
        }
    };
    let coordinates = coordinate(1, b'N', b'S', 90.)
        .zip(coordinate(3, b'E', b'W', 180.))
        .map(|(latitude, longitude)| [latitude, longitude]);
    let altitude = value_offset(6, 1).and_then(rational).map(|height| {
        let reference = entry(directory, 5, 1, 1).and_then(|offset| bytes.get(offset));
        if reference == Some(&1) {
            -height
        } else {
            height
        }
    });
    let reference = entry(directory, 16, 2, 2).and_then(|offset| bytes.get(offset));
    let direction = value_offset(17, 1).and_then(rational).filter(|degrees| {
        (0. ..360.).contains(degrees) && matches!(reference, None | Some(b'T' | b'M'))
    });
    let location = Location {
        coordinates,
        altitude,
        direction,
        focal_35mm,
        panorama: false,
        direction_magnetic: direction.is_some() && reference == Some(&b'M'),
    };
    Some((location, pixel))
}

impl Location {
    fn input(&self, path: &Path, coordinates: [f64; 2]) -> crate::photo_align::BatchPhoto {
        crate::photo_align::BatchPhoto {
            path: path.to_owned(),
            coordinates,
            exif: self.coordinates,
            altitude: self.altitude,
            heading: self.true_direction().map(f64::to_radians),
            focal: self.focal_35mm.filter(|_| !self.panorama),
            panorama: self.panorama,
        }
    }
}

// 再評価では保存された向きや標高を初期値に使わず、写真から読み直す。
pub fn evaluation_input(
    path: &Path,
    manual: crate::photo_view::Calibration,
    expected: Option<Location>,
) -> anyhow::Result<(crate::photo_align::BatchPhoto, Location, [u32; 2])> {
    let mut decoder = ImageReader::open(path)?.with_guessed_format()?.into_decoder()?;
    let mut location = decoder.exif_metadata()?.and_then(|bytes| gps(&bytes)).unwrap_or_default();
    location.panorama = panorama::detected(path);
    anyhow::ensure!(
        location.coordinates == manual.exif && expected.is_none_or(|old| old == location),
        "保存時と Exif が異なります"
    );
    let (w, h) = decoder.dimensions();
    let size = if decoder.orientation()?.to_exif() >= 5 { [h, w] } else { [w, h] };
    Ok((location.input(path, manual.coordinates), location, size))
}

struct LoadedPhoto {
    pixel: bool,
    path: PathBuf,
    image: Option<egui::ColorImage>,
    location: Location,
}

impl LoadedPhoto {
    fn load(path: PathBuf) -> Self {
        Self::load_scaled(path, [56, 40])
    }

    fn load_scaled(path: PathBuf, [width, height]: [u32; 2]) -> Self {
        let mut photo = Self {
            pixel: false,
            path,
            image: None,
            location: Location::default(),
        };
        if let Ok(reader) =
            ImageReader::open(&photo.path).and_then(ImageReader::with_guessed_format)
            && let Ok(mut decoder) = reader.into_decoder()
        {
            (photo.location, photo.pixel) = decoder
                .exif_metadata()
                .ok()
                .flatten()
                .and_then(|bytes| read_exif(&bytes))
                .unwrap_or_default();
            photo.location.panorama = panorama::detected(&photo.path);
            let orientation = decoder.orientation().ok();
            if image::Limits::default()
                .reserve(decoder.total_bytes())
                .is_ok()
                && let Ok(mut image) = DynamicImage::from_decoder(decoder)
            {
                if let Some(orientation) = orientation {
                    image.apply_orientation(orientation);
                }
                let thumbnail = if image.width() <= width && image.height() <= height {
                    image.into_rgba8()
                } else {
                    image.thumbnail(width, height).into_rgba8()
                };
                photo.image = Some(egui::ColorImage::from_rgba_unmultiplied(
                    [thumbnail.width() as usize, thumbnail.height() as usize],
                    thumbnail.as_raw(),
                ));
            }
        }
        photo
    }
}

struct Photo {
    path: PathBuf,
    thumbnail: Option<egui::TextureHandle>,
    location: Location,
}

mod batch;

pub(crate) struct Pin {
    pub world: [f64; 2],
    pub direction: Option<f64>,
    height: f64,
}

impl Photo {
    fn pin(&self, history: &crate::photo_view::History) -> Option<Pin> {
        let saved = self.saved(history);
        let [lat, lon] = saved.map(|c| c.coordinates).or(self.location.coordinates)?;
        let world = crate::points::project(lat, lon);
        if let Some(c) = saved.filter(|c| c.aligned) {
            // 保存した視線は真北基準。Exif の磁北補正は重ねて適用しない。
            return Some(Pin {
                world: adjusted_world(world, c.offset),
                direction: Some((-c.yaw.to_degrees()).rem_euclid(360.)),
                height: c.height,
            });
        }
        Some(Pin {
            world,
            direction: self.location.true_direction(),
            height: self.location.altitude.unwrap_or(0.),
        })
    }
}

enum LoadEvent {
    Found(usize, Option<String>),
    Photo(LoadedPhoto),
}

// ドロップされた順序を保ち、フォルダー内はパス順に並べる。
// 同時に指定された親子フォルダーや個別の写真が重なっても、追加は 1 回だけにする。
fn collect_photos(paths: Vec<PathBuf>) -> (Vec<PathBuf>, Option<String>) {
    let mut photos = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut skipped = false;
    for path in paths {
        if !path.is_dir() {
            if recognizes(&path) && seen.insert(path.clone()) {
                photos.push(path);
            }
            continue;
        }
        let start = photos.len();
        let mut folders = vec![path];
        while let Some(folder) = folders.pop() {
            if !seen.insert(folder.clone()) {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(folder) else {
                skipped = true;
                continue;
            };
            for entry in entries {
                let Ok((path, kind)) = entry.and_then(|e| Ok((e.path(), e.file_type()?))) else {
                    skipped = true;
                    continue;
                };
                // リンク先のフォルダーはたどらず、循環を避ける。
                if kind.is_dir() {
                    folders.push(path);
                } else if kind.is_file() && recognizes(&path) && seen.insert(path.clone()) {
                    photos.push(path);
                }
            }
        }
        photos[start..].sort();
    }
    let notice = if skipped {
        Some("読み取れないフォルダーやファイルをスキップしました。".into())
    } else if photos.is_empty() {
        Some("フォルダーに JPEG、PNG、WebP の写真がありません。".into())
    } else {
        None
    };
    (photos, notice)
}

#[derive(Default)]
pub struct List {
    batch: batch::Batch,
    photos: Vec<Photo>,
    selected: Option<usize>,
    pending: usize,
    worker: Option<(mpsc::Sender<Vec<PathBuf>>, mpsc::Receiver<LoadEvent>)>,
    notice: Option<String>,
    list_height: Option<f32>,
    position_input: Option<(usize, String)>,
    preview_job: Option<(usize, mpsc::Receiver<Option<egui::ColorImage>>)>,
    preview: Option<(usize, Option<egui::TextureHandle>)>,
}

fn parse_position(text: &str) -> Option<[f64; 2]> {
    let text = text.trim();
    let (lat, lon) = text.split_once([',', '，']).or_else(|| text.split_once(char::is_whitespace))?;
    let lat = lat.trim().parse().ok()?;
    let lon = lon.trim().parse().ok()?;
    ((-85.05112878..=85.05112878).contains(&lat) && (-180.0..=180.0).contains(&lon))
        .then_some([lat, lon])
}

pub fn adjusted_world(origin: [f64; 2], [east, north]: [f64; 2]) -> [f64; 2] {
    if east == 0. && north == 0. {
        return origin;
    }
    let [lat, lon] = crate::points::unproject(origin);
    let meters_per_degree = 6_378_137.0_f64.to_radians();
    let lon = lon + east / (meters_per_degree * lat.to_radians().cos());
    crate::points::project(lat + north / meters_per_degree, (lon + 180.).rem_euclid(360.) - 180.)
}

pub fn alignment_image(path: PathBuf) -> Option<(egui::ColorImage, bool, bool)> {
    let photo = LoadedPhoto::load_scaled(path, [1000, 1000]);
    Some((photo.image?, photo.location.panorama, photo.pixel))
}

pub struct Overlay {
    pub view: crate::photo_view::View,
    pub coordinates: [f64; 2],
    pub exif_coordinates: Option<[f64; 2]>,
    pub location: Location,
    pub alignment: crate::photo_align::Alignment,
    pub preview: crate::photo_align::Preview,
    pub recorded_heading: Option<f64>,
    pub recorded_fov: Option<f64>,
    pub source: PathBuf,
    pub world: [f64; 2],
    pub offset: [f64; 2],
    initial_height: Option<f64>,
    pub(crate) texture: egui::TextureHandle,
    pub roll: f32,
    pub names: bool,
}

impl Overlay {
    pub fn altitude(&self) -> Option<f64> {
        self.location.altitude.filter(|height| height.is_finite())
    }

    pub fn camera_world(&self) -> [f64; 2] {
        adjusted_world(self.world, self.offset)
    }

    pub fn set_eye(&mut self, observer: &mut crate::Observer, offset: [f64;2], height:f64) {
        self.offset = offset;
        // 横移動で地面の標高が変わっても撮影高度は動かさない。
        observer.world = self.camera_world();
        observer.camera_ground_elevation = Some(0.);
        observer.eye_offset = height;
        observer.height_revision = None;
    }

    pub fn controls(&mut self, ui: &mut egui::Ui, observer: &mut crate::Observer, altitude: Option<f64>, history: &mut crate::photo_view::History, terrain_ready: bool) {
        // Exif の高度が地面より低ければ、景色モードの既定の高さから始める。
        if self.initial_height.is_none()
            && let Some(height) = altitude.filter(|&h| h > observer.terrain_elevation.unwrap_or(0.))
        {
            self.set_eye(observer, self.offset, height);
        }
        let initial = *self.initial_height.get_or_insert(observer.height());
        observer.panorama_aspect = if self.location.panorama {
            let [w, h] = self.texture.size();
            w as f64 / h as f64
        } else { 0. };
        self.restore(observer, history);
        let aspect = observer.panorama_aspect;
        if aspect > 0. {
            observer.fov = observer.fov.min(crate::photo_align::max_fov(aspect));
            ui.label(format!("パノラマ（円筒投影）　水平画角 {:.2}°", (2. * aspect * (observer.fov / 2.).tan()).to_degrees()));
        }
        self.comparison_controls(ui, observer, history, terrain_ready);
        if !self.view.editing {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("撮影地点の補正");
            for (label, offset) in ["東へ", "北へ"].into_iter().zip(&mut self.offset) {
                ui.label(label);
                ui.add(egui::DragValue::new(offset).speed(0.5).range(-10000.0..=10000.0).suffix(" m"));
            }
            ui.label("視点標高");
            let mut height = observer.height();
            let edit = ui.add(egui::DragValue::new(&mut height).speed(0.25).suffix(" m"));
            let reset = ui.button("撮影地点と標高を戻す").clicked();
            if reset {
                self.offset = [0.; 2];
                height = initial;
            }
            let world = self.camera_world();
            if world != observer.world || edit.changed() || reset {
                self.set_eye(observer,self.offset,height);
            }
            ui.label("西・南はマイナス");
        });
        ui.horizontal_wrapped(|ui| {
            ui.strong("写真の位置合わせ");
            ui.label("地形の回転");
            ui.add(
                egui::DragValue::new(&mut self.roll)
                    .speed(0.1)
                    .range(-180.0..=180.0)
                    .suffix("°"),
            );
            let limit = 1.5_f64.to_degrees();
            if aspect > 0. {
                let mut horizontal = (2. * aspect * (observer.fov / 2.).tan()).to_degrees();
                ui.label("水平画角");
                let horizontal_degrees = |fov: f64| (2. * aspect * (fov / 2.).tan()).to_degrees();
                let range = horizontal_degrees(crate::OBSERVER_MIN_FOV_DEGREES.to_radians())
                    ..=horizontal_degrees(crate::photo_align::max_fov(aspect));
                if ui.add(egui::DragValue::new(&mut horizontal).speed(0.1).range(range).suffix("°")).changed() {
                    observer.fov = 2. * (horizontal.to_radians() / (2. * aspect)).atan();
                }
            }
            for (label, angle, range, bearing) in [
                ("方角", &mut observer.yaw, 0.0..=360.0, true),
                ("上下", &mut observer.pitch, -limit..=limit, false),
                ("縦画角", &mut observer.fov, crate::OBSERVER_MIN_FOV_DEGREES..=100.0, false),
            ].into_iter().take(if aspect > 0. { 2 } else { 3 }) {
                let mut degrees = angle.to_degrees();
                if bearing {
                    degrees = (-degrees).rem_euclid(360.);
                }
                ui.label(label);
                let field = egui::DragValue::new(&mut degrees).speed(0.01).max_decimals(4).range(range).suffix("°");
                if ui.add(field).changed() {
                    *angle = if bearing { -degrees } else { degrees }.to_radians();
                }
            }
        });
    }

    pub fn frame(&self, bounds: egui::Rect) -> egui::Rect {
        crate::snapshot::fit_snapshot_canvas(bounds, self.texture.size_vec2().into())
    }

    pub fn contains(&self, rect: egui::Rect, point: egui::Pos2) -> bool {
        rect.contains(point)
    }

    pub fn paint(&self, painter: &egui::Painter, rect: egui::Rect) {
        self.view.paint(&painter.with_clip_rect(rect), self.texture.id(), rect);
    }
}

impl List {
    fn overlay_button(&mut self, ui: &mut egui::Ui, history: &crate::photo_view::History, switching: bool) -> Option<Overlay> {
        let index = self.selected?;
        let exif = self.photos[index].location.coordinates;
        let initial = history.get(&self.photos[index].path)
            .and_then(|saved| saved.position(exif))
            .or(exif);
        if self.position_input.as_ref().map(|p| p.0) != Some(index) {
            let text = initial.map_or_else(String::new, |[lat, lon]| format!("{lat}, {lon}"));
            self.position_input = Some((index, text));
        }
        let (_, input) = self.position_input.as_mut()?;
        let texture = self.preview.as_ref().filter(|p| p.0 == index)?.1.as_ref()?;
        let [lat, lon] = if switching && initial.is_some() && !self.batch.running() {
            initial?
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.label("撮影地点");
                ui.add(
                    egui::TextEdit::singleline(input)
                        .desired_width(185.)
                        .hint_text("緯度, 経度"),
                );
                let position = parse_position(input);
                let start = ui.add_enabled(
                    position.is_some() && !self.batch.running(),
                    egui::Button::new("写真ビュー"),
                );
                if position.is_none() {
                    ui.label("緯度, 経度を入力してください（例 35.5, 138.25）");
                }
                if start.clicked() { position } else { None }
            }).inner?
        };
        Some(Overlay {
            view: Default::default(),
            coordinates: [lat, lon],
            exif_coordinates: exif,
            location: self.photos[index].location,
            alignment: Default::default(),
            preview: Default::default(),
            recorded_heading: self.photos[index].location.true_direction().map(f64::to_radians),
            recorded_fov: self.photos[index].location.focal_35mm.filter(|_| !self.photos[index].location.panorama).map(|mm| {
                let [w,h] = texture.size().map(|v|v as f64);
                crate::photo_align::vertical_fov(mm, w / h)
            }),
            source: self.photos[index].path.clone(),
            offset: [0.; 2],
            initial_height: None,
            world: crate::points::project(lat, lon),
            texture: texture.clone(),
            roll: 0.,
            names: true,
        })
    }

    pub fn add(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let (send, _) = self.worker.get_or_insert_with(|| {
            let (send, requests) = mpsc::channel();
            let (results, receive) = mpsc::channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                for paths in requests {
                    let (photos, notice) = collect_photos(paths);
                    if results.send(LoadEvent::Found(photos.len(), notice)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                    for path in photos {
                        if results.send(LoadEvent::Photo(LoadedPhoto::load(path))).is_err() {
                            return;
                        }
                        ctx.request_repaint();
                    }
                }
            });
            (send, receive)
        });
        if send.send(paths).is_ok() {
            // 列挙中の 1 件を、列挙が済んだら写真の枚数に置き換える。
            self.pending += 1;
            self.notice = None;
        }
    }

    pub fn receive(&mut self, ctx: &egui::Context) {
        if let Some((_, receive)) = &self.worker {
            while let Ok(event) = receive.try_recv() {
                self.pending -= 1;
                let photo = match event {
                    LoadEvent::Found(count, notice) => {
                        self.pending += count;
                        self.notice = notice;
                        continue;
                    }
                    LoadEvent::Photo(photo) => photo,
                };
                self.photos.push(Photo {
                    path: photo.path,
                    thumbnail: photo
                        .image
                        .map(|image| ctx.load_texture("写真", image, Default::default())),
                    location: photo.location,
                });
            }
        }
    }

    pub fn is_visible(&self) -> bool {
        self.pending > 0 || !self.photos.is_empty() || self.notice.is_some()
    }

    pub fn selected_pin(&self, history: &crate::photo_view::History) -> Option<Pin> {
        self.photos[self.selected?].pin(history)
    }

    pub fn paint_pins(
        &mut self,
        painter: &egui::Painter,
        rect: egui::Rect,
        click: Option<egui::Pos2>,
        terrain_visible: bool,
        history: &crate::photo_view::History,
        project: impl Fn([f64; 2], f64) -> Option<(egui::Pos2, f64)>,
    ) -> bool {
        let painter = painter.with_clip_rect(rect);
        let mut picked = None;
        let photos = self.photos.iter().enumerate();
        // 同じ場所に写真が重なっても、選択中のサムネイルを手前に出す。
        for (index, photo) in photos
            .clone()
            .filter(|(index, _)| Some(*index) != self.selected)
            .chain(photos.filter(|(index, _)| Some(*index) == self.selected))
        {
            let Some(pin) = photo.pin(history) else {
                continue;
            };
            let world = pin.world;
            let height = if terrain_visible { pin.height } else { 0. };
            let projected = project(world, height).map(|(anchor, scale)| (anchor, scale, height)).or_else(|| {
                // 海面下で投影できないピンは、矢印も標高 0 m にそろえる。
                (height < 0.).then(|| project(world, 0.)).flatten().map(|(anchor, scale)| (anchor, scale, 0.))
            });
            let Some((anchor, scale, height)) = projected.filter(|(anchor, _, _)| rect.contains(*anchor)) else {
                continue;
            };
            let selected = Some(index) == self.selected;
            let color = if selected {
                crate::appearance::ACCENT
            } else {
                crate::appearance::INK
            };
            if selected && let Some(direction) = pin.direction {
                let [tip, left, right] = arrow_points(world, direction, 72. / scale)
                    .map(|point| project(point, height).map(|(position, _)| position));
                if let Some(tip) = tip {
                    let segments = [
                        Some([anchor, tip]),
                        left.map(|left| [left, tip]),
                        right.map(|right| [right, tip]),
                    ];
                    for stroke in [
                        egui::Stroke::new(6_f32, crate::appearance::PAPER),
                        egui::Stroke::new(3_f32, color),
                    ] {
                        for segment in segments.into_iter().flatten() {
                            painter.line_segment(segment, stroke);
                        }
                    }
                }
            }
            let Some(thumbnail) = &photo.thumbnail else {
                painter.circle(
                    anchor,
                    4.,
                    color,
                    egui::Stroke::new(1_f32, crate::appearance::PAPER),
                );
                if click.is_some_and(|position| position.distance(anchor) <= 6.) {
                    picked = Some(index);
                }
                continue;
            };
            let size = thumbnail.size_vec2();
            let image =
                egui::Rect::from_center_size(anchor - egui::vec2(0., size.y * 0.5 + 9.), size);
            let frame = image.expand(3.);
            let mut target = frame;
            target.extend_with(anchor);
            if click.is_some_and(|position| target.expand(2.).contains(position)) {
                picked = Some(index);
            }
            painter.add(egui::Shape::convex_polygon(
                vec![
                    anchor,
                    frame.center_bottom() + egui::vec2(-5., -1.),
                    frame.center_bottom() + egui::vec2(5., -1.),
                ],
                color,
                egui::Stroke::NONE,
            ));
            painter.rect_filled(frame, 4, crate::appearance::PAPER);
            painter.rect_stroke(
                frame,
                4,
                egui::Stroke::new(if selected { 2_f32 } else { 1_f32 }, color),
                egui::StrokeKind::Inside,
            );
            painter.image(
                thumbnail.id(),
                image,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                egui::Color32::WHITE,
            );
        }
        if let Some(index) = picked {
            self.selected = self.batch.select(index, egui::Modifiers::NONE);
            painter.ctx().request_repaint();
        }
        picked.is_some()
    }

    pub fn poll_batch(&mut self, history: &mut crate::photo_view::History) {
        self.batch.poll(history, &self.photos);
    }

    pub fn show(&mut self, ui: &mut egui::Ui, history: &crate::photo_view::History, terrain: Option<&yamamuki_terrain_view::TerrainView>) -> (Option<[f64; 2]>, Option<Overlay>) {
        let mut clear = false;
        ui.horizontal(|ui| {
            ui.strong("写真一覧");
            if self.pending > 0 {
                ui.spinner();
                ui.label(format!("読み込み中 {} 件", self.pending));
            }
            clear = ui.add_enabled(!self.batch.running(), egui::Button::new("閉じる")).clicked();
        });
        if clear {
            *self = Self::default();
            return (None, None);
        }
        if let Some(notice) = &self.notice {
            ui.label(notice);
        }
        self.batch.controls(&mut self.selected, ui, &self.photos, history, terrain);
        let available = (ui.available_height() - 16.).max(0.);
        let minimum = (available / 2.).min(110.);
        let maximum = available - minimum;
        let height = self
            .list_height
            .unwrap_or(available * 0.40)
            .clamp(minimum, maximum);
        let (_, table_rect) = ui.allocate_space(egui::vec2(ui.available_width(), height));
        let mut table_ui = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("photo-table")
                .max_rect(table_rect),
        );
        table_ui.set_clip_rect(ui.clip_rect().intersect(table_rect));
        let selected = self.show_table(&mut table_ui, (height - 30.).max(0.), history);

        let (_, splitter_rect) = ui.allocate_space(egui::vec2(ui.available_width(), 8.));
        let splitter = ui
            .interact(
                splitter_rect,
                egui::Id::new("photo-list-splitter"),
                egui::Sense::drag(),
            )
            .on_hover_cursor(egui::CursorIcon::ResizeVertical);
        let delta = splitter.drag_delta().y;
        if delta != 0. {
            self.list_height = Some((height + delta).clamp(minimum, maximum));
            ui.ctx().request_repaint();
        }
        let color = if splitter.hovered() || splitter.dragged() {
            crate::appearance::ACCENT
        } else {
            crate::appearance::LINE
        };
        ui.painter().hline(
            splitter_rect.x_range(),
            splitter_rect.center().y,
            (2_f32, color),
        );
        self.load_preview(ui);
        let overlay = self.overlay_button(ui, history, false);
        self.show_preview(ui);
        (selected, overlay)
    }

    pub fn show_browser(&mut self, ui: &mut egui::Ui, history: &crate::photo_view::History, current: &Path) -> Option<Overlay> {
        let switching = self.selected.is_some_and(|index| self.photos[index].path != current);
        if switching {
            self.load_preview(ui);
        }
        ui.horizontal(|ui| {
            ui.strong("写真一覧");
            // 読み込み中も一覧の行が動かないよう、見出しの横に表示する。
            if self.pending > 0 || (switching && self.preview.is_none()) {
                ui.spinner();
            }
            if self.pending > 0 {
                ui.label(format!("読み込み中 {} 件", self.pending));
            }
        });
        if let Some(notice) = &self.notice {
            ui.label(notice);
        }
        let mut overlay = None;
        if switching && let Some((_, texture)) = &self.preview {
            if texture.is_some() {
                overlay = self.overlay_button(ui, history, true);
            } else {
                ui.label("写真を表示できません");
            }
        }
        self.show_table(ui, (ui.available_height() - 36.).max(0.), history);
        overlay
    }

    fn load_preview(&mut self, ui: &mut egui::Ui) {
        let reply =
            self.preview_job
                .as_ref()
                .and_then(|(index, receiver)| match receiver.try_recv() {
                    Ok(image) => Some((*index, image)),
                    Err(mpsc::TryRecvError::Disconnected) => Some((*index, None)),
                    Err(mpsc::TryRecvError::Empty) => None,
                });
        if let Some((index, image)) = reply {
            self.preview_job = None;
            ui.ctx().request_repaint();
            if Some(index) == self.selected {
                self.preview = Some((
                    index,
                    image.map(|image| {
                        ui.ctx()
                            .load_texture("写真の拡大表示", image, Default::default())
                    }),
                ));
            }
        }
        let Some(index) = self.selected else {
            return;
        };
        if self
            .preview
            .as_ref()
            .is_some_and(|(loaded, _)| *loaded != index)
        {
            self.preview = None;
        }
        if self.preview.is_none() && self.preview_job.is_none() {
            let path = self.photos[index].path.clone();
            let (send, receive) = mpsc::channel();
            let ctx = ui.ctx().clone();
            self.preview_job = Some((index, receive));
            let side = ctx.input(|i| i.max_texture_side.min(4096)) as u32;
            std::thread::spawn(move || {
                let _ = send.send(LoadedPhoto::load_scaled(path, [side, side]).image);
                ctx.request_repaint();
            });
        }
    }

    fn show_preview(&self, ui: &mut egui::Ui) {
        let Some(index) = self.selected else { return };
        let location = &self.photos[index].location;
        ui.horizontal_wrapped(|ui| {
            if location.panorama { ui.strong("パノラマ"); }
            ui.label(format!("座標 {}", location.coordinates_text()));
            ui.label(format!("高度 {}", location.altitude_text()));
            ui.label(format!("方角 {}", location.direction_text()));
        });
        ui.centered_and_justified(|ui| {
            let preview = self
                .preview
                .as_ref()
                .and_then(|(_, texture)| texture.as_ref());
            if let Some(texture) = preview.or(self.photos[index].thumbnail.as_ref()) {
                let size = texture.size_vec2();
                let available = ui.available_size();
                let scale = (available.x / size.x).min(available.y / size.y);
                if scale > 0. {
                    ui.image((texture.id(), size * scale));
                }
            } else if self.preview_job.is_some() {
                ui.spinner();
            } else {
                ui.label("写真を表示できません");
            }
        });
    }

    fn show_table(&mut self, ui: &mut egui::Ui, height: f32, history: &crate::photo_view::History) -> Option<[f64; 2]> {
        let mut next = None;
        egui::ScrollArea::horizontal()
            .id_salt("photo-columns")
            .show(ui, |ui| {
                ui.set_min_width(584.);
                egui_extras::TableBuilder::new(ui)
                    .id_salt("photos")
                    .striped(true)
                    .sense(egui::Sense::click())
                    .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                    .min_scrolled_height(0.)
                    .max_scroll_height(height)
                    .column(egui_extras::Column::exact(72.))
                    .column(egui_extras::Column::exact(86.))
                    .column(egui_extras::Column::remainder().at_least(60.).clip(true))
                    .column(egui_extras::Column::initial(154.).clip(true))
                    .column(egui_extras::Column::initial(68.).clip(true))
                    .column(egui_extras::Column::initial(104.).clip(true))
                    .resizable(true)
                    .header(24., |mut header| {
                        for title in ["サムネイル", "位置合わせ", "ファイル名", "座標", "高度", "方角"] {
                            header.col(|ui| {
                                ui.label(title);
                            });
                        }
                    })
                    .body(|body| {
                        body.rows(44., self.photos.len(), |mut row| {
                            let index = row.index();
                            let photo = &self.photos[index];
                            row.set_selected(self.batch.contains(index));
                            row.col(|ui| {
                                ui.centered_and_justified(|ui| {
                                    if let Some(texture) = &photo.thumbnail {
                                        ui.image((texture.id(), texture.size_vec2()));
                                    } else {
                                        ui.add(egui::Label::new("—").selectable(false));
                                    }
                                });
                            });
                            row.col(|ui| self.batch.cell(ui, photo, history));
                            row.col(|ui| {
                                let name = photo
                                    .path
                                    .file_name()
                                    .unwrap_or(photo.path.as_os_str())
                                    .to_string_lossy();
                                ui.add(egui::Label::new(name).truncate().selectable(false))
                                    .on_hover_text(photo.path.display().to_string());
                            });
                            row.col(|ui| {
                                let coordinates = photo.location.coordinates_text();
                                ui.add(egui::Label::new(&coordinates).truncate().selectable(false))
                                    .on_hover_text(coordinates);
                            });
                            row.col(|ui| {
                                ui.add(
                                    egui::Label::new(photo.location.altitude_text())
                                        .selectable(false),
                                );
                            });
                            row.col(|ui| {
                                let direction = photo.location.direction_text();
                                ui.add(egui::Label::new(&direction).truncate().selectable(false))
                                    .on_hover_text(direction);
                            });
                            let response = row.response();
                            if response.clicked() {
                                self.selected = self.batch.select(index, response.ctx.input(|i| i.modifiers));
                                if self.selected == Some(index) {
                                    next = photo.pin(history).map(|pin| pin.world);
                                }
                                response.ctx.request_repaint();
                            }
                        });
                    });
            });
        next
    }
}

#[cfg(test)]
pub fn test_overlay(ctx: &egui::Context, world: [f64;2]) -> Overlay {
    Overlay {
        view: Default::default(),
        coordinates: crate::points::unproject(world),
        exif_coordinates: None,
        location: Location::default(),
        alignment: Default::default(),
        preview: Default::default(),
        recorded_heading: None,
        recorded_fov: None,
        source: "photo.jpg".into(),
        offset: [0.; 2],
        initial_height: None,
        world,
        texture: ctx.load_texture("写真", egui::ColorImage::new([40, 20], egui::Color32::WHITE), Default::default()),
        roll: 0.,
        names: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::App as _;
    use image::{
        ImageEncoder,
        codecs::{jpeg::JpegEncoder, png::PngEncoder, webp::WebPEncoder},
    };

    // GPS 情報を持つ最小限の TIFF を用意する。
    fn exif(little: bool) -> Vec<u8> {
        let mut bytes = vec![0; 202];
        let u16 = |value: u16| {
            if little {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            }
        };
        let u32 = |value: u32| {
            if little {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            }
        };
        bytes[..2].copy_from_slice(if little { b"II" } else { b"MM" });
        bytes[2..4].copy_from_slice(&u16(42));
        bytes[4..8].copy_from_slice(&u32(8));
        bytes[8..10].copy_from_slice(&u16(1));
        bytes[26..28].copy_from_slice(&u16(8));
        for (offset, tag, kind, count, value) in [
            (10, 0x8825, 4, 1, u32(26)),
            (28, 1, 2, 2, *b"N\0\0\0"),
            (40, 2, 5, 3, u32(138)),
            (52, 3, 2, 2, *b"E\0\0\0"),
            (64, 4, 5, 3, u32(162)),
            (76, 5, 1, 1, [1, 0, 0, 0]),
            (88, 6, 5, 1, u32(186)),
            (100, 16, 2, 2, *b"T\0\0\0"),
            (112, 17, 5, 1, u32(194)),
        ] {
            bytes[offset..offset + 2].copy_from_slice(&u16(tag));
            bytes[offset + 2..offset + 4].copy_from_slice(&u16(kind));
            bytes[offset + 4..offset + 8].copy_from_slice(&u32(count));
            bytes[offset + 8..offset + 12].copy_from_slice(&value);
        }
        for (index, value) in [35, 30, 0, 138, 15, 0, 125, 95].into_iter().enumerate() {
            let offset = 138 + index * 8;
            bytes[offset..offset + 4].copy_from_slice(&u32(value));
            bytes[offset + 4..offset + 8].copy_from_slice(&u32(1));
        }
        bytes
    }

    #[test]
    fn photo_button_starts_without_terrain_or_points() -> anyhow::Result<()> {
        let ctx = egui::Context::default();
        let mut viewer = crate::Viewer::new(&ctx, crate::map::client()?, None);
        viewer.show_online_map = false;
        viewer.photos.photos.push(Photo {
            path: "photo.jpg".into(),
            location: Location {
                coordinates: Some([35.5, 138.25]),
                altitude: Some(1234.),
                ..Default::default()
            },
            thumbnail: None,
        });
        viewer.photos.selected = Some(0);
        viewer.photos.preview = Some((0, Some(ctx.load_texture(
            "写真", egui::ColorImage::new([40, 20], egui::Color32::WHITE), Default::default(),
        ))));
        let photo_id = viewer.photos.preview.as_ref().unwrap().1.as_ref().unwrap().id();
        let mut frame = eframe::Frame::_new_kittest();
        let mut draw = |events| {
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280., 700.))),
                events,
                ..Default::default()
            }, |ctx| viewer.update(ctx, &mut frame))
        };
        draw(vec![]);
        let output = draw(vec![]);
        let pos = output.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "写真ビュー" => Some(t.visual_bounding_rect().center()),
            _ => None,
        }).expect("写真の山名ボタンがない");
        draw(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            draw(vec![egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            }]);
        }
        draw(vec![]);
        let output = draw(vec![]);
        let button = |output: &egui::FullOutput, label: &str| output.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.visual_bounding_rect().center()),
            _ => None,
        }).unwrap_or_else(|| panic!("{label} がない"));
        let photo_clip = |out: &egui::FullOutput| out.shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Mesh(m) if m.texture_id == photo_id => Some(s.clip_rect),
            _ => None,
        }).expect("写真が表示されていません");
        let fitted = photo_clip(&output);
        let list = button(&output, "写真一覧");
        assert!(list.x > fitted.right());
        assert!(button(&output, "写真の濃さ").x < list.x);
        assert!(!output.shapes.iter().any(|s| {
            matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "地形を隠す")
        }));
        let pointer = fitted.center();
        draw(vec![egui::Event::PointerMoved(pointer), egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point, delta: egui::vec2(0., 30.), modifiers: Default::default(),
        }]);
        // 右の一覧にも「位置合わせ」列があるため、下のツールバー内のボタンを押す。
        let bar = egui::containers::panel::PanelState::load(&ctx, "photo-overlay".into()).unwrap().rect;
        let start = draw(vec![]).shapes.iter().find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == "位置合わせ" && bar.contains(t.pos) =>
                Some(t.visual_bounding_rect().center()),
            _ => None,
        }).expect("位置合わせボタンがない");
        let mut click = |pos| {
            draw(vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                draw(vec![egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default(),
                }]);
            }
            // 操作欄の折り返しに合わせて下端のパネルが移動するのを待つ。
            draw(vec![]);
            draw(vec![])
        };
        let editing = click(start);
        button(&editing, "写真一覧");
        button(&editing, "地形の回転");
        button(&editing, "写真の濃さ");
        let browsing = click(button(&editing, "位置合わせを終了"));
        button(&browsing, "全体表示");
        assert!(photo_clip(&browsing).area() > fitted.area());
        assert!(viewer.photo_overlay.is_some());
        let view = &viewer.photo_overlay.as_ref().unwrap().view;
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 400.));
        assert!(view.image(bounds).width() > bounds.width());
        assert_eq!(viewer.observer.as_ref().unwrap().fov, viewer.observer_fov);
        let observer = viewer.observer.unwrap();
        assert_eq!(observer.world, crate::points::project(35.5, 138.25));
        assert_eq!(observer.height(), 1234.);
        Ok(())
    }

    #[test]
    fn browser_switches_photos_only_after_loading_the_selected_image() {
        let ctx = egui::Context::default();
        let mut list = List::default();
        for (path, coordinates) in [("first.jpg", Some([35., 138.])), ("second.jpg", Some([36., 139.])), ("third.jpg", None)] {
            list.photos.push(Photo {
                path: path.into(),
                location: Location { coordinates, ..Default::default() },
                thumbnail: None,
            });
        }
        let history = Default::default();
        let mut next = None;
        let mut row_y = None;
        let mut draw = |list: &mut List| {
            let output = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    next = list.show_browser(ui, &history, Path::new("first.jpg"));
                });
            });
            let y = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(t) if t.galley.text() == "second.jpg" => Some(t.pos.y),
                _ => None,
            }).expect("写真一覧に 2 枚目の行がない");
            if list.selected != Some(2) {
                assert_eq!(y, *row_y.get_or_insert(y), "写真の読み込みで一覧がずれた");
            }
            next.take()
        };
        let texture = ctx.load_texture("写真", egui::ColorImage::new([40, 20], egui::Color32::WHITE), Default::default());
        list.preview = Some((0, Some(texture.clone())));
        list.selected = Some(0);
        assert!(draw(&mut list).is_none());
        list.selected = Some(1);
        let (send, receive) = mpsc::channel();
        list.preview_job = Some((1, receive));
        assert!(draw(&mut list).is_none());
        send.send(Some(egui::ColorImage::new([20, 40], egui::Color32::WHITE))).unwrap();
        let photo = draw(&mut list).unwrap();
        assert_eq!(photo.source, Path::new("second.jpg"));
        assert_eq!(photo.coordinates, [36., 139.]);
        assert_eq!(photo.texture.size(), [20, 40]);
        list.selected = Some(2);
        list.preview = Some((2, Some(texture)));
        assert!(draw(&mut list).is_none());
    }

    #[test]
    fn overlay_preserves_photo_shape_and_places_names_above_peaks() -> anyhow::Result<()> {
        let ctx = egui::Context::default();
        let mut viewer = crate::Viewer::new(&ctx, crate::map::client()?, None);
        let points = crate::Points::read(
            br#"[{"id":"gsi:1","name":"Peak","latitude":36.2,"longitude":138.3}]"#.as_slice(),
        )?;
        viewer.list.reset(&points);
        viewer.points = Some(std::sync::Arc::new(points));
        let world = crate::points::project(36.2, 138.3);
        viewer.view.center = world;
        viewer.enter_observer_at(world, 0., true, None);
        viewer.show_point_names = false;
        viewer.show_point_markers = false;
        let mut overlay = test_overlay(&ctx, world);
        overlay.view.editing = true;
        let id = overlay.texture.id();
        viewer.photo_overlay = Some(overlay);
        let bounds = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800., 600.));
        for names in [true, false] {
            viewer.photo_overlay.as_mut().unwrap().names = names;
            let output = ctx.run(
                egui::RawInput {
                    screen_rect: Some(bounds),
                    ..Default::default()
                },
                |ctx| {
                    let painter = ctx.layer_painter(egui::LayerId::background());
                    let overlay = viewer.photo_overlay.as_ref().unwrap();
                    let rect = overlay.frame(bounds);
                    assert_eq!(rect.center(), bounds.center());
                    assert_eq!(rect.size(), egui::vec2(800., 400.));
                    overlay.paint(&painter, rect);
                    viewer.paint_markers(&painter, rect, None, false);
                },
            );
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape, egui::Shape::Mesh(m)
                if m.texture_id == id && m.vertices[0].color.a() == 128))
            );
            assert_eq!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.text() == "Peak" && t.visual_bounding_rect().bottom() < bounds.center().y)), names);
        }
        let overlay = viewer.photo_overlay.as_mut().unwrap();
        overlay.roll = 10.;
        let frame = overlay.frame(bounds);
        assert!(overlay.contains(frame, frame.center()));
        assert!(overlay.contains(frame, frame.left_top()));
        assert!(!overlay.contains(frame, frame.left_top() - egui::vec2(1., 1.)));
        viewer.leave_observer();
        assert!(viewer.photo_overlay.is_none());
        assert!(!viewer.show_point_names && !viewer.show_point_markers);
        Ok(())
    }

    #[test]
    fn photo_adjustments_use_meters_and_reset_exactly() {
        let world = crate::points::project(35., 138.);
        let [lat, lon] = crate::points::unproject(adjusted_world(world, [10., -20.]));
        assert!((lat - 34.99982034).abs() < 1e-7);
        assert!((lon - 138.00010966).abs() < 1e-7);
        assert_eq!(adjusted_world(world, [0.; 2]), world);
    }

    #[test]
    fn photo_position_accepts_map_coordinates_and_rejects_invalid_input() {
        assert_eq!(parse_position("35.5, 138.25"), Some([35.5, 138.25]));
        assert_eq!(parse_position(" 35.5  138.25 "), Some([35.5, 138.25]));
        assert_eq!(parse_position("-10，-170"), Some([-10., -170.]));
        for input in ["", "35", "NaN,0", "86,120", "0,181", "1,2,3"] {
            assert_eq!(parse_position(input), None);
        }
    }

    #[test]
    fn reads_exif_in_both_byte_orders_and_handles_truncated_values() {
        for little in [true, false] {
            let bytes = exif(little);
            assert_eq!(
                gps(&bytes),
                Some(Location {
                    coordinates: Some([35.5, 138.25]),
                    altitude: Some(-125.),
                    direction: Some(95.),
                    direction_magnetic: false,
                    focal_35mm: None,
                    panorama: false,
                })
            );
            assert_eq!(gps(&bytes[..124]), Some(Location::default()));
            assert_eq!(gps(&bytes[..194]).unwrap().direction, None);
            let mut magnetic = bytes;
            magnetic[108] = b'M';
            assert_eq!(gps(&magnetic).unwrap().direction_text(), "95.0°（磁北）");
        }
    }

    #[test]
    fn pixel_hint_requires_a_complete_exif_model_tag() {
        for little in [true, false] {
            let mut bytes = exif(little);
            let short = |n: u16| if little { n.to_le_bytes() } else { n.to_be_bytes() };
            let long = |n: u32| if little { n.to_le_bytes() } else { n.to_be_bytes() };
            bytes[10..12].copy_from_slice(&short(0x0110));
            bytes[12..14].copy_from_slice(&short(2));
            bytes[14..18].copy_from_slice(&long(8));
            bytes[18..22].copy_from_slice(&long(202));
            bytes.extend_from_slice(b"Pixel 9\0");
            assert!(read_exif(&bytes).unwrap().1);
            assert!(!read_exif(&bytes[..209]).unwrap_or_default().1);
            bytes[10..12].copy_from_slice(&short(0x010e));
            assert!(!read_exif(&bytes).unwrap_or_default().1);
        }
    }

    #[test]
    fn reads_equivalent_focal_length_without_gps() {
        let bytes = [b'I',b'I',42,0,8,0,0,0,
            1,0,0x69,0x87,4,0,1,0,0,0,26,0,0,0,0,0,0,0,
            1,0,5,0xa4,3,0,1,0,0,0,24,0,0,0,0,0,0,0];
        assert_eq!(gps(&bytes).unwrap().focal_35mm,Some(24));
    }

    #[test]
    fn magnetic_photo_heading_uses_the_embedded_japanese_declination() {
        let mut location = Location {
            coordinates: Some([35.68, 139.70]),
            direction: Some(3.),
            direction_magnetic: true,
            ..Default::default()
        };
        // 国土地理院の東京の計算例は西偏 7 度 36.5 分。
        assert!((location.true_direction().unwrap() - (356. - 36.5 / 60.)).abs() < 0.001);
        location.coordinates = Some([51.5, 0.]);
        assert_eq!(location.true_direction(), None);
        location.direction_magnetic = false;
        assert_eq!(location.true_direction(), Some(3.));
    }

    #[test]
    fn pins_use_corrected_position_height_and_true_heading_until_exif_changes() {
        let exif = [35., 138.];
        let location = Location {
            coordinates: Some(exif),
            altitude: Some(300.),
            direction: Some(15.),
            direction_magnetic: true,
            ..Default::default()
        };
        let mut list = List::default();
        list.photos.push(Photo { path: "山.jpg".into(), thumbnail: None, location });
        list.selected = Some(0);
        let mut history = crate::photo_view::History::default();
        let saved = crate::photo_view::Calibration {
            coordinates: [35.1, 138.2],
            exif: Some(exif),
            offset: [12., -5.],
            height: 470.,
            yaw: -450_f64.to_radians(),
            pitch: 0.,
            fov: 1.,
            roll: 4.,
            aligned: true,
        };
        history.insert(list.photos[0].path.clone(), saved);
        let expected = adjusted_world(crate::points::project(35.1, 138.2), saved.offset);
        let pin = list.selected_pin(&history).unwrap();
        assert_eq!(pin.world, expected);
        assert_eq!(pin.direction, Some(90.));
        let points = std::cell::RefCell::new(Vec::new());
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| {
            let painter = ctx.layer_painter(egui::LayerId::background());
            list.paint_pins(&painter, painter.clip_rect(), None, true, &history, |world, height| {
                points.borrow_mut().push((world, height));
                Some((egui::pos2(80., 80.), 1000.))
            });
        });
        let projected = points.into_inner();
        assert_eq!(projected[0], (expected, 470.));
        assert_eq!(projected[1], (arrow_points(expected, 90., 0.072)[0], 470.));

        list.photos[0].location.coordinates = Some([36., 139.]);
        let fallback = list.selected_pin(&history).unwrap();
        assert_eq!(fallback.world, crate::points::project(36., 139.));
        assert_eq!(fallback.height, 300.);
        assert_eq!(fallback.direction, list.photos[0].location.true_direction());

        list.photos[0].location = Location::default();
        assert!(list.selected_pin(&history).is_none());
        let mut manual = crate::photo_view::Calibration { exif: None, aligned: false, ..saved };
        history.insert(list.photos[0].path.clone(), manual);
        let pin = list.selected_pin(&history).unwrap();
        assert_eq!(pin.world, crate::points::project(35.1, 138.2));
        assert_eq!(pin.direction, None);
        manual.aligned = true;
        history.insert(list.photos[0].path.clone(), manual);
        let pin = list.selected_pin(&history).unwrap();
        assert_eq!(pin.world, expected);
        assert_eq!(pin.direction, Some(90.));
    }

    #[test]
    fn photo_arrow_axis_and_head_follow_the_map_bearing() {
        let origin = [0.5, 0.5];
        let north = arrow_points(origin, 0., 0.1);
        assert_eq!(north[0], [0.5, 0.4]);
        assert!(north[1][0] < 0.5 && north[2][0] > 0.5);
        let east = arrow_points(origin, 90., 0.1);
        assert_eq!(east[0], [0.6, 0.5]);
    }

    #[test]
    fn loads_exif_and_thumbnails_from_png_and_webp() -> anyhow::Result<()> {
        fn write_photo(mut encoder: impl ImageEncoder) -> anyhow::Result<()> {
            encoder.set_exif_metadata(exif(false))?;
            encoder.write_image(&[255; 24], 4, 2, image::ExtendedColorType::Rgb8)?;
            Ok(())
        }

        let directory = tempfile::tempdir()?;
        let png = directory.path().join("photo.png");
        let webp = directory.path().join("photo.webp");
        write_photo(PngEncoder::new(std::fs::File::create(&png)?))?;
        write_photo(WebPEncoder::new_lossless(std::fs::File::create(&webp)?))?;
        for path in [png, webp] {
            let photo = LoadedPhoto::load(path);
            assert!(photo.image.is_some());
            assert_eq!(photo.location.coordinates, Some([35.5, 138.25]));
            assert_eq!(photo.location.altitude, Some(-125.));
        }
        Ok(())
    }

    #[test]
    fn dropping_a_folder_loads_nested_photos_once_and_ignores_data_files() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path();
        let child = root.join("山の写真");
        std::fs::create_dir(&child)?;
        let (empty, notice) = collect_photos(vec![root.to_owned()]);
        assert!(empty.is_empty() && notice.is_some());
        let first = root.join("a.JPEG");
        let second = child.join("b.png");
        let third = child.join("c.WeBp");
        for path in [&first, &second, &third] {
            image::RgbImage::new(4, 4).save(path)?;
        }
        std::fs::write(root.join("data.json"), b"not a dataset")?;
        let ctx = egui::Context::default();
        let mut viewer = crate::Viewer::new(&ctx, crate::map::client()?, None);
        viewer.show_online_map = false;
        let mut frame = eframe::Frame::_new_kittest();
        let mut dropped_files = [root.to_owned(), child, second.clone()]
            .into_iter()
            .map(|path| egui::DroppedFile { path: Some(path), ..Default::default() })
            .collect();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1280., 700.))),
                dropped_files: std::mem::take(&mut dropped_files),
                ..Default::default()
            }, |ctx| viewer.update(ctx, &mut frame));
            if viewer.photos.pending == 0 {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "写真の読み込みが終わりません");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!viewer.loading_from_drop);
        assert!(viewer.photos.notice.is_none());
        assert_eq!(viewer.photos.photos.iter().map(|p| &p.path).collect::<Vec<_>>(), [&first, &second, &third]);
        assert!(viewer.photos.photos.iter().all(|p| p.thumbnail.is_some()));
        Ok(())
    }

    #[test]
    fn dropping_multiple_photos_shows_rows_and_selection_moves_the_map() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let with_gps = directory.path().join("gps.JPG");
        let without_gps = directory.path().join("no-gps.jpg");
        for (path, has_gps) in [(&with_gps, true), (&without_gps, false)] {
            let mut encoder = JpegEncoder::new(std::fs::File::create(path)?);
            if has_gps {
                encoder.set_exif_metadata(exif(true))?;
            }
            let (width, height) = if has_gps { (4, 2) } else { (2, 4) };
            encoder.write_image(&[255; 24], width, height, image::ExtendedColorType::Rgb8)?;
        }

        let ctx = egui::Context::default();
        let client = reqwest::blocking::Client::builder()
            .proxy(reqwest::Proxy::all("http://127.0.0.1:9")?)
            .build()?;
        let mut viewer = crate::Viewer::new(&ctx, client, None);
        viewer.show_online_map = false;
        let start = viewer.view.center;
        let mut app_frame = eframe::Frame::_new_kittest();
        let mut frame = |viewer: &mut crate::Viewer, dropped_files, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1280., 700.),
                    )),
                    dropped_files,
                    events,
                    ..Default::default()
                },
                |ctx| viewer.update(ctx, &mut app_frame),
            )
        };
        let _ = frame(
            &mut viewer,
            [with_gps, without_gps]
                .into_iter()
                .map(|path| egui::DroppedFile {
                    path: Some(path),
                    ..Default::default()
                })
                .collect(),
            vec![],
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while viewer.photos.pending > 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "写真の読み込みが完了しない"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
            let _ = frame(&mut viewer, vec![], vec![]);
        }
        assert_eq!(viewer.photos.photos.len(), 2);
        assert!(
            viewer
                .photos
                .photos
                .iter()
                .all(|photo| photo.thumbnail.is_some())
        );
        assert_eq!(viewer.view.center, start);
        let output = frame(&mut viewer, vec![], vec![]);
        for label in ["方角", "95.0°（真北）"] {
            assert!(
                output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label)
                }),
                "{label} が写真一覧にない"
            );
        }
        let thumbnail_bounds = |index: usize| {
            let texture = viewer.photos.photos[index].thumbnail.as_ref().unwrap().id();
            output
                .shapes
                .iter()
                .find_map(|shape| {
                    let egui::Shape::Rect(rect) = &shape.shape else {
                        return None;
                    };
                    rect.brush
                        .as_ref()
                        .filter(|brush| brush.fill_texture_id == texture)
                        .map(|_| rect.rect)
                })
                .expect("写真一覧のサムネイルがない")
        };
        let landscape = thumbnail_bounds(0);
        let portrait = thumbnail_bounds(1);
        assert!(landscape.width() > landscape.height());
        assert!(portrait.width() < portrait.height());
        assert!((landscape.center().x - portrait.center().x).abs() <= 1.);
        for (name, center) in [
            ("gps.JPG", crate::points::project(35.5, 138.25)),
            ("no-gps.jpg", crate::points::project(35.5, 138.25)),
        ] {
            let output = frame(&mut viewer, vec![], vec![]);
            let position = output
                .shapes
                .iter()
                .find_map(|shape| {
                    let egui::Shape::Text(text) = &shape.shape else {
                        return None;
                    };
                    (text.galley.text() == name).then(|| text.visual_bounding_rect().center())
                })
                .expect("写真一覧にファイル名がない");
            let _ = frame(
                &mut viewer,
                vec![],
                vec![egui::Event::PointerMoved(position)],
            );
            for pressed in [true, false] {
                let _ = frame(
                    &mut viewer,
                    vec![],
                    vec![egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
            }
            assert_eq!(viewer.view.center, center);
        }
        assert_eq!(viewer.photos.selected, Some(1));
        let output = frame(&mut viewer, vec![], vec![]);
        for label in ["座標 —", "高度 —", "方角 —"] {
            assert!(
                output.shapes.iter().any(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label)
                }),
                "{label} が拡大表示にない"
            );
        }
        let mut photo_pin = None;
        for (index, photo) in viewer.photos.photos.iter().enumerate() {
            let texture = photo.thumbnail.as_ref().unwrap().id();
            let map_thumbnails: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| {
                    let egui::Shape::Mesh(mesh) = &shape.shape else {
                        return None;
                    };
                    (mesh.texture_id == texture && mesh.calc_bounds().center().x < 900.)
                        .then_some((shape.clip_rect, mesh.calc_bounds()))
                })
                .collect();
            if index == 0 {
                let [(map_rect, thumbnail)] = map_thumbnails.as_slice() else {
                    panic!("座標がある写真のサムネイルを地図に 1 枚表示する");
                };
                assert!((thumbnail.center().x - map_rect.center().x).abs() < 1.);
                assert!(thumbnail.bottom() < map_rect.center().y);
                photo_pin = Some(thumbnail.center());
            } else {
                assert!(
                    map_thumbnails.is_empty(),
                    "座標がない写真は地図に表示しない"
                );
            }
        }
        let mut click = |viewer: &mut crate::Viewer, position| {
            let _ = frame(viewer, vec![], vec![egui::Event::PointerMoved(position)]);
            for pressed in [true, false] {
                let _ = frame(
                    viewer,
                    vec![],
                    vec![egui::Event::PointerButton {
                        pos: position,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
            }
        };
        click(&mut viewer, photo_pin.expect("撮影地点のピンがない"));
        assert_eq!(viewer.photos.selected, Some(0));
        assert!(viewer.map_pin.is_none());
        assert!(viewer.observer.is_none());

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let preview_texture = loop {
            let _ = frame(&mut viewer, vec![], vec![]);
            if let Some((0, Some(texture))) = &viewer.photos.preview {
                break texture.id();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "拡大表示の読み込みが完了しない"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let splitter_id = egui::Id::new("photo-list-splitter");
        let splitter = ctx
            .read_response(splitter_id)
            .expect("写真一覧のスプリッターがない");
        let output = frame(&mut viewer, vec![], vec![]);
        let preview_bounds = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect
                        .brush
                        .as_ref()
                        .is_some_and(|brush| brush.fill_texture_id == preview_texture) =>
                {
                    Some(rect.rect)
                }
                _ => None,
            })
            .expect("拡大表示の画像がない");
        for label in ["座標 35.500000, 138.250000", "高度 -125.0 m", "方角 95.0°（真北）"] {
            assert!(output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text)
                    if text.galley.text() == label && text.visual_bounding_rect().bottom() < preview_bounds.top())
            }), "{label} が拡大写真の上にない");
        }
        assert!(
            preview_bounds.top() >= splitter.rect.bottom()
                && preview_bounds.width() > 56.
                && preview_bounds.center().x > 900.,
            "{preview_bounds:?}, {:?}",
            splitter.rect
        );
        let position = splitter.rect.center();
        let _ = frame(
            &mut viewer,
            vec![],
            vec![egui::Event::PointerMoved(position)],
        );
        let _ = frame(
            &mut viewer,
            vec![],
            vec![egui::Event::PointerButton {
                pos: position,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let end = position + egui::vec2(0., 70.);
        let _ = frame(&mut viewer, vec![], vec![egui::Event::PointerMoved(end)]);
        let _ = frame(
            &mut viewer,
            vec![],
            vec![egui::Event::PointerButton {
                pos: end,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        let _ = frame(&mut viewer, vec![], vec![]);
        let resized = ctx.read_response(splitter_id).unwrap().rect.center();
        assert!(
            (resized.y - end.y).abs() <= 1.,
            "開始 {position:?}、終了 {end:?}、表示 {resized:?}、高さ {:?}",
            viewer.photos.list_height
        );

        for (terrain_visible, hide_below_sea, expected) in [
            (false, false, vec![0.; 4]),
            (true, false, vec![-125.; 4]),
            (true, true, vec![-125., 0., 0., 0., 0.]),
        ] {
            let heights = std::cell::RefCell::new(Vec::new());
            let _ = ctx.run(Default::default(), |ctx| {
                let painter = ctx.layer_painter(egui::LayerId::background());
                viewer.photos.paint_pins(
                    &painter,
                    painter.clip_rect(),
                    None,
                    terrain_visible,
                    &viewer.photo_history,
                    |_, height| {
                        heights.borrow_mut().push(height);
                        (!hide_below_sea || height >= 0.).then_some((egui::pos2(50., 50.), 1000.))
                    },
                );
            });
            assert_eq!(heights.into_inner(), expected);
        }
        let _ = frame(&mut viewer, vec![], vec![]);
        let output = frame(&mut viewer, vec![], vec![]);
        let action = output
            .shapes
            .iter()
            .find_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else {
                    return None;
                };
                (text.galley.text() == "撮影地点から見る")
                    .then(|| text.visual_bounding_rect().center())
            })
            .expect("景色モードへ切り替えるボタンがない");
        let _ = frame(&mut viewer, vec![], vec![egui::Event::PointerMoved(action)]);
        for pressed in [true, false] {
            let _ = frame(
                &mut viewer,
                vec![],
                vec![egui::Event::PointerButton {
                    pos: action,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
        }
        let observer = viewer.observer.expect("景色モードに切り替わらない");
        assert_eq!(observer.world, crate::points::project(35.5, 138.25));
        Ok(())
    }
}
