use super::{ExportStage, StitcherApp};
use crate::media::exporter::Draft;
use std::io;
use std::path::{Path, PathBuf};

const GIF_DIR: &str = "gif_folder.txt";
const LAST_DIR: &str = "last_export_dir.txt";

pub(super) fn config_path(name: &str) -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA")
            .or_else(|| std::env::var_os("LOCALAPPDATA"))
            .map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|s| Path::new(s).is_absolute())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|s| PathBuf::from(s).join(".config")))
    }?;
    Some(base.join("video-gif-stitcher").join(name))
}

fn read_folder(name: &str) -> Option<PathBuf> {
    let path = PathBuf::from(std::fs::read_to_string(config_path(name)?).ok()?);
    path.is_dir().then_some(path)
}

fn remember_folder(name: &str, dir: &Path) -> io::Result<()> {
    let path =
        config_path(name).ok_or_else(|| io::Error::other("Missing configuration directory"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        path,
        dir.to_str()
            .ok_or_else(|| io::Error::other("Folder name is not UTF-8"))?,
    )
}

pub(super) fn gif_folder() -> Option<PathBuf> {
    read_folder(GIF_DIR)
}
pub(super) fn load_last_export_dir() -> Option<PathBuf> {
    read_folder(LAST_DIR)
}
pub(super) fn save_last_export_dir(dir: &Path) {
    let _ = remember_folder(LAST_DIR, dir);
}

pub(super) fn open_folder(path: &Path) {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program).arg(path).spawn();
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    ChooseFolder,
    Quick,
    As,
}

impl StitcherApp {
    fn gif_dialog(&self) -> rfd::FileDialog {
        let dialog = rfd::FileDialog::new();
        let start = self
            .gif_dir
            .as_deref()
            .filter(|p| p.is_dir())
            .or(self.last_export_dir.as_deref().filter(|p| p.is_dir()))
            .or_else(|| self.meta.as_ref()?.path.parent());
        if let Some(dir) = start {
            dialog.set_directory(dir)
        } else {
            dialog
        }
    }

    pub(super) fn gif_save_action(&mut self, action: Action) {
        let choose = matches!(action, Action::ChooseFolder);
        if choose || (matches!(action, Action::Quick) && self.gif_dir.is_none()) {
            let Some(dir) = self
                .gif_dialog()
                .set_title("Choose GIF save folder")
                .pick_folder()
            else {
                return;
            };
            if remember_folder(GIF_DIR, &dir).is_err() {
                self.show_toast("This folder will only be remembered for this session");
            }
            self.gif_dir = Some(dir);
            if let Some(ExportStage::Review(review)) = &mut self.export_modal {
                review.save_error = None;
            }
            if choose {
                return;
            }
        }

        let Some(meta) = self.meta.as_ref() else {
            return;
        };
        let stem = meta.path.file_stem().unwrap_or_default().to_string_lossy();
        let dialog = self.gif_dialog();
        let Some(ExportStage::Review(review)) = &mut self.export_modal else {
            return;
        };
        if review.requested != self.settings {
            return;
        }
        let result = match action {
            Action::ChooseFolder => return,
            Action::Quick => {
                let Some(folder) = self.gif_dir.as_deref() else {
                    return;
                };
                let timestamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S").to_string();
                save_numbered(&review.draft, folder, &format!("{stem}_{timestamp}"))
            }
            Action::As => {
                let Some(path) = dialog
                    .set_title("Save GIF as")
                    .add_filter("GIF Image", &["gif"])
                    .set_file_name(format!("{stem}_clips.gif"))
                    .save_file()
                else {
                    return;
                };
                save_as(&review.draft, &meta.path, path)
            }
        };
        match result {
            Ok(path) => {
                review.saved = Some(path);
                review.save_error = None;
            }
            Err(err) => review.save_error = Some(format!("Could not save GIF. {err}")),
        }
    }
}

// Never overwrite, even if two windows save the same clip in the same second.
fn save_numbered(draft: &Draft, folder: &Path, base: &str) -> io::Result<PathBuf> {
    for i in 0u32.. {
        let name = if i == 0 {
            format!("{base}.gif")
        } else {
            format!("{base}_{i}.gif")
        };
        let path = folder.join(name);
        if path.try_exists()? {
            continue;
        }
        match draft.save(&path, false) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("No free filename"))
}

fn save_as(draft: &Draft, source: &Path, mut path: PathBuf) -> io::Result<PathBuf> {
    let explicit = path
        .extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("gif"));
    if !explicit {
        path.as_mut_os_string().push(".gif");
    }
    // An appended extension has not been confirmed by the native replace prompt.
    let overwrite = explicit && path.try_exists()?;
    if overwrite && path.canonicalize()? == source.canonicalize()? {
        return Err(io::Error::other(
            "Choose another name to keep the source intact.",
        ));
    }
    draft.save(&path, overwrite)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_second_saves_and_named_files_are_safe() {
        let dir = tempfile::tempdir().unwrap();
        let file = tempfile::NamedTempFile::new_in(dir.path())
            .unwrap()
            .into_temp_path();
        let bytes = b"encoded GIF";
        std::fs::write(&file, bytes).unwrap();
        let draft = Draft {
            file: std::sync::Arc::new(file),
            bytes: bytes.len() as u64,
            frames: 1,
            actual: Default::default(),
        };
        let base = "clip_2026-01-02_13-45-12";
        let first = save_numbered(&draft, dir.path(), base).unwrap();
        assert_eq!(first, dir.path().join(format!("{base}.gif")));
        std::fs::write(&first, b"original").unwrap();
        let second = save_numbered(&draft, dir.path(), base).unwrap();
        assert_eq!(second, dir.path().join(format!("{base}_1.gif")));
        assert_eq!(std::fs::read(second).unwrap(), bytes);
        assert!(save_as(&draft, &first, first.clone()).is_err());
        assert!(save_as(&draft, &first, dir.path().join(base)).is_err());
        assert_eq!(std::fs::read(&first).unwrap(), b"original");
        let custom = save_as(&draft, &first, dir.path().join("my cut")).unwrap();
        assert_eq!(custom, dir.path().join("my cut.gif"));
        assert_eq!(std::fs::read(custom).unwrap(), bytes);
    }
}
