//! An account as an app of its own: `Claude (Name)` in the Start menu and on the
//! desktop, which opens the account's own Claude Desktop window, and an icon per
//! account (Claude's logo with the account's initials) for those shortcuts and
//! the window's taskbar button.
//!
//! The panel draws the icon (it has the fonts and a canvas) and hands its PNGs
//! over; they are kept as `icons\<uuid>.ico`, next to the key they were drawn
//! from, so the panel draws again only when the name or colour changes.

use crate::{
    profiles::Store,
    shell::{self, Folder, Identity},
};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// The taskbar ID of an account's own window and of its shortcuts.
pub fn aumid(id: &str) -> String {
    format!("redgreenbird.ClaudeAccounts.{id}")
}

/// The account's name, or its e-mail's local part.
pub fn label(name: &str, email: &str) -> String {
    let name = name.trim();
    if name.is_empty() { email.split('@').next().unwrap_or_default().to_string() } else { name.to_string() }
}

pub fn app_name(label: &str) -> String {
    format!("Claude ({label})")
}

/// What `--desktop <uuid>` on this app starts: the account's own window.
pub fn args(id: &str) -> String {
    format!("--desktop {id}")
}

/// `name` as a file name: without the characters Windows does not allow in one.
fn file_name(name: &str) -> String {
    name.chars().filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && !c.is_control()).collect::<String>().trim_end_matches(['.', ' ']).to_string()
}

/// Where the shortcuts of an app called `name` go: Start menu and desktop.
pub fn shortcut_paths(name: &str) -> Vec<PathBuf> {
    let file = format!("{}.lnk", file_name(name));
    [Folder::StartMenu, Folder::Desktop].into_iter().filter_map(shell::known_folder).map(|dir| dir.join(&file)).collect()
}

/// An `.ico` holding these PNGs, one entry each (Windows reads PNG entries since Vista).
pub fn ico(pngs: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
    let mut entries = Vec::new();
    for png in pngs {
        if png.len() < 24 || &png[..8] != SIGNATURE || &png[12..16] != b"IHDR" {
            return Err("kein PNG".into());
        }
        let dim = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        let (w, h) = (dim(16), dim(20));
        if w != h || !(1..=256).contains(&w) {
            return Err(format!("Icon {w}×{h}: quadratisch bis 256 px"));
        }
        entries.push((w, png));
    }
    if entries.is_empty() {
        return Err("Icon ohne Bild".into());
    }
    let mut out = Vec::new();
    out.extend([0, 0, 1, 0]);
    out.extend((entries.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * entries.len();
    for (size, png) in &entries {
        let byte = if *size == 256 { 0 } else { *size as u8 };
        out.extend([byte, byte, 0, 0]);
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend((png.len() as u32).to_le_bytes());
        out.extend((offset as u32).to_le_bytes());
        offset += png.len();
    }
    for (_, png) in &entries {
        out.extend(png.iter());
    }
    Ok(out)
}

impl Store {
    pub fn icon(&self, id: &str) -> PathBuf {
        self.root.join("icons").join(format!("{id}.ico"))
    }

    /// What the account's icon was drawn from, as the panel named it.
    pub fn icon_key(&self, id: &str) -> Option<String> {
        self.icon(id).is_file().then(|| fs::read_to_string(self.icon(id).with_extension("key")).ok()).flatten()
    }

    pub fn save_icon(&self, id: &str, key: &str, pngs: &[Vec<u8>]) -> Result<(), String> {
        let data = ico(pngs)?;
        let path = self.icon(id);
        let dir = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        // Replaced whole, so a window or shortcut never reads half an icon.
        let part = path.with_extension("ico.part");
        fs::write(&part, data).and_then(|_| fs::rename(&part, &path)).map_err(|e| format!("{}: {e}", path.display()))?;
        fs::write(path.with_extension("key"), key).map_err(|e| e.to_string())
    }

    /// The taskbar identity of the account's own window.
    pub fn identity(&self, exe: &Path, id: &str, label: &str) -> Identity {
        Identity { aumid: aumid(id), name: app_name(label), relaunch: format!("\"{}\" {}", exe.display(), args(id)), icon: self.icon(id) }
    }

    /// Writes the account's shortcuts and returns where they are.
    pub fn create_shortcuts(&self, exe: &Path, id: &str, label: &str, email: &str) -> Result<Vec<PathBuf>, String> {
        let name = app_name(label);
        let paths = shortcut_paths(&name);
        if paths.is_empty() {
            return Err("Startmenü und Desktop nicht gefunden".into());
        }
        let description = format!("Claude Desktop mit {email}, im eigenen Fenster");
        for link in &paths {
            shell::create_shortcut(link, exe, &args(id), &self.icon(id), &description, &aumid(id))?;
        }
        self.log(&format!("app {id}: shortcuts \"{name}\""));
        Ok(paths)
    }
}

/// Removes shortcuts this app wrote; others with the same name stay.
pub fn remove_shortcuts(paths: &[PathBuf]) {
    for p in paths {
        if p.extension().is_some_and(|e| e == "lnk") {
            let _ = fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(size: u32) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        b.extend(size.to_be_bytes());
        b.extend(size.to_be_bytes());
        b.extend([8, 6, 0, 0, 0]);
        b
    }

    #[test]
    fn ico_holds_the_pngs() {
        let (big, small) = (png(256), png(16));
        let data = ico(&[big.clone(), small.clone()]).unwrap();
        assert_eq!(&data[..6], &[0, 0, 1, 0, 2, 0]);
        // 256 px is written as 0.
        assert_eq!(data[6], 0);
        assert_eq!(data[22], 16);
        let first = u32::from_le_bytes(data[18..22].try_into().unwrap()) as usize;
        assert_eq!(first, 6 + 32);
        assert_eq!(&data[first..first + big.len()], &big[..]);
        assert!(data.ends_with(&small));
        assert!(ico(&[png(300)]).is_err());
        assert!(ico(&[b"GIF89a".repeat(5)]).is_err());
        assert!(ico(&[]).is_err());
    }

    #[test]
    fn names_become_file_names() {
        assert_eq!(file_name("Claude (a/b: c?)"), "Claude (ab c)");
        assert_eq!(file_name("Claude (x.)."), "Claude (x.)");
    }
}
