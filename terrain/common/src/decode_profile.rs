//! 差分復号の測定専用。通常ビルドには含めない。
use std::{cell::RefCell, collections::BTreeMap, time::Instant};
thread_local! {static STATE:RefCell<Option<BTreeMap<&'static str,(u64,u128)>>> = const {RefCell::new(None)};}
pub struct Span {
    name: &'static str,
    started: Option<Instant>,
}
pub fn span(name: &'static str) -> Span {
    Span {
        name,
        started: STATE.with(|s| s.borrow().as_ref().map(|_| Instant::now())),
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        if let Some(t) = self.started {
            let ns = t.elapsed().as_nanos();
            STATE.with(|s| {
                if let Some(stats) = s.borrow_mut().as_mut() {
                    let v = stats.entry(self.name).or_default();
                    v.0 += 1;
                    v.1 += ns;
                }
            });
        }
    }
}
pub fn reset() {
    STATE.with(|s| *s.borrow_mut() = Some(BTreeMap::new()));
}
pub fn take() -> serde_json::Value {
    STATE.with(|s| serde_json::to_value(s.borrow_mut().take().unwrap_or_default()).unwrap())
}
