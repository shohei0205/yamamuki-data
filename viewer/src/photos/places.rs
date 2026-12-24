//! 写真一覧に見えている行だけ、地図のピンと同じ位置で市区町村を調べる。
use crate::boundaries::BoundaryCache;
use eframe::egui;
use std::{
    collections::HashMap,
    sync::{Arc, mpsc},
};

type Row = (usize, [f64; 2]);
type Reply = Result<Vec<(Row, String)>, String>;

#[derive(Default)]
pub(super) struct Places {
    labels: HashMap<usize, ([f64; 2], String)>,
    pending: Vec<Row>,
    job: Option<mpsc::Receiver<Reply>>,
    error: Option<String>,
}

impl Places {
    pub fn cell(&mut self, ui: &mut egui::Ui, index: usize, world: Option<[f64; 2]>) {
        let Some(world) = world else {
            ui.add(egui::Label::new("—").selectable(false));
            return;
        };
        if let Some((_, label)) = self.labels.get(&index).filter(|(pos, _)| *pos == world) {
            if label.is_empty() {
                ui.add(egui::Label::new("不明").selectable(false));
            } else {
                ui.add(
                    egui::Label::new(label.as_str())
                        .truncate()
                        .selectable(false),
                )
                .on_hover_text(label);
            }
        } else if let Some(error) = &self.error {
            if ui.small_button("再試行").on_hover_text(error).clicked() {
                self.error = None;
                ui.ctx().request_repaint();
            }
        } else {
            ui.add(egui::Label::new("判定中").selectable(false));
            if self.job.is_none() {
                self.pending.push((index, world));
            }
        }
    }

    pub fn update(
        &mut self,
        ctx: &egui::Context,
        cache: &Arc<BoundaryCache>,
        client: &reqwest::blocking::Client,
    ) {
        if let Some(rx) = &self.job {
            match rx.try_recv() {
                Ok(Ok(rows)) => {
                    for ((index, world), label) in rows {
                        self.labels.insert(index, (world, label));
                    }
                }
                Ok(Err(error)) => self.error = Some(error),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.error = Some("所在地の判定が中断されました".into())
                }
                Err(mpsc::TryRecvError::Empty) => return,
            }
            self.job = None;
            ctx.request_repaint();
        }
        if self.pending.is_empty() {
            return;
        }
        let rows = std::mem::take(&mut self.pending);
        let (tx, rx) = mpsc::channel();
        self.job = Some(rx);
        let cache = Arc::clone(cache);
        let client = client.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let coordinates: Vec<_> = rows
                .iter()
                .map(|&(_, world)| {
                    let [lat, lon] = crate::points::unproject(world);
                    [lon, lat]
                })
                .collect();
            let reply = cache
                .lookup(&client, &coordinates)
                .map(|areas| {
                    rows.into_iter()
                        .zip(areas.into_iter().map(|area| area.label))
                        .collect()
                })
                .map_err(|e| format!("行政区域データを取得できませんでした。{e:#}"));
            let _ = tx.send(reply);
            ctx.request_repaint();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::photos::{List, Location, Photo};

    #[test]
    fn shows_wards_and_border_municipalities() {
        let ctx = egui::Context::default();
        let mut places = Places::default();
        let world = [0.5, 0.5];
        for label in [
            "北海道 札幌市中央区",
            "東京都 新宿区",
            "山梨県 富士吉田市・静岡県 富士宮市",
            "東京都 新宿区・東京都 中野区",
        ] {
            places.labels.insert(0, (world, label.into()));
            let output = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_max_width(112.);
                    places.cell(ui, 0, Some(world));
                });
            });
            assert!(output.shapes.iter().any(|s| matches!(&s.shape,
                egui::Shape::Text(t) if t.galley.text() == label && t.galley.rows.len() == 1)));
        }
    }

    #[test]
    fn browser_looks_up_only_pins_that_have_moved() {
        let ctx = egui::Context::default();
        let mut list = List::default();
        let path = std::path::PathBuf::from("a.jpg");
        let coords = [35.6895, 139.6917];
        let world = crate::points::project(coords[0], coords[1]);
        for coordinates in [Some(coords), None] {
            list.photos.push(Photo {
                path: path.clone(),
                location: Location {
                    coordinates,
                    ..Default::default()
                },
                thumbnail: None,
            });
        }
        list.places
            .labels
            .insert(0, (world, "東京都 新宿区".into()));
        let mut history = crate::photo_view::History::default();
        let draw = |list: &mut List, history: &crate::photo_view::History| {
            let output = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    list.show_browser(ui, history, &path);
                });
            });
            output.shapes.iter().any(|s| matches!(&s.shape,
                egui::Shape::Text(t) if t.galley.text() == "東京都 新宿区" && t.galley.rows.len() == 1))
        };
        draw(&mut list, &history);
        assert!(draw(&mut list, &history));
        assert!(list.places.pending.is_empty());
        let offset = [24., 0.];
        history.insert(
            path.clone(),
            crate::photo_view::Calibration {
                coordinates: coords,
                exif: Some(coords),
                offset,
                height: 40.,
                yaw: 0.,
                pitch: 0.,
                fov: 1.,
                roll: 0.,
                aligned: true,
            },
        );
        assert!(!draw(&mut list, &history));
        assert_eq!(
            list.places.pending,
            [(0, crate::photos::adjusted_world(world, offset))]
        );
    }
}
