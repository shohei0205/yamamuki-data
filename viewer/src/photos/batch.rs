//! 一括照合は画面とは別のスレッドで 1 枚ずつ進め、成功した写真から保存する。
use super::*;
use crate::{
    photo_align::BatchPhoto,
    photo_view::{Calibration, History},
};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};
use yamamuki_terrain_view::TerrainView;

impl Photo {
    pub(super) fn saved(&self, history: &History) -> Option<Calibration> {
        history
            .get(&self.path)
            .copied()
            .filter(|c| c.exif == self.location.coordinates)
    }

    fn input(&self, history: &History) -> Option<BatchPhoto> {
        let coordinates = self
            .saved(history)
            .map(|c| c.coordinates)
            .or(self.location.coordinates)?;
        Some(self.location.input(&self.path, coordinates))
    }
}

enum Event {
    Result(Result<Calibration, String>),
    Finished,
    Failed(String),
}

struct Job {
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<Event>,
    remaining: VecDeque<PathBuf>,
    total: usize,
    success: usize,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Batch {
    selected: BTreeSet<usize>,
    anchor: Option<usize>,
    errors: HashMap<PathBuf, String>,
    job: Option<Job>,
    message: String,
}

impl Batch {
    pub(super) fn running(&self) -> bool {
        self.job.is_some()
    }

    fn start(
        &mut self,
        ctx: egui::Context,
        photos: Vec<BatchPhoto>,
        open: impl FnOnce(&AtomicBool) -> anyhow::Result<yamamuki_terrain_view::PhotoTerrain>
        + Send
        + 'static,
    ) {
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let remaining = photos.iter().map(|p| p.path.clone()).collect();
        for p in &photos {
            self.errors.remove(&p.path);
        }
        self.message.clear();
        self.job = Some(Job {
            stop: stop.clone(),
            rx,
            remaining,
            total: photos.len(),
            success: 0,
        });
        std::thread::spawn(move || {
            let send = |event| {
                let sent = tx.send(event).is_ok();
                ctx.request_repaint();
                sent
            };
            let mut reader = match open(&stop) {
                Ok(reader) => reader,
                Err(e) => {
                    send(Event::Failed(format!("地形を開けませんでした。{e:#}")));
                    return;
                }
            };
            for photo in photos {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let result = photo
                    .align(&mut reader, &stop)
                    .map_err(|e| format!("{e:#}"));
                if stop.load(Ordering::Relaxed) || !send(Event::Result(result)) {
                    break;
                }
            }
            send(Event::Finished);
        });
    }

    pub(super) fn poll(&mut self, history: &mut History, photos: &[Photo]) {
        let Some(job) = &mut self.job else {
            return;
        };
        loop {
            let event = match job.rx.try_recv() {
                Ok(event) => event,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Event::Failed("処理が中断されました".into())
                }
            };
            match event {
                Event::Result(result) => {
                    let Some(path) = job.remaining.pop_front() else {
                        continue;
                    };
                    match result {
                        Ok(value) => {
                            let location = photos
                                .iter()
                                .find(|p| p.path == path)
                                .map(|p| p.location)
                                .unwrap_or_default();
                            history.automatic(path, value, location);
                            job.success += 1;
                        }
                        Err(reason) => {
                            self.errors.insert(path, reason);
                        }
                    }
                }
                end => {
                    let left = job.remaining.len();
                    let failed = job.total - left - job.success;
                    let status = match end {
                        _ if job.stop.load(Ordering::Relaxed) => "中止".to_string(),
                        Event::Failed(e) => e,
                        _ => "完了".into(),
                    };
                    self.message = format!(
                        "{status}　成功 {} 枚・失敗 {failed} 枚・未処理 {left} 枚",
                        job.success
                    );
                    self.job = None;
                    return;
                }
            }
        }
    }

    pub(super) fn contains(&self, index: usize) -> bool {
        self.selected.contains(&index)
    }

    pub(super) fn select(&mut self, index: usize, modifiers: egui::Modifiers) -> Option<usize> {
        let additive = modifiers.command || modifiers.ctrl;
        if !additive {
            self.selected.clear();
        }
        if modifiers.shift {
            let start = *self.anchor.get_or_insert(index);
            self.selected.extend(start.min(index)..=start.max(index));
        } else {
            self.anchor = Some(index);
            if additive && self.selected.remove(&index) {
                return self.selected.last().copied();
            }
            self.selected.insert(index);
        }
        Some(index)
    }

