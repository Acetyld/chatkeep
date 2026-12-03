//! Claude Code's own command. chatkeep changes local servers and plugins only through it:
//! Claude Code rewrites `.claude.json` while it runs, so a second writer would lose changes.

use anyhow::{Context, Result, bail};
use percent_encoding::percent_decode_str;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::address::telling_words;
use crate::claude::Layout;
use crate::ui;

/// Names the `claude` command to use instead of the one chatkeep finds.
pub const BIN_ENV: &str = "CHATKEEP_CLAUDE_BIN";

#[derive(Debug, Clone)]
pub struct ClaudeCli {
    pub bin: PathBuf,
    /// Set when the data is not in `~/.claude`, so the command works on the same data.
    config_dir: Option<PathBuf>,
}

/// A program chatkeep may start: a full path to a regular file that can be run.
fn runnable(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

/// `claude` in the folders `path` names. An empty entry and a relative one mean "the folder
/// I happen to be in"; a program found that way is not one the user chose, so they are
/// passed by.
fn on_path(path: Option<&OsStr>) -> Option<PathBuf> {
    let names: &[&str] = if cfg!(windows) {
        &["claude.exe", "claude.cmd"]
    } else {
        &["claude"]
    };
    std::env::split_paths(path?)
        .filter(|dir| dir.is_absolute())
        .flat_map(|dir| names.iter().map(move |name| dir.join(name)))
        .find(|candidate| runnable(candidate))
}

/// The `claude` command: the one `CHATKEEP_CLAUDE_BIN` names, else the one on `PATH`, else the
/// newest copy the desktop app keeps for its Code tab.
pub fn find(layout: &Layout) -> Option<PathBuf> {
    std::env::var_os(BIN_ENV)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .filter(|path| runnable(path))
        .or_else(|| on_path(std::env::var_os("PATH").as_deref()))
        .or_else(|| bundled(layout))
}

/// Whether nobody but the user could have put `path` there: it is the user's own, and not
/// open for everyone to write.
#[cfg(unix)]
fn only_the_users(path: &Path, owner: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.uid() == owner && meta.mode() & 0o002 == 0)
}

