//! Personal presentation only. No project writes and no executable settings.
use serde::{Deserialize, Serialize};
use std::{
    env, fs, io,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Position {
    #[default]
    Bottom,
    Sidebar,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    progress: Position,
    previous: Option<Position>,
    revision: u64,
}

#[derive(Default, Debug, Clone)]
pub struct Presentation {
    saved: Settings,
    preview: Option<Position>,
}

fn file() -> Result<PathBuf> {
    let absolute = |k| {
        env::var_os(k)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let base = absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|h| h.join(".config")))
        .ok_or("No personal configuration directory")?;
    Ok(base.join("bridle/tui-chat.json"))
}

fn read(path: &Path) -> Result<Settings> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(e.into()),
    }
}

impl Presentation {
    pub fn load() -> Result<Self> {
        Ok(Self {
            saved: read(&file()?)?,
            preview: None,
        })
    }

    pub fn sidebar(&self) -> bool {
        self.preview.unwrap_or(self.saved.progress) == Position::Sidebar
    }

    pub fn command(&mut self, action: &str) -> String {
        self.change(action)
            .unwrap_or_else(|e| format!("Layout: {e}"))
    }

    fn change(&mut self, action: &str) -> Result<String> {
        match action {
            "reload" => {
                *self = Self::load()?;
                Ok("Reloaded personal layout".into())
            }
            "inspect" | "" => {
                let position = if self.sidebar() { "sidebar" } else { "bottom" };
                let phase = if self.preview.is_some() {
                    "preview"
                } else {
                    "saved"
                };
                Ok(format!(
                    "Personal progress: {position} ({phase}, r{})",
                    self.saved.revision
                ))
            }
            "preview sidebar" | "preview bottom" => {
                self.preview = Some(if action == "preview sidebar" {
                    Position::Sidebar
                } else {
                    Position::Bottom
                });
                Ok("Preview only · layout apply / layout discard".into())
            }
            "discard" => {
                self.preview = None;
                Ok("Preview discarded".into())
            }
            "apply" => {
                let next = self.preview.ok_or("Preview a layout first")?;
                if next == self.saved.progress {
                    self.preview = None;
                    return Ok("No change".into());
                }
                self.commit(&file()?, next, Some(self.saved.progress))?;
                Ok("Applied personal layout · layout undo".into())
            }
            "undo" => {
                if self.preview.is_some() {
                    return Err("Discard preview first".into());
                }
                self.commit(
                    &file()?,
                    self.saved.previous.ok_or("Nothing to undo")?,
                    None,
                )?;
                Ok("Restored personal layout".into())
            }
            _ => Err("Expected inspect, preview sidebar|bottom, apply, discard or undo".into()),
        }
    }

    fn commit(
        &mut self,
        path: &Path,
        progress: Position,
        previous: Option<Position>,
    ) -> Result<()> {
        fs::create_dir_all(path.parent().unwrap())?;
        let lock = fs::File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(path.with_extension("lock"))?;
        lock.lock()?;
        if read(path)? != self.saved {
            return Err("Settings changed; use layout reload".into());
        }
        let next = Settings {
            progress,
            previous,
            revision: self
                .saved
                .revision
                .checked_add(1)
                .ok_or("revision overflow")?,
        };
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let file = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let result = (|| -> Result<()> {
            serde_json::to_writer_pretty(&file, &next)?;
            file.sync_all()?;
            fs::rename(&tmp, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result?;
        self.saved = next;
        self.preview = None;
        Ok(())
    }
}
