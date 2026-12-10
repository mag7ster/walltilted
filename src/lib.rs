use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Returns supported wallpaper files in stable filename order.
pub fn wallpapers(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file()
            && path.extension().and_then(|x| x.to_str()).is_some_and(|x| {
                ["png", "jpg", "jpeg", "webp"]
                    .iter()
                    .any(|ext| x.eq_ignore_ascii_case(ext))
            })
        {
            files.push(path);
        }
    }
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(files)
}

/// Case-insensitive substring matching on the filename.
pub fn matches(path: &Path, query: &str) -> bool {
    path.file_name().is_some_and(|name| {
        name.to_string_lossy()
            .to_lowercase()
            .contains(&query.to_lowercase())
    })
}

/// Constructs an IPC invocation without interpolating paths through a shell.
pub fn noctalia_command(path: &Path) -> Command {
    let mut cmd = Command::new("noctalia");
    cmd.arg("msg").arg("wallpaper-set").arg(path);
    cmd
}

pub fn apply_wallpaper(path: &Path) -> std::io::Result<Output> {
    noctalia_command(path).output()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_search() {
        assert!(matches(Path::new("/tmp/Кошка.webp"), "кошка"));
        assert!(!matches(Path::new("/tmp/Кошка.webp"), "собака"));
    }
    #[test]
    fn command_keeps_path_as_one_argument() {
        let command = noctalia_command(Path::new("/tmp/a b $(test).png"));
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["msg", "wallpaper-set", "/tmp/a b $(test).png"]);
    }
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub wallpaper_dir: PathBuf,
    pub monitor: Option<String>,
    pub card_width: u32,
    pub animation_ms: u32,
}
impl Default for Config {
    fn default() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        Self {
            wallpaper_dir: home.join("Pictures/wallpapers"),
            monitor: None,
            card_width: 180,
            animation_ms: 380,
        }
    }
}
impl Config {
    pub fn load() -> Result<Self, String> {
        let root = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .ok_or("HOME and XDG_CONFIG_HOME are unset")?;
        let path = root.join("walltilted/config.toml");
        let config: Self = match std::fs::read_to_string(&path) {
            Ok(s) => toml::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        if !(64..=600).contains(&config.card_width) || config.animation_ms > 5000 {
            return Err("card_width must be 64..=600 and animation_ms at most 5000".into());
        }
        Ok(config)
    }
}

#[cfg(test)]
mod additional_tests {
    use super::*;
    #[test]
    fn files_are_filtered_and_sorted() {
        let dir =
            std::env::temp_dir().join(format!("walltilted-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["b.JPG", "a.webp", "ignored.txt"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        std::fs::create_dir_all(dir.join("folder.png")).unwrap();
        let files = wallpapers(&dir).unwrap();
        assert_eq!(
            files
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
                .collect::<Vec<_>>(),
            ["a.webp", "b.JPG"]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn config_rejects_unknown_fields() {
        assert!(toml::from_str::<Config>("typo = 1").is_err());
        let config: Config = toml::from_str("card_width = 250\nanimation_ms = 300").unwrap();
        assert_eq!(config.card_width, 250);
    }
}

/// Returns the next index and an offset correction for seamless wrapping.
pub fn advance_selection(current: usize, delta: i32, len: usize) -> Option<(usize, i32)> {
    if len == 0 {
        return None;
    }
    if len == 1 {
        return Some((0, 0));
    }
    let next = current as i32 + delta;
    let count = len as i32;
    let wraps = next.div_euclid(count);
    Some((next.rem_euclid(count) as usize, -wraps * count))
}

#[cfg(test)]
mod navigation_tests {
    use super::advance_selection;
    #[test]
    fn wraps_in_both_directions_and_handles_empty() {
        assert_eq!(advance_selection(0, -1, 5), Some((4, 5)));
        assert_eq!(advance_selection(4, 1, 5), Some((0, -5)));
        assert_eq!(advance_selection(2, 1, 5), Some((3, 0)));
        assert_eq!(advance_selection(0, 1, 0), None);
    }
}

/// Resolve a Noctalia path against the scanned library, including symlinks.
pub fn find_wallpaper(files: &[PathBuf], path: &Path) -> Option<usize> {
    if let Some(index) = files.iter().position(|candidate| candidate == path) {
        return Some(index);
    }
    let target = std::fs::canonicalize(path).ok()?;
    files
        .iter()
        .position(|candidate| std::fs::canonicalize(candidate).ok().as_ref() == Some(&target))
}

/// Store the last highlighted file when Noctalia is unavailable or has no matching image.
pub fn state_file() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .map(|p| p.join("walltilted/selected"))
}

pub fn load_selected() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    std::fs::read(state_file()?)
        .ok()
        .map(std::ffi::OsString::from_vec)
        .map(PathBuf::from)
}

pub fn save_selected(path: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let state =
        state_file().ok_or_else(|| std::io::Error::other("XDG state directory unavailable"))?;
    std::fs::create_dir_all(state.parent().unwrap())?;
    let temp = state.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temp, path.as_os_str().as_bytes())?;
    std::fs::rename(temp, state)
}

#[cfg(test)]
mod selection_tests {
    use super::*;
    #[test]
    fn current_wallpaper_matches_direct_path_and_symlink() {
        let dir =
            std::env::temp_dir().join(format!("wallpaper-select-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let image = dir.join("image with space.png");
        let link = dir.join("alias.png");
        std::fs::write(&image, b"image").unwrap();
        std::os::unix::fs::symlink(&image, &link).unwrap();
        let files = vec![image.clone()];
        assert_eq!(find_wallpaper(&files, &image), Some(0));
        assert_eq!(find_wallpaper(&files, &link), Some(0));
        assert_eq!(find_wallpaper(&files, &dir.join("missing")), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Converts continuous horizontal scrolling into bounded carousel steps.
#[derive(Default)]
pub struct ScrollFilter {
    accumulated: f64,
    last_step_ms: Option<u32>,
}
impl ScrollFilter {
    pub fn push(
        &mut self,
        time_ms: u32,
        amount: f64,
        stopped: bool,
        interval_ms: u32,
    ) -> Option<i32> {
        const STEP: f64 = 24.0;
        if !amount.is_finite() {
            self.accumulated = 0.0;
            return None;
        }
        if amount != 0.0 && self.accumulated != 0.0 && amount.signum() != self.accumulated.signum()
        {
            self.accumulated = 0.0;
        }
        self.accumulated = (self.accumulated + amount).clamp(-STEP, STEP);
        let allowed = self
            .last_step_ms
            .is_none_or(|last| time_ms.wrapping_sub(last) >= interval_ms);
        let step = if self.accumulated.abs() >= STEP && allowed {
            let direction = if self.accumulated > 0.0 { 1 } else { -1 };
            self.accumulated = 0.0;
            self.last_step_ms = Some(time_ms);
            Some(direction)
        } else {
            None
        };
        if stopped {
            self.accumulated = 0.0;
        }
        step
    }
}

#[cfg(test)]
mod scroll_tests {
    use super::ScrollFilter;
    #[test]
    fn accumulates_motion_limits_rate_and_resets() {
        let mut f = ScrollFilter::default();
        assert_eq!(f.push(0, 10.0, false, 60), None);
        assert_eq!(f.push(10, 14.0, false, 60), Some(1));
        assert_eq!(f.push(20, 200.0, false, 60), None);
        assert_eq!(f.push(70, 1.0, false, 60), Some(1));
        assert_eq!(f.push(140, -24.0, true, 60), Some(-1));
        assert_eq!(f.push(210, 0.0, false, 60), None);
    }
    #[test]
    fn handles_reversal_and_timestamp_wrap() {
        let mut f = ScrollFilter::default();
        assert_eq!(f.push(u32::MAX - 30, 24.0, false, 60), Some(1));
        assert_eq!(f.push(40, -24.0, false, 60), Some(-1));
        assert_eq!(f.push(120, 10.0, false, 60), None);
        assert_eq!(f.push(130, -10.0, false, 60), None);
    }
}