/// The newest `claude` the desktop app downloaded, exactly where the app puts it:
/// `claude-code/<version>/<build>/...`, without a link anywhere on the way, in folders that
/// are the user's own.
fn bundled(layout: &Layout) -> Option<PathBuf> {
    let app = layout.desktop_dir.as_ref()?;
    let root = app.join("claude-code").canonicalize().ok()?;
    if root != app.canonicalize().ok()?.join("claude-code") {
        return None;
    }
    #[cfg(unix)]
    let owner = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(app).ok()?.uid()
    };
    let real_dirs = |dir: &Path| -> Vec<PathBuf> {
        let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path())
            .collect();
        found.sort();
        found
    };
    let mut versions: Vec<(semver::Version, PathBuf)> = real_dirs(&root)
        .into_iter()
        .filter_map(|dir| {
            let version = semver::Version::parse(&dir.file_name()?.to_string_lossy()).ok()?;
            Some((version, dir))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    let inside: &[&[&str]] = &[
        &["claude.app", "Contents", "MacOS", "claude"],
        &["claude"],
        &["claude.exe"],
    ];
    versions.into_iter().find_map(|(_, version)| {
        real_dirs(&version).into_iter().find_map(|build| {
            inside.iter().find_map(|parts| {
                let candidate = parts
                    .iter()
                    .fold(build.clone(), |path, part| path.join(part));
                // A link anywhere below the app's folder makes the real path differ.
                if !runnable(&candidate) || candidate.canonicalize().ok()? != candidate {
                    return None;
                }
                #[cfg(unix)]
                {
                    let mut step = candidate.as_path();
                    loop {
                        if !only_the_users(step, owner) {
                            return None;
                        }
                        if step == root {
                            break;
                        }
                        step = step.parent()?;
                    }
                }
                Some(candidate)
            })
        })
    })
}

impl ClaudeCli {
    pub fn locate(layout: &Layout) -> Result<Self> {
        let Some(bin) = find(layout) else {
            return Err(ui::hinted(
                "the claude command was not found",
                "Install Claude Code, or open the Code tab of the Claude app once so it downloads its own copy.",
            ));
        };
        Ok(Self::at(bin, layout))
    }

    pub fn at(bin: PathBuf, layout: &Layout) -> Self {
        let default = dirs::home_dir().map(|home| home.join(".claude"));
        let config_dir = (default.as_deref() != Some(layout.config_dir.as_path()))
            .then(|| layout.config_dir.clone());
        Self { bin, config_dir }
    }

    /// The command line as text, for a plan.
    pub fn line(args: &[String]) -> String {
        std::iter::once("claude".to_string())
            .chain(args.iter().map(|arg| {
                if arg.contains(' ') {
                    format!("\"{arg}\"")
                } else {
                    arg.clone()
                }
            }))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Run `claude ARGS` and return what it printed. `hide` holds addresses that must not
    /// show up in an error. Claude Code may repeat one in another spelling or in part, so a
    /// line that holds any telling word of it is left out whole.
    pub fn run(&self, args: &[String], hide: &[&str]) -> Result<String> {
        let mut command = Command::new(&self.bin);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = &self.config_dir {
            command.env("CLAUDE_CONFIG_DIR", dir);
        }
        let output = command
            .output()
            .with_context(|| format!("failed to run {}", self.bin.display()))?;
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        if output.status.success() {
            return Ok(stdout);
        }
        let words: Vec<String> = hide
            .iter()
            .flat_map(|secret| telling_words(secret))
            .collect();
        let names_it = |line: &str| {
            let lower = line.to_lowercase();
            let decoded = percent_decode_str(&lower).decode_utf8_lossy().into_owned();
            words
                .iter()
                .any(|word| lower.contains(word) || decoded.contains(word))
        };
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let lines: Vec<String> = stderr
            .lines()
            .chain(stdout.lines())
            .map(super::address::clean)
            .filter(|line| !line.is_empty())
            .collect();
        let said = match lines.iter().find(|line| !names_it(line)) {
            Some(line) => line.clone(),
            None if lines.is_empty() => "it gave no reason".to_string(),
            None => "(hidden)".to_string(),
        };
        let shown: Vec<String> = args.iter().take(2).cloned().collect();
        bail!("claude {} failed: {said}", shown.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(root: &Path) -> Layout {
        Layout {
            config_dir: root.join(".claude"),
            config_file: root.join(".claude.json"),
            desktop_dir: Some(root.join("Claude")),
            chatkeep_home: root.join("chatkeep"),
        }
    }

    #[test]
    fn data_outside_the_home_folder_is_named_to_the_command() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = layout(tmp.path());
        let cli = ClaudeCli::at(PathBuf::from("claude"), &layout);
        assert_eq!(cli.config_dir.as_deref(), Some(layout.config_dir.as_path()));
    }

    #[cfg(unix)]
    fn program(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_newest_copy_of_the_app_is_found_when_it_is_the_users_own() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let layout = layout(&root);
        let copy = |version: &str| {
            root.join("Claude/claude-code")
                .join(version)
                .join("abc/claude.app/Contents/MacOS/claude")
        };
        program(&copy("2.1.9"), 0o755);
        program(&copy("2.1.30"), 0o755);
        assert_eq!(bundled(&layout), Some(copy("2.1.30")));
        // A copy everyone can write is passed by for the next one.
        program(&copy("2.1.30"), 0o757);
        assert_eq!(bundled(&layout), Some(copy("2.1.9")));
        // A copy that cannot run is none.
        program(&copy("2.1.9"), 0o644);
        assert_eq!(bundled(&layout), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_path_is_searched_for_a_program_in_a_full_folder_only() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        program(&root.join("plain/claude"), 0o644);
        program(&root.join("good/claude"), 0o755);
        std::fs::create_dir_all(root.join("folder/claude")).unwrap();
        let path = std::env::join_paths([
            PathBuf::new(),
            PathBuf::from("."),
            PathBuf::from("good"),
            root.join("plain"),
            root.join("folder"),
        ])
        .unwrap();
        assert_eq!(on_path(Some(&path)), None);
        let path = std::env::join_paths([PathBuf::from("good"), root.join("good")]).unwrap();
        assert_eq!(on_path(Some(&path)), Some(root.join("good/claude")));
        assert!(!runnable(Path::new("good/claude")));
    }

    #[test]
    fn a_command_line_quotes_what_holds_a_space() {
        let args = vec![
            "mcp".to_string(),
            "add".to_string(),
            "My Uploads".to_string(),
        ];
        assert_eq!(ClaudeCli::line(&args), "claude mcp add \"My Uploads\"");
    }
}
