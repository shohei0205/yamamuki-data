use crate::map::View;
use eframe::egui::{self, Color32, Rect, Stroke};
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    time::Instant,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Zone {
    pub z: u32,
    pub x: u32,
    pub y: u32,
    pub bytes: u64,
}

#[derive(Clone, Debug)]
pub struct Transfer {
    pub file: String,
    pub location: String,
    pub start: u64,
    pub end: u64,
    pub sections: Vec<(u32, u32, u32)>,
    pub remote: bool,
}

pub enum Event {
    Started(Transfer),
    Received(u64),
    Stored {
        key: String,
        label: String,
        zone: Zone,
        remote: bool,
    },
    Finished,
    Message(String),
    Inventory {
        key: String,
        label: String,
        zones: Vec<Zone>,
    },
}

#[derive(Default)]
pub struct Activity {
    active: Option<(Transfer, u64)>,
    inventory: HashMap<String, (String, BTreeSet<Zone>)>,
    network: u64,
    local: u64,
    stored: usize,
    requests: usize,
    log: VecDeque<(Instant, String)>,
}

fn size(value: u64) -> String {
    format!("{:.2} MiB", value as f64 / 1_048_576.)
}

impl Activity {
    pub fn update(&mut self, event: Event) {
        match event {
            Event::Started(transfer) => {
                self.requests += usize::from(transfer.remote);
                self.log(format!(
                    "{}開始 · {} · {} · bytes={}-{} · {}区画",
                    if transfer.remote {
                        "HTTP 取得"
                    } else {
                        "読み出し"
                    },
                    transfer.file,
                    transfer.location,
                    transfer.start,
                    transfer.end,
                    transfer.sections.len()
                ));
                self.active = Some((transfer, 0));
            }
            Event::Received(bytes) => {
                if let Some((transfer, received)) = &mut self.active {
                    let difference = bytes.saturating_sub(*received);
                    if transfer.remote {
                        self.network += difference;
                    } else {
                        self.local += difference;
                    }
                    *received = bytes;
                }
            }
            Event::Stored {
                key,
                label,
                zone,
                remote,
            } => {
                self.stored += 1;
                self.inventory
                    .entry(key)
                    .or_insert_with(|| (label, BTreeSet::new()))
                    .1
                    .insert(zone);
                self.log(format!(
                    "{} · z{}/{}/{} · {}",
                    if remote {
                        "受信区画を保存"
                    } else {
                        "読出区画を保存"
                    },
                    zone.z,
                    zone.x,
                    zone.y,
                    size(zone.bytes)
                ));
            }
            Event::Finished => {
                if let Some((transfer, received)) = self.active.take() {
                    self.log(format!("取得完了 · {} · {}", transfer.file, size(received)));
                }
            }
            Event::Message(text) => {
                self.active = None;
                self.log(text);
            }
            Event::Inventory { key, label, zones } => {
                self.inventory.insert(key, (label, zones.into_iter().collect()));
            }
        }
    }

    fn log(&mut self, line: String) {
        self.log.push_back((Instant::now(), line));
        if self.log.len() > 250 {
            self.log.pop_front();
        }
    }

    pub fn latest_log(&self) -> Option<(Instant, &str)> {
        self.log.back().map(|(at, line)| (*at, line.as_str()))
    }

    pub fn has_zone(&self, key: &str, zone: Zone) -> bool {
        self.inventory.get(key).is_some_and(|(_, zones)| zones.contains(&zone))
    }

    pub fn cache_cleared(&mut self) {
        self.inventory.clear();
        self.log("範囲キャッシュを消去".into());
    }

