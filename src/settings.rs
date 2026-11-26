use serde::{Deserialize, Serialize};
use crate::Controls;
use crate::preview::{DEFAULT_SCALE, MIN_SCALE};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub volume: f32,
    pub audio: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<(i32, i32)>,
    pub preview_scale: f32,
    pub wifi: bool,
    pub vietnamese: bool,
    pub airplay_name: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self { volume: 100.0, audio: true, position: None, preview_scale: DEFAULT_SCALE, wifi: false, vietnamese: false, airplay_name: crate::APP_NAME.into() }
    }
}

pub fn airplay_name(value: &str) -> Option<&str> {
    let name = value.trim();
    (!name.is_empty() && name.len() <= 50 && !name.chars().any(char::is_control)).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::airplay_name;

    #[test]
    fn airplay_name_checks_trimmed_utf8_length_and_controls() {
        assert_eq!(airplay_name("  Phòng chiếu  "), Some("Phòng chiếu"));
        assert!(airplay_name("   ").is_none());
        assert!(airplay_name("one\ntwo").is_none());
        assert!(airplay_name(&"ế".repeat(17)).is_none());
        assert!(airplay_name(&"a".repeat(50)).is_some());
    }
}

impl Settings {
    pub fn load() -> Self {
        let previous = [
            crate::data_dir(),
            crate::legacy_data_dir(),
            crate::local_data_root().join("Zino"),
        ].into_iter().find_map(|dir| {
            let data = std::fs::read(dir.join("settings.json")).ok()?;
            serde_json::from_slice::<serde_json::Value>(&data).ok()
        });
        let Some(mut previous) = previous else { return Self::default() };
        let old_position = previous["x"].as_i64().zip(previous["y"].as_i64())
            .and_then(|(x, y)| Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?)));
        if previous["position"].is_null() {
            if let Some(position) = old_position { previous["position"] = serde_json::json!(position); }
        }
        let mut result: Self = serde_json::from_value(previous).unwrap_or_default();
        result.volume = result.volume.clamp(0.0, 100.0);
        result.preview_scale = result.preview_scale.clamp(MIN_SCALE, 1.0);
        result.airplay_name = airplay_name(&result.airplay_name).unwrap_or(crate::APP_NAME).into();
        result
    }

    pub fn with_ui(mut self, ui: &Controls) -> Self {
        self.volume = ui.get_volume_level();
        self.audio = ui.get_audio_enabled();
        self.wifi = ui.get_wifi();
        self.vietnamese = ui.get_vietnamese();
        self
    }

    pub fn save(&self) -> bool {
        let folder = crate::data_dir();
        let file = folder.join("settings.json");
        let temp = folder.join(format!("settings.{}.tmp", std::process::id()));
        let result = std::fs::create_dir_all(&folder)
            .and_then(|_| std::fs::write(&temp, serde_json::to_vec(self)?))
            .and_then(|_| std::fs::rename(&temp, &file));
        if let Err(error) = result {
            let _ = std::fs::remove_file(&temp);
            log::warn!("Settings: {error}");
            false
        } else { true }
    }
}
