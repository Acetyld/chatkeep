//! Claude Code's own command. chatkeep changes local servers and plugins only through it:
//! Claude Code rewrites `.claude.json` while it runs, so a second writer would lose changes.

use anyhow::{Context, Result, bail};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::claude::{Layout, doctor};
use crate::ui;

/// Names the `claude` command to use instead of the one chatkeep finds.
pub const BIN_ENV: &str = "CHATKEEP_CLAUDE_BIN";

#[derive(Debug, Clone)]
pub struct ClaudeCli {
    pub bin: PathBuf,
    /// Set when the data is not in `~/.claude`, so the command works on the same data.
    config_dir: Option<PathBuf>,
}

/// The `claude` command: the one `CHATKEEP_CLAUDE_BIN` names, else the one on `PATH`, else the
/// newest copy the desktop app keeps for its Code tab.
pub fn find(layout: &Layout) -> Option<PathBuf> {
    std::env::var_os(BIN_ENV)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(doctor::cli_on_path)
        .or_else(|| bundled(layout))
}

/// The newest `claude` the desktop app downloaded: `claude-code/<version>/<build>/...`.
fn bundled(layout: &Layout) -> Option<PathBuf> {
    let root = layout.desktop_dir.as_ref()?.join("claude-code");
    let mut versions: Vec<(semver::Version, PathBuf)> = std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let version = semver::Version::parse(&entry.file_name().to_string_lossy()).ok()?;
            Some((version, entry.path()))
        })
        .collect();
    versions.sort_by(|a, b| b.0.cmp(&a.0));
    let inside: &[&[&str]] = &[
        &["claude.app", "Contents", "MacOS", "claude"],
        &["claude"],
        &["claude.exe"],
    ];
    versions.into_iter().find_map(|(_, dir)| {
        let mut builds: Vec<PathBuf> = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|entry| entry.path())
            .collect();
        builds.sort();
        builds.into_iter().find_map(|build| {
            inside
                .iter()
                .map(|parts| {
                    parts
                        .iter()
                        .fold(build.clone(), |path, part| path.join(part))
                })
                .find(|candidate| candidate.is_file())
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

    /// Run `claude ARGS` and return what it printed. `hide` holds text that must not show up
    /// in an error, such as an address the user typed.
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
        let clean = |bytes: &[u8]| {
            let mut text = String::from_utf8_lossy(bytes).into_owned();
            for secret in hide.iter().filter(|secret| !secret.is_empty()) {
                text = text.replace(secret, "(hidden)");
            }
            text
        };
        let stdout = clean(&output.stdout);
        if output.status.success() {
            return Ok(stdout);
        }
        let stderr = clean(&output.stderr);
        let said = stderr
            .lines()
            .chain(stdout.lines())
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("it gave no reason")
            .to_string();
        let shown: Vec<String> = args.iter().take(2).cloned().collect();
        bail!("claude {} failed: {said}", shown.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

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

    #[test]
    fn the_newest_copy_of_the_app_is_found() {
        let tmp = tempfile::tempdir().unwrap();
        let layout = layout(tmp.path());
        for version in ["2.1.9", "2.1.30"] {
            let dir = tmp
                .path()
                .join("Claude/claude-code")
                .join(version)
                .join("abc/claude.app/Contents/MacOS");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("claude"), "").unwrap();
        }
        let found = bundled(&layout).unwrap();
        assert!(
            found.to_string_lossy().contains("2.1.30"),
            "{}",
            found.display()
        );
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