    pub fn ui(&self, ui: &mut egui::Ui) {
        if let Some((transfer, received)) = &self.active {
            ui.strong(&transfer.file);
            ui.label(if transfer.remote {
                "取得先 URL"
            } else {
                "読み出し元ファイル"
            });
            ui.add(egui::Label::new(&transfer.location).selectable(true));
            ui.label(format!(
                "bytes={}-{}  ·  {} 区画",
                transfer.start,
                transfer.end,
                transfer.sections.len()
            ));
            ui.collapsing("取得する区画", |ui| {
                let coordinates = transfer
                    .sections
                    .iter()
                    .map(|(z, x, y)| format!("z{z}/{x}/{y}"))
                    .collect::<Vec<_>>()
                    .join("  ");
                ui.add(egui::Label::new(coordinates).selectable(true));
            });
            let total = transfer.end - transfer.start + 1;
            ui.add(
                egui::ProgressBar::new(*received as f32 / total as f32).text(format!(
                    "{} / {}",
                    size(*received),
                    size(total)
                )),
            );
        }
        let mut sources: Vec<_> = self.inventory.values().collect();
        sources.sort_by_key(|(label, _)| label);
        let (zones, bytes) = sources.iter().fold((0, 0), |(count, bytes), (_, zones)| {
            (
                count + zones.len(),
                bytes + zones.iter().map(|zone| zone.bytes).sum::<u64>(),
            )
        });
        ui.label(format!(
            "保存済み（登録済みの配布）  {} 区画 / {}",
            zones,
            size(bytes)
        ));
        for (label, zones) in sources {
            if !zones.is_empty() {
                ui.label(format!(
                    "{label}  {} 区画 / {}",
                    zones.len(),
                    size(zones.iter().map(|z| z.bytes).sum())
                ));
            }
        }
        ui.label(format!(
            "起動後  HTTP {}（{} 回） / ローカル読み出し {} / 新規保存 {} 区画",
            size(self.network),
            self.requests,
            size(self.local),
            self.stored
        ));
        ui.separator();
        ui.strong("取得ログ");
        if self.log.is_empty() {
            ui.label("取得履歴はありません");
        } else {
            egui::ScrollArea::vertical()
                .id_salt("range-activity-log")
                .max_height(240.)
                .show(ui, |ui| {
                    for (time, line) in self.log.iter().rev() {
                        ui.add(
                            egui::Label::new(format!(
                                "{:.0} 秒前  {line}",
                                time.elapsed().as_secs_f32()
                            ))
                            .selectable(true),
                        );
                    }
                });
        }
    }

    pub fn paint(
        &self,
        painter: &egui::Painter,
        rect: Rect,
        view: &View,
        projection: Option<&yamamuki_terrain_view::Projection>,
        [[west, north], [east, south]]: [[f64; 2]; 2],
        active_ranges: &HashSet<String>,
    ) {
        let painter = painter.with_clip_rect(rect);
        let zones = self
            .inventory
            .iter()
            .filter(|(key, _)| active_ranges.contains(*key))
            .flat_map(|(_, (_, zones))| zones.iter())
            .map(|z| (z.z, z.x, z.y))
            .collect::<BTreeSet<_>>();
        for (z, x, y) in zones {
            let n = f64::from(1u32 << z);
            let [x0, y0, x1, y1] = [
                f64::from(x) / n,
                f64::from(y) / n,
                f64::from(x + 1) / n,
                f64::from(y + 1) / n,
            ];
            if x0 >= east || x1 <= west || y0 >= south || y1 <= north {
                continue;
            }
            let corners = [[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]];
            let color = if z == 5 {
                Color32::from_rgb(31, 130, 197)
            } else {
                Color32::from_rgb(232, 131, 27)
            };
            for edge in corners.windows(2) {
                let segments = if let Some(projection) = projection {
                    projection.boundary_segments(rect, [edge[0], edge[1]])
                } else {
                    vec![[view.screen(rect, edge[0]), view.screen(rect, edge[1])]]
                };
                for segment in segments {
                    if let Some(segment) = crate::coverage::clip_segment(rect.expand(3.), segment) {
                        painter.line_segment(segment, Stroke::new(3_f32, Color32::WHITE));
                        painter.line_segment(segment, Stroke::new(1.7_f32, color));
                    }
                }
            }
        }
    }
}
