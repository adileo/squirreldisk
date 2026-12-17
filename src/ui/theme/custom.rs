use super::{builtins, Theme};
use eframe::egui::Color32;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn directory() -> Option<PathBuf> {
    crate::settings::config_dir().map(|dir| dir.join("themes"))
}

pub fn load(on_error: impl FnMut(String)) -> Vec<Arc<Theme>> {
    load_from(directory().as_deref(), on_error)
}

fn load_from(dir: Option<&Path>, mut on_error: impl FnMut(String)) -> Vec<Arc<Theme>> {
    let mut themes = builtins();
    let builtin_count = themes.len();
    let mut files = Vec::new();
    if let Some(dir) = dir {
        match std::fs::read_dir(dir) {
            Ok(entries) => files.extend(
                entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json")) && p.is_file()),
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => on_error(format!("{}: {e}", dir.display())),
        }
    }
    // Settings identify a theme by name. The first valid file wins.
    files.sort();
    for path in files {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        match read(&path, &themes[..builtin_count]) {
            Ok(t) if themes.iter().any(|other| other.name == t.name) => on_error(format!("{name}: duplicate theme name")),
            Ok(t) => themes.push(t),
            Err(e) => on_error(format!("{name}: {e}")),
        }
    }
    themes.into_iter().map(Arc::new).collect()
}

fn read(path: &Path, bases: &[Theme]) -> Result<Theme, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() > 64 * 1024 {
        return Err("theme exceeds 64 KiB".into());
    }
    let data: CustomTheme = serde_json::from_reader(std::io::BufReader::new(file)).map_err(|e| e.to_string())?;
    data.apply(bases)
}

#[derive(serde::Deserialize)]
struct CustomTheme {
    name: String,
    base: Option<String>,
    dark: Option<bool>,
    depth_light: Option<f32>,
    wheel: Option<Vec<String>>,
    #[serde(flatten)]
    colors: BTreeMap<String, String>,
}

fn color(hex: &str) -> Result<Color32, String> {
    let digits = hex.strip_prefix('#').filter(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    let rgb = digits.and_then(|s| u32::from_str_radix(s, 16).ok()).ok_or("expected #RRGGBB")?;
    let [_, r, g, b] = rgb.to_be_bytes();
    Ok(Color32::from_rgb(r, g, b))
}

impl CustomTheme {
    fn apply(self, bases: &[Theme]) -> Result<Theme, String> {
        let name = self.name.trim();
        if name.is_empty() || name.contains(char::is_control) {
            return Err("invalid theme name".into());
        }
        let base = self.base.as_deref().unwrap_or(&bases[0].name);
        let mut t = bases.iter().find(|b| b.name == base).ok_or("unknown built-in theme")?.clone();
        t.name = name.to_string();
        t.dark = self.dark.unwrap_or(t.dark);
        if let Some(depth) = self.depth_light {
            if !(-1.0..=1.0).contains(&depth) {
                return Err("depth_light must be between -1 and 1".into());
            }
            t.depth_light = depth;
        }
        if let Some(wheel) = self.wheel {
            if wheel.is_empty() {
                return Err("wheel needs at least one colour".into());
            }
            t.wheel = wheel.iter().map(|hex| color(hex).map(|c| [c.r(), c.g(), c.b()])).collect::<Result<_, _>>()?;
        }
        for (key, hex) in self.colors {
            let field = match key.as_str() {
                "bg_top" => &mut t.bg_top,
                "bg_bottom" => &mut t.bg_bottom,
                "surface" => &mut t.surface,
                "surface_hi" => &mut t.surface_hi,
                "stroke" => &mut t.stroke,
                "text" => &mut t.text,
                "text_dim" => &mut t.text_dim,
                "text_faint" => &mut t.text_faint,
                "accent" => &mut t.accent,
                "accent2" => &mut t.accent2,
                "danger" => &mut t.danger,
                "ok" => &mut t.ok,
                "warn" => &mut t.warn,
                "neutral" => &mut t.neutral,
                _ => return Err(format!("unknown theme field {key}")),
            };
            *field = color(&hex).map_err(|e| format!("{key}: {e}"))?;
        }
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme::by_name;
    use std::fs;

    #[test]
    fn sample_inherits_the_base_and_overrides_the_chart() {
        let bases = builtins();
        let data: CustomTheme = serde_json::from_str(include_str!("../../../assets/themes/lagoon.json")).unwrap();
        let t = data.apply(&bases).unwrap();
        assert_eq!(t.name, "Lagoon");
        assert_eq!(t.text, bases.iter().find(|b| b.name == "Midnight Neon").unwrap().text);
        assert_eq!(t.accent, Color32::from_rgb(0x55, 0xe4, 0xbe));
        assert_eq!(t.wheel_at(0.0), Color32::from_rgb(0x1f, 0xc8, 0xb7));
        assert_eq!(t.wheel_at(1.0), t.wheel_at(0.0));
    }

    #[test]
    fn rejects_invalid_overrides() {
        for field in [r#""wheel":[]"#, r##""wheel":["#12345g"]"##, r#""text":"no""#, r#""base":"Missing""#, r#""depth_light":3"#, r#""typo":"red""#] {
            let data: CustomTheme = serde_json::from_str(&format!(r#"{{"name":"test",{field}}}"#)).unwrap();
            assert!(data.apply(&builtins()).is_err(), "{field}");
        }
    }

    #[test]
    fn reload_keeps_builtins_and_skips_bad_files() {
        let dir = std::env::temp_dir().join(format!("sqd-themes-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let count = builtins().len();
        fs::write(dir.join("b.json"), r#"{"name":"Lagoon","dark":false}"#).unwrap();
        fs::write(dir.join("a.JSON"), r#"{"name":" Lagoon ","dark":true}"#).unwrap();
        fs::write(dir.join("broken.json"), "{").unwrap();
        fs::write(dir.join("collision.json"), r#"{"name":"Paper"}"#).unwrap();
        fs::write(dir.join("skip.txt"), "{}").unwrap();
        fs::write(dir.join("oversize.json"), " ".repeat(65537)).unwrap();
        let mut errors = Vec::new();
        let themes = load_from(Some(&dir), |e| errors.push(e));
        assert_eq!(errors.len(), 4);
        assert!(errors.iter().any(|e| e.contains("64 KiB")));
        assert_eq!(themes.len(), count + 1);
        assert!(by_name(&themes, "Lagoon").dark);
        assert!(!by_name(&themes, "Paper").dark);
        fs::remove_dir_all(&dir).unwrap();
        let themes = load_from(Some(&dir), |e| panic!("{e}"));
        assert_eq!(themes.len(), count);
        assert_eq!(by_name(&themes, "Lagoon").name, "Hazelnut");
    }
}
