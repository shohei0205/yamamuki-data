use eframe::egui;
use std::{
    collections::{BTreeMap, VecDeque},
    time::Instant,
};

#[derive(Default)]
pub struct Activity {
    requests: usize,
    received: usize,
    pub cached: usize,
    active: BTreeMap<usize, String>,
    log: VecDeque<(Instant, String)>,
}

impl Activity {
    pub fn start(&mut self, url: String) -> usize {
        self.requests += 1;
        self.active.insert(self.requests, url);
        self.requests
    }

    pub fn finish(
        &mut self,
        id: usize,
        status: Option<u16>,
        bytes: usize,
        error: Option<&anyhow::Error>,
    ) {
        let Some(url) = self.active.remove(&id) else {
            return;
        };
        self.received += bytes;
        let status = status.map_or_else(|| "応答なし".to_owned(), |code| format!("HTTP {code}"));
        let mut message = format!("{status} · {bytes} B · {url}");
        if let Some(error) = error {
            message.push_str(&format!(" · {error:#}"));
        }
        self.log.push_front((Instant::now(), message));
        self.log.truncate(100);
    }

    pub fn latest_log(&self) -> Option<(Instant, &str)> {
        self.log.front().map(|(at, line)| (*at, line.as_str()))
    }

    pub fn ui(&self, ui: &mut egui::Ui) {
        ui.label(format!(
            "起動後のリクエスト {} 件 · 受信 {:.2} MiB · ディスクキャッシュ {} 件",
            self.requests,
            self.received as f64 / 1_048_576.,
            self.cached
        ));
        for url in self.active.values() {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(format!("取得中 · {url}"));
            });
        }
        ui.collapsing("オンライン地図の取得ログ", |ui| {
            egui::ScrollArea::vertical()
                .id_salt("online-map-download-log")
                .max_height(160.)
                .show(ui, |ui| {
                    for (_, message) in &self.log {
                        ui.label(message);
                    }
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_other_active_requests_when_one_finishes() {
        let mut activity = Activity::default();
        let first = activity.start("https://example.test/5/1/2.png".into());
        let second = activity.start("https://example.test/5/1/3.png".into());
        activity.finish(second, Some(200), 250, None);
        assert_eq!(activity.requests, 2);
        assert_eq!(activity.received, 250);
        assert!(activity.active.contains_key(&first));
        assert!(
            activity
                .latest_log()
                .unwrap()
                .1
                .contains("HTTP 200 · 250 B")
        );
        activity.finish(first, Some(304), 0, None);
        assert!(activity.active.is_empty());
        assert_eq!(activity.received, 250);
        assert!(activity.latest_log().unwrap().1.contains("HTTP 304 · 0 B"));
    }
}
