use std::path::Path;

use bridle_plugin::scaffold_python_plugin;

/// Deterministically detected project archetype (zero-AI offline baseline).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectProfile {
    Godot,
    WebApi,
    Music,
    Blank,
}

impl ProjectProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Godot => "godot",
            Self::WebApi => "web-api",
            Self::Music => "music",
            Self::Blank => "blank",
        }
    }

    pub fn default_surface(self) -> &'static str {
        match self {
            Self::Godot => "gui",
            Self::WebApi => "tui",
            Self::Music | Self::Blank => "cli",
        }
    }

    pub fn from_override(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "godot" => Some(Self::Godot),
            "web" | "web-api" | "api" | "code" => Some(Self::WebApi),
            "music" | "songs" => Some(Self::Music),
            "blank" | "minimal" => Some(Self::Blank),
            _ => None,
        }
    }
}

/// Inspect a directory (<10ms, offline) to infer the project's natural shape.
pub fn detect_project_profile(dir: &Path) -> ProjectProfile {
    if dir.join("project.godot").exists() {
        return ProjectProfile::Godot;
    }
    if dir.join("Cargo.toml").exists()
        || dir.join("package.json").exists()
        || dir.join("pyproject.toml").exists()
        || dir.join("go.mod").exists()
    {
        return ProjectProfile::WebApi;
    }

    let mut text_like = 0usize;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Some(ext) = entry.path().extension().and_then(|e| e.to_str()) {
                if matches!(ext.to_lowercase().as_str(), "txt" | "cho" | "chordpro" | "md") {
                    text_like += 1;
                }
            }
        }
    }
    if text_like > 0 {
        return ProjectProfile::Music;
    }

    ProjectProfile::Blank
}

/// Initialize `.bridle/bridle.toml` (and a starter local plugin if applicable) in `dir`.
pub fn init_project_dir(
    dir: &Path,
    name_override: Option<&str>,
    profile_override: Option<&str>,
) -> Result<(ProjectProfile, std::path::PathBuf), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir.join(".bridle"))?;

    let profile = match profile_override {
        Some(raw) => ProjectProfile::from_override(raw)
            .ok_or_else(|| format!("unknown profile '{raw}' (expected: music, web-api, godot, blank)"))?,
        None => detect_project_profile(dir),
    };

    let project_name = name_override
        .map(ToOwned::to_owned)
        .or_else(|| {
            dir.file_name()
                .and_then(|n| n.to_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "bridle-project".into());

    let manifest_path = dir.join(".bridle/bridle.toml");
    if manifest_path.exists() {
        return Ok((profile, manifest_path));
    }

    let plugins_block = match profile {
        ProjectProfile::Music => {
            let plugin_dir = dir.join(".bridle/plugins/song-to-html");
            if !plugin_dir.exists() {
                scaffold_python_plugin(
                    &plugin_dir,
                    "song-to-html",
                    "Render plain-text songs to HTML",
                    "song.render",
                )?;
            }
            r#"
[[plugins]]
id = "song-to-html"
source = "./.bridle/plugins/song-to-html"
enabled = true
"#
        }
        ProjectProfile::WebApi | ProjectProfile::Godot | ProjectProfile::Blank => "",
    };

    let toml = format!(
        r#"[project]
name = "{project_name}"
default_surface = "{surface}"

[intelligence]
mode = "offline-first"
classifier = "local"
llm = "local"
{plugins_block}"#,
        surface = profile.default_surface(),
    );

    std::fs::write(&manifest_path, toml)?;
    Ok((profile, manifest_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn detects_godot_web_music_and_blank_profiles() {
        let tmp = tempdir().unwrap();
        assert_eq!(detect_project_profile(tmp.path()), ProjectProfile::Blank);

        std::fs::write(tmp.path().join("song.txt"), "[C]hello").unwrap();
        assert_eq!(detect_project_profile(tmp.path()), ProjectProfile::Music);

        std::fs::write(tmp.path().join("Cargo.toml"), "[package]").unwrap();
        assert_eq!(detect_project_profile(tmp.path()), ProjectProfile::WebApi);

        std::fs::write(tmp.path().join("project.godot"), "").unwrap();
        assert_eq!(detect_project_profile(tmp.path()), ProjectProfile::Godot);
    }

    #[test]
    fn init_creates_manifest_and_music_starter_plugin() {
        let tmp = tempdir().unwrap();
        std::fs::write(tmp.path().join("demo.txt"), "[G]Hello").unwrap();
        let (profile, manifest) = init_project_dir(tmp.path(), Some("band"), None).unwrap();
        assert_eq!(profile, ProjectProfile::Music);
        assert!(manifest.exists());
        assert!(tmp.path().join(".bridle/plugins/song-to-html/plugin.toml").exists());
    }
}
