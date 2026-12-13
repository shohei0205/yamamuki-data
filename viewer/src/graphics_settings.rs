//! 画面提示の設定はウィンドウ作成前に読み込む。
use std::path::PathBuf;
fn path() -> Option<PathBuf> {
    eframe::storage_dir(crate::APP_ID).map(|dir| dir.join("graphics.json"))
}
pub fn load() -> bool {
    Settings::load().vsync
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Haze {
    pub enabled: bool,
    pub strength: f64,
}
impl Default for Haze {
    fn default() -> Self {
        Self {
            enabled: true,
            strength: 1.,
        }
    }
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Grid {
    pub enabled: bool,
    pub spacing_m: u32,
    pub reference_y: Option<f64>,
}
impl Default for Grid {
    fn default() -> Self {
        Self {
            enabled: false,
            spacing_m: 100,
            reference_y: None,
        }
    }
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    pub vsync: bool,
    pub haze: Haze,
    pub grid: Grid,
}
impl Settings {
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }
    pub fn save(&self) -> anyhow::Result<()> {
        let path = path().ok_or_else(|| anyhow::anyhow!("設定の保存先がありません"))?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, serde_json::to_vec_pretty(self)?)?;
        Ok(())
    }
}
pub fn present_mode(vsync: bool) -> eframe::wgpu::PresentMode {
    if vsync {
        eframe::wgpu::PresentMode::AutoVsync
    } else {
        eframe::wgpu::PresentMode::AutoNoVsync
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn haze_defaults_and_disabled_strength_survive_roundtrip() {
        let old: Haze = serde_json::from_str("{}").unwrap();
        assert!(old.enabled && old.strength == 1.);
        let saved = Haze {
            enabled: false,
            strength: 0.3,
        };
        let restored: Haze = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        assert!(!restored.enabled && restored.strength == 0.3);
    }

    #[test]
    fn graphics_settings_preserve_grid_along_with_existing_settings() {
        let mut settings: Settings =
            serde_json::from_str(r#"{"vsync":true,"haze":{"enabled":false,"strength":0.4}}"#)
                .unwrap();
        assert!(!settings.grid.enabled);
        assert_eq!(settings.grid.spacing_m, 100);
        settings.grid = Grid {
            enabled: true,
            spacing_m: 250,
            reference_y: Some(0.4),
        };
        let restored: Settings = serde_json::from_slice(&serde_json::to_vec(&settings).unwrap())
            .unwrap();
        assert!(restored.vsync && !restored.haze.enabled && restored.grid.enabled);
        assert_eq!(restored.haze.strength, 0.4);
        assert_eq!(restored.grid.spacing_m, 250);
        assert_eq!(restored.grid.reference_y, Some(0.4));
    }
}