    // 同じファイルを複数回開いていても照合は 1 回だけ行う。
    fn targets<'a>(&self, photos: &'a [Photo], history: &History) -> Vec<&'a Photo> {
        let mut seen = HashSet::new();
        self.selected
            .iter()
            .map(|&i| &photos[i])
            .filter(|p| {
                (p.location.coordinates.is_some() || p.saved(history).is_some())
                    && seen.insert(&p.path)
            })
            .collect()
    }

    pub(super) fn controls(
        &mut self,
        active: &mut Option<usize>,
        ui: &mut egui::Ui,
        photos: &[Photo],
        history: &History,
        terrain: Option<&TerrainView>,
    ) {
        if let Some(job) = &self.job {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(format!(
                    "位置合わせ中　{} / {} 枚完了",
                    job.total - job.remaining.len(),
                    job.total
                ));
                if job.stop.load(Ordering::Relaxed) {
                    ui.label("中止しています…");
                } else if ui.button("中止").clicked() {
                    job.stop.store(true, Ordering::Relaxed);
                }
            });
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let all = ui.button("すべて選択").clicked()
                || (!ui.ctx().wants_keyboard_input()
                    && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::A)));
            let unaligned = ui
                .button("未調整を選択")
                .on_hover_text("撮影地点がある未調整の写真をすべて選択します")
                .clicked();
            let clear = ui.button("選択解除").clicked();
            if all || unaligned || clear {
                self.selected = photos
                    .iter()
                    .enumerate()
                    .filter_map(|(i, p)| {
                        let eligible = match p.saved(history) {
                            Some(c) => !c.aligned,
                            None => p.location.coordinates.is_some(),
                        };
                        (all || (unaligned && eligible)).then_some(i)
                    })
                    .collect();
                *active = active
                    .filter(|i| self.selected.contains(i))
                    .or_else(|| self.selected.first().copied());
                self.anchor = *active;
            }
            let targets = self.targets(photos, history);
            let aligned = targets
                .iter()
                .filter(|p| p.saved(history).is_some_and(|c| c.aligned))
                .count();
            let label = format!("一括自動位置合わせ（{} 枚）", targets.len());
            if ui
                .add_enabled(
                    !targets.is_empty() && terrain.is_some(),
                    egui::Button::new(label),
                )
                .on_disabled_hover_text(
                    "地形を開いて表示し、撮影地点が分かる写真の行を選んでください",
                )
                .clicked()
                && let Some(terrain) = terrain
            {
                let inputs = targets.iter().filter_map(|p| p.input(history)).collect();
                self.start(ui.ctx().clone(), inputs, terrain.photo_reader());
            }
            if aligned > 0 {
                ui.label(format!("調整済み {aligned} 枚のうち手動設定は保持"));
            }
        });
        if !self.message.is_empty() {
            ui.label(&self.message);
        }
    }

    pub(super) fn cell(&self, ui: &mut egui::Ui, photo: &Photo, history: &History) {
        let path = &photo.path;
        let aligned = photo.saved(history).is_some_and(|c| c.aligned);
        let reference = history
            .reviews
            .get(path)
            .filter(|r| r.location == photo.location)
            .and_then(|r| r.reference.as_ref());
        let error = self.errors.get(path);
        let text = if let Some(job) = &self.job
            && job.remaining.contains(path)
        {
            if job.remaining.front() == Some(path) {
                "処理中"
            } else {
                "待機中"
            }
        } else if error.is_some() {
            if aligned {
                "失敗・元のまま"
            } else {
                "失敗"
            }
        } else if aligned && reference.is_some_and(|r| Some(r.manual) == photo.saved(history)) {
            "手動調整済み"
        } else if aligned {
            "調整済み"
        } else if photo.input(history).is_none() {
            "座標なし"
        } else {
            "未調整"
        };
        let response = ui.add(egui::Label::new(text).selectable(false));
        if let Some(reason) = error {
            response.on_hover_text(reason);
        } else if let Some(reference) = reference {
            let text = if history.reviews[path].latest.as_ref().is_some_and(|a| a.value != reference.manual) {
                "位置合わせで手動設定と自動結果を切り替えられます"
            } else {
                "手動設定を保存しています"
            };
            response.on_hover_text(text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value() -> Calibration {
        Calibration {
            coordinates: [35., 138.],
            exif: None,
            offset: [0.; 2],
            height: 100.,
            yaw: 0.,
            pitch: 0.,
            fov: 0.8,
            roll: 0.,
            aligned: true,
        }
    }

    #[test]
    fn table_shows_saved_results_and_selects_only_eligible_rows() {
        let ctx = egui::Context::default();
        let mut list = List::default();
        let mut history = History::default();
        for (name, coordinates) in [
            ("a.jpg", None),
            ("b.jpg", Some([35., 138.])),
            ("c.jpg", None),
        ] {
            list.photos.push(Photo {
                path: name.into(),
                thumbnail: None,
                location: Location {
                    coordinates,
                    ..Default::default()
                },
            });
        }
        history.insert("a.jpg".into(), value());
        let mut draw = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(520., 680.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        list.show(ui, &history, None);
                    });
                },
            )
        };
        draw(vec![]);
        let out = draw(vec![]);
        let label = |text: &str| {
            out.shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(t) if t.galley.text() == text => {
                        Some(t.visual_bounding_rect().center())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{text} がありません"))
        };
        label("調整済み");
        label("座標なし");
        label("未調整");
        let pos = label("未調整を選択");
        draw(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            draw(vec![egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: Default::default(),
            }]);
        }
        assert_eq!(list.batch.selected, BTreeSet::from([1]));
    }

    #[test]
    fn manual_coordinates_are_available_for_repeated_alignment() {
        let mut photo = Photo {
            path: "a.jpg".into(),
            location: Default::default(),
            thumbnail: None,
        };
        let mut history = History::default();
        assert!(photo.input(&history).is_none());
        history.insert(
            photo.path.clone(),
            Calibration {
                aligned: false,
                ..value()
            },
        );
        assert_eq!(
            photo.input(&history).unwrap().coordinates,
            value().coordinates
        );
        history.insert(photo.path.clone(), value());
        assert_eq!(
            photo.input(&history).unwrap().coordinates,
            value().coordinates
        );
        photo.location.coordinates = Some([34., 137.]);
        assert_eq!(photo.input(&history).unwrap().coordinates, [34., 137.]);
    }

    #[test]
    fn row_selection_supports_toggle_range_and_additive_range() {
        let mut batch = Batch::default();
        batch.select(1, egui::Modifiers::NONE);
        batch.select(3, egui::Modifiers::CTRL);
        batch.select(5, egui::Modifiers::COMMAND | egui::Modifiers::SHIFT);
        assert_eq!(batch.selected, BTreeSet::from([1, 3, 4, 5]));
        batch.select(2, egui::Modifiers::SHIFT);
        assert_eq!(batch.selected, BTreeSet::from([2, 3]));
        assert_eq!(batch.select(2, egui::Modifiers::COMMAND), Some(3));
        assert_eq!(batch.select(3, egui::Modifiers::CTRL), None);
        assert!(batch.selected.is_empty());
    }

    #[test]
    fn only_successful_realignments_replace_saved_values() {
        let photos = ["a.jpg", "b.jpg", "c.jpg", "a.jpg"].map(|name| Photo {
            path: name.into(),
            location: Default::default(),
            thumbnail: None,
        });
        let mut history = History::default();
        let old = Calibration {
            height: 50.,
            ..value()
        };
        history.insert("a.jpg".into(), old);
        history.insert("b.jpg".into(), old);
        let (tx, rx) = mpsc::channel();
        let mut batch = Batch {
            selected: (0..4).collect(),
            ..Default::default()
        };
        let remaining: VecDeque<_> = batch
            .targets(&photos, &history)
            .iter()
            .map(|p| p.path.clone())
            .collect();
        assert_eq!(remaining.len(), 2);
        batch.job = Some(Job {
            stop: Default::default(),
            rx,
            remaining,
            total: 2,
            success: 0,
        });
        tx.send(Event::Result(Err("稜線なし".into()))).unwrap();
        tx.send(Event::Result(Ok(value()))).unwrap();
        tx.send(Event::Finished).unwrap();
        batch.poll(&mut history, &[]);
        assert!(history[Path::new("a.jpg")] == old);
        assert!(history[Path::new("b.jpg")] == value());
        assert_eq!(batch.targets(&photos, &history).len(), 2);
    }

    #[test]
    fn successful_batch_keeps_manual_display_and_saves_latest_result() {
        let (tx, rx) = mpsc::channel();
        let path = PathBuf::from("manual.jpg");
        let mut history = History::default();
        let manual = Calibration { yaw: 1.5, ..value() };
        history.insert(path.clone(), manual);
        history.reviews.entry(path.clone()).or_default().reference =
            Some(crate::photo_view::Reference { original: None, manual });
        let mut batch = Batch::default();
        batch.job = Some(Job {
            stop: Default::default(),
            rx,
            remaining: VecDeque::from([path.clone()]),
            total: 1,
            success: 0,
        });
        tx.send(Event::Result(Ok(value()))).unwrap();
        tx.send(Event::Finished).unwrap();
        batch.poll(&mut history, &[]);
        assert!(history[&path] == manual);
        assert!(history.reviews[&path].latest.as_ref().unwrap().value == value());
    }

    #[test]
    fn cancellation_keeps_successes_and_leaves_other_rows_selected() {
        let (tx, rx) = mpsc::channel();
        let remaining: VecDeque<PathBuf> = ["a.jpg", "b.jpg", "c.jpg"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        let stop = Arc::new(AtomicBool::new(false));
        let mut batch = Batch {
            selected: (0..3).collect(),
            job: Some(Job {
                stop: stop.clone(),
                rx,
                remaining,
                total: 3,
                success: 0,
            }),
            ..Default::default()
        };
        let mut history = History::default();
        tx.send(Event::Result(Err("稜線なし".into()))).unwrap();
        tx.send(Event::Result(Ok(value()))).unwrap();
        batch.poll(&mut history, &[]);
        assert!(batch.running());
        assert_eq!(history.len(), 1);
        assert!(history[Path::new("b.jpg")].aligned);
        stop.store(true, Ordering::Relaxed);
        tx.send(Event::Finished).unwrap();
        batch.poll(&mut history, &[]);
        assert!(!batch.running());
        assert_eq!(batch.errors[Path::new("a.jpg")], "稜線なし");
        assert_eq!(batch.selected, BTreeSet::from([0, 1, 2]));
        assert!(batch.message.contains("未処理 1 枚"));
    }

    #[test]
    #[ignore = "YAMAMUKI_BATCH_PHOTOS に複数の写真、YAMAMUKI_TERRAIN_BENCH_DB に地形が必要"]
    fn real_batch() -> anyhow::Result<()> {
        let paths = std::env::var_os("YAMAMUKI_BATCH_PHOTOS").unwrap();
        let db = PathBuf::from(std::env::var_os("YAMAMUKI_TERRAIN_BENCH_DB").unwrap());
        let mut history = History::default();
        let inputs: Vec<_> = std::env::split_paths(&paths)
            .map(|path| {
                let loaded = LoadedPhoto::load(path);
                if loaded.location.panorama {
                    eprintln!("パノラマを検出 {}", loaded.path.display());
                }
                Photo {
                    path: loaded.path,
                    location: loaded.location,
                    thumbnail: None,
                }
                .input(&history)
                .unwrap()
            })
            .collect();
        let total = inputs.len();
        assert!(total >= 2);
        let mut batch = Batch::default();
        batch.start(egui::Context::default(), inputs, move |stop| {
            yamamuki_terrain_view::PhotoTerrain::from_path(&db, stop)
        });
        let start = std::time::Instant::now();
        while batch.running() {
            batch.poll(&mut history, &[]);
            assert!(start.elapsed().as_secs() < 300);
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
        for (path, c) in history.iter() {
            eprintln!(
                "{} 方角 {:.3}° 上下 {:.3}° 縦画角 {:.3}°",
                path.display(),
                (-c.yaw.to_degrees()).rem_euclid(360.),
                c.pitch.to_degrees(),
                c.fov.to_degrees()
            );
        }
        assert_eq!(history.len(), total, "{:?}", batch.errors);
        Ok(())
    }
}
